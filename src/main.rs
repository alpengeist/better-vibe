mod audio;
mod bt_spp;
mod config;
mod input;
mod led_server;
mod protocol;
mod state_machine;
mod tea;
mod window;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use clap::{Parser, Subcommand};
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;

use crate::audio::{
    ensure_windows_audio_config, ensure_windows_audio_config_with_retry, inspect_audio_state,
    AudioDefaults, AudioEndpointInfo, AudioRole,
};
use crate::bt_spp::{
    discover_vibekey, format_mac, is_device_connected, parse_mac, reset_acl_and_wait_reconnect,
    SppClient,
};
use crate::config::{
    default_config_toml, load_config, load_config_readonly, AudioConfig, CompiledConfig,
};
use crate::input::InputEngine;
use crate::led_server::{send_http_post, spawn_led_server, DaemonCommand, DaemonStatus};
use crate::protocol::{format_hex, parse_frame, IncomingEvent};
use crate::state_machine::{BindingSlot, GestureOutput, GestureState};
use crate::window::get_active_window;

#[derive(Parser)]
#[command(
    name = "vibekey",
    about = "Native Windows Bluetooth Classic SPP daemon and CLI for the Ulanzi AU05 Vibe Key"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Run the Bluetooth SPP daemon with per-app remapping and localhost LED server.
    Run {
        #[arg(short, long, default_value = "vibekey.toml")]
        config: PathBuf,
        #[arg(long)]
        mac: Option<String>,
        /// Do not overwrite onboard BT HID shortcuts with no-op keys while running.
        #[arg(long)]
        no_suppress: bool,
        /// Do not automatically configure Windows audio input/output defaults.
        #[arg(long)]
        no_audio: bool,
        /// Enable verbose debug logging (when RUST_LOG is not explicitly set).
        #[arg(short, long)]
        debug: bool,
    },
    /// Strictly read-only diagnostic probe: discover, connect, authenticate, and log events.
    Probe {
        #[arg(long)]
        mac: Option<String>,
        #[arg(short, long, default_value_t = 5)]
        seconds: u64,
    },
    /// Control the single-color yellow indicator LED (via running daemon or direct SPP).
    Led {
        #[command(subcommand)]
        action: LedAction,
        #[arg(long, default_value_t = 17420)]
        port: u16,
        #[arg(long)]
        mac: Option<String>,
    },
    /// Configure onboard standby and sleep timers in seconds (0 = disabled).
    SleepConfig {
        #[arg(long)]
        standby: Option<u32>,
        #[arg(long)]
        sleep: Option<u32>,
        #[arg(long)]
        mac: Option<String>,
    },
    /// Explicitly write sane offline fallback shortcuts (F13, Enter, Esc, Shift+Tab, wheel).
    FlashFallback {
        #[arg(long)]
        mac: Option<String>,
    },
    /// Explicitly write harmless no-op shortcuts (F19..=F24) to all 6 slots.
    FlashNoop {
        #[arg(long)]
        mac: Option<String>,
    },
    /// Print foreground window process name and title every 500ms.
    Windows,
    /// Write a default vibekey.toml configuration file.
    InitConfig {
        #[arg(short, long, default_value = "vibekey.toml")]
        path: PathBuf,
        #[arg(long)]
        force: bool,
    },
    /// Inspect harness function-to-hotkey mappings and resolved Vibe Key profile bindings.
    Inspect {
        #[arg(short, long, default_value = "vibekey.toml")]
        config: PathBuf,
        /// Optional harness ID to filter output (e.g. antigravity_desktop).
        #[arg(long)]
        harness: Option<String>,
    },
    /// Inspect or fix Windows audio defaults for the Vibe Key microphone.
    Audio {
        #[arg(short, long, default_value = "vibekey.toml")]
        config: PathBuf,
        /// Apply the [audio] configuration from vibekey.toml now.
        #[arg(long)]
        fix: bool,
    },
}

#[derive(Subcommand)]
enum LedAction {
    /// Turn indicator LED off (brightness 0).
    Off,
    /// Solid LED at brightness 0..=7.
    Solid {
        #[arg(long, default_value_t = 2)]
        brightness: u8,
    },
    /// Breathing mode on slot 0..=3.
    Breathe {
        #[arg(long, default_value_t = 0)]
        slot: u8,
    },
    /// Raw mode and brightness values.
    Raw {
        #[arg(long, default_value_t = 2)]
        mode: u8,
        #[arg(long, default_value_t = 2)]
        brightness: u8,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let default_level = match &cli.command {
        Commands::Run { debug: true, .. } => "debug",
        _ => "info",
    };
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default_level)),
        )
        .init();

    match cli.command {
        Commands::Run {
            config,
            mac,
            no_suppress,
            no_audio,
            debug: _,
        } => cmd_run(&config, mac.as_deref(), no_suppress, no_audio),
        Commands::Probe { mac, seconds } => cmd_probe(mac.as_deref(), seconds),
        Commands::Led { action, port, mac } => cmd_led(action, port, mac.as_deref()),
        Commands::SleepConfig {
            standby,
            sleep,
            mac,
        } => cmd_sleep_config(standby, sleep, mac.as_deref()),
        Commands::FlashFallback { mac } => cmd_flash_fallback(mac.as_deref()),
        Commands::FlashNoop { mac } => cmd_flash_noop(mac.as_deref()),
        Commands::Windows => cmd_windows(),
        Commands::InitConfig { path, force } => cmd_init_config(&path, force),
        Commands::Inspect { config, harness } => cmd_inspect(&config, harness.as_deref()),
        Commands::Audio { config, fix } => cmd_audio(&config, fix),
    }
}

fn resolve_target_mac(explicit: Option<&str>) -> Result<u64> {
    if let Some(m) = explicit {
        return parse_mac(m);
    }
    let devices = discover_vibekey()?;
    if devices.is_empty() {
        bail!("no paired 'Vibe Key' or 'AU05' Bluetooth device found; pass --mac <HEX>");
    }
    let chosen = devices
        .iter()
        .find(|d| d.connected)
        .unwrap_or(&devices[0]);
    info!(
        name = %chosen.name,
        mac = %chosen.mac_hex(),
        connected = chosen.connected,
        "discovered Vibe Key"
    );
    Ok(chosen.mac)
}

fn cmd_probe(explicit_mac: Option<&str>, seconds: u64) -> Result<()> {
    println!("Discovering paired Bluetooth Vibe Key devices...");
    let devices = discover_vibekey()?;
    if devices.is_empty() {
        println!("  (none matched 'Vibe Key' or 'AU05')");
    } else {
        for d in &devices {
            println!(
                "  Found: name={:?} mac={} connected={} remembered={}",
                d.name,
                d.mac_hex(),
                d.connected,
                d.remembered
            );
        }
    }

    let mac = match explicit_mac {
        Some(m) => parse_mac(m)?,
        None => {
            if let Some(d) = devices.iter().find(|d| d.connected).or(devices.first()) {
                d.mac
            } else {
                bail!("no Vibe Key device found to probe");
            }
        }
    };

    println!("Connecting over Bluetooth SPP (RFCOMM) to {}...", format_mac(mac));
    let mut client = SppClient::connect_with_recovery(mac)?;
    println!("RFCOMM connected. Running TEA authentication handshake...");
    client.authenticate(5000)?;
    println!("Auth OK! Sending heartbeat and requesting firmware version and timers (read-only)...");
    client.send_heartbeat()?;
    let mut last_hb = Instant::now();
    client.request_version()?;
    client.request_standby_time()?;
    client.request_sleep_time()?;

    println!("Listening for incoming events for {seconds}s (press keys/turn knob to test)...");
    let deadline = Instant::now() + Duration::from_secs(seconds);
    while Instant::now() < deadline {
        if last_hb.elapsed() >= Duration::from_millis(1000) {
            client.send_heartbeat()?;
            last_hb = Instant::now();
        }
        match client.recv_frame(250)? {
            Some(frame) => match parse_frame(&frame) {
                IncomingEvent::KeyEvent {
                    control,
                    pressed,
                    raw_index,
                    raw_status,
                    raw_keycode,
                } => {
                    println!(
                        "  KeyEvent: {} (idx={raw_index} hid=0x{raw_keycode:02x}) {}",
                        control.label(),
                        if pressed { "DOWN" } else { "UP" }
                    );
                    let _ = raw_status;
                }
                IncomingEvent::HeartbeatAck => {}
                IncomingEvent::Battery { percent, raw_flags } => {
                    println!("  Battery: {percent}% (flags=0x{raw_flags:02x})");
                }
                IncomingEvent::Version {
                    major,
                    minor,
                    patch,
                    custom_code,
                    raw,
                } => {
                    println!(
                        "  Version: v{major}.{minor}.{patch} (custom={} raw=[{}])",
                        format_hex(&custom_code),
                        format_hex(&raw)
                    );
                }
                IncomingEvent::StandbyTime { secs } => {
                    println!("  StandbyTime: {secs}s");
                }
                IncomingEvent::SleepTime { secs } => {
                    println!("  SleepTime: {secs}s");
                }
                IncomingEvent::Ack { header, payload } => {
                    println!(
                        "  Ack: header=[{}] payload=[{}]",
                        format_hex(&header),
                        format_hex(&payload)
                    );
                }
                IncomingEvent::AuthResponse { index, code } => {
                    println!("  AuthResponse: index={index} code=0x{code:08x}");
                }
                IncomingEvent::Raw(raw) => {
                    println!("  Raw: [{}]", format_hex(&raw[..24]));
                }
            },
            None => {}
        }
    }

    println!("Probe finished cleanly (no onboard state modified).");
    Ok(())
}

fn apply_audio_startup(
    cfg: &AudioConfig,
    status: &Arc<Mutex<DaemonStatus>>,
    running: &Arc<AtomicBool>,
    retry_ms: u64,
) {
    match ensure_windows_audio_config_with_retry(cfg, running, retry_ms) {
        Ok(report) => {
            for change in &report.changes {
                info!(change = %change, "audio config updated");
            }
            for warning in &report.warnings {
                warn!(warning = %warning, "audio config warning");
            }
            let mut s = status.lock().unwrap();
            s.mic_device = report.matched_mic.map(|m| m.name);
        }
        Err(e) => {
            warn!(error = %e, "failed to configure Windows audio");
        }
    }
}

fn cmd_run(
    config_path: &PathBuf,
    explicit_mac: Option<&str>,
    no_suppress: bool,
    no_audio: bool,
) -> Result<()> {
    let cfg = load_config(config_path)?;
    let suppress_hid = cfg.device.suppress_bt_hid && !no_suppress;

    let running = Arc::new(AtomicBool::new(true));
    {
        let r = Arc::clone(&running);
        ctrlc::set_handler(move || {
            info!("shutdown signal received");
            r.store(false, Ordering::SeqCst);
        })?;
    }

    let (cmd_tx, cmd_rx) = mpsc::channel::<DaemonCommand>();
    let status = Arc::new(Mutex::new(DaemonStatus::default()));
    spawn_led_server(cfg.server.control_port, cmd_tx, Arc::clone(&status))?;
    info!(
        port = cfg.server.control_port,
        config = %config_path.display(),
        suppress_hid,
        auto_audio = !no_audio,
        "vibekey daemon started"
    );

    if !no_audio {
        apply_audio_startup(&cfg.audio, &status, &running, 0);
    }

    let mut input = InputEngine::new();
    let mut gesture = GestureState::new();
    let mac_override = explicit_mac
        .map(str::to_string)
        .or_else(|| cfg.device.mac.clone());
    let mut last_acl_reset: Option<Instant> = None;
    let mut waiting_for_acl = false;

    while running.load(Ordering::SeqCst) {
        let mac = match resolve_target_mac(mac_override.as_deref()) {
            Ok(m) => m,
            Err(e) => {
                warn!(error = %e, "Vibe Key not found; retrying");
                sleep_while_running(&running, cfg.device.reconnect_delay_ms);
                continue;
            }
        };

        // Wait passively while the Vibe Key is asleep/disconnected so we attach
        // immediately when its ACL link comes up.
        if !is_device_connected(mac) {
            if !waiting_for_acl {
                info!(mac = %format_mac(mac), "waiting for Vibe Key Bluetooth ACL connection...");
                waiting_for_acl = true;
            }
            sleep_while_running(&running, 250);
            continue;
        }
        if waiting_for_acl {
            info!(mac = %format_mac(mac), "ACL link detected; connecting RFCOMM SPP...");
            waiting_for_acl = false;
        }

        let mut client = match SppClient::connect(mac, 3000) {
            Ok(c) => c,
            Err(e) => {
                let can_reset = last_acl_reset
                    .map(|t| t.elapsed() >= Duration::from_secs(10))
                    .unwrap_or(true);
                if is_device_connected(mac) && can_reset {
                    info!(
                        mac = %format_mac(mac),
                        error = %e,
                        "RFCOMM timed out while ACL is active; triggering software Bluetooth ACL reset..."
                    );
                    last_acl_reset = Some(Instant::now());
                    match reset_acl_and_wait_reconnect(mac, 8000) {
                        Ok(()) => match SppClient::connect(mac, 5000) {
                            Ok(c) => c,
                            Err(e2) => {
                                warn!(mac = %format_mac(mac), error = %e2, "reconnect after ACL reset failed");
                                sleep_while_running(&running, cfg.device.reconnect_delay_ms);
                                continue;
                            }
                        },
                        Err(re) => {
                            warn!(mac = %format_mac(mac), error = %re, "ACL reset wait failed");
                            sleep_while_running(&running, cfg.device.reconnect_delay_ms);
                            continue;
                        }
                    }
                } else {
                    warn!(mac = %format_mac(mac), error = %e, "connect failed; retrying");
                    sleep_while_running(&running, cfg.device.reconnect_delay_ms);
                    continue;
                }
            }
        };

        if let Err(e) = client.authenticate(5000) {
            warn!(mac = %format_mac(mac), error = %e, "auth failed; retrying");
            sleep_while_running(&running, cfg.device.reconnect_delay_ms);
            continue;
        }

        info!(mac = %format_mac(mac), "connected & authenticated");
        {
            let mut s = status.lock().unwrap();
            s.connected = true;
            s.mac = Some(format_mac(mac));
        }

        if let Some(secs) = cfg.device.standby_secs {
            if let Err(e) = client.set_standby_secs(secs) {
                warn!(error = %e, "failed to set standby timer");
            }
        }
        if let Some(secs) = cfg.device.sleep_secs {
            if let Err(e) = client.set_sleep_secs(secs) {
                warn!(error = %e, "failed to set sleep timer");
            }
        }
        if suppress_hid {
            info!("applying harmless F19..=F24 onboard bindings to suppress BT HID leaks");
            if let Err(e) = client.apply_hid_suppression() {
                warn!(error = %e, "failed to apply BT HID suppression");
            }
        }
        if !no_audio {
            apply_audio_startup(&cfg.audio, &status, &running, 3000);
        }

        let disconnect_reason = run_session(
            &mut client,
            &cfg,
            &running,
            &mut input,
            &mut gesture,
            &cmd_rx,
            &status,
        );

        // Always release held keys on disconnect / shutdown.
        for out in gesture.reset() {
            if matches!(out, GestureOutput::ReleaseAll) {
                input.release_all();
            }
        }

        {
            let mut s = status.lock().unwrap();
            s.connected = false;
        }

        if !running.load(Ordering::SeqCst) {
            if suppress_hid && cfg.device.restore_fallback_on_exit {
                info!("restoring offline fallback shortcuts on exit");
                if let Err(e) = client.restore_offline_fallback() {
                    warn!(error = %e, "failed to restore offline fallback shortcuts");
                }
            }
            break;
        }

        if let Err(e) = disconnect_reason {
            warn!(error = %e, "session ended; reconnecting");
        }
        sleep_while_running(&running, cfg.device.reconnect_delay_ms);
    }

    input.release_all();
    info!("vibekey daemon exited cleanly");
    Ok(())
}

fn run_session(
    client: &mut SppClient,
    cfg: &CompiledConfig,
    running: &Arc<AtomicBool>,
    input: &mut InputEngine,
    gesture: &mut GestureState,
    cmd_rx: &Receiver<DaemonCommand>,
    status: &Arc<Mutex<DaemonStatus>>,
) -> Result<()> {
    let mut last_profile = String::new();
    client.send_heartbeat()?;
    let mut last_hb = Instant::now();

    while running.load(Ordering::SeqCst) {
        if last_hb.elapsed() >= Duration::from_millis(1000) {
            client.send_heartbeat()?;
            last_hb = Instant::now();
        }

        // Process any pending LED commands from the localhost HTTP server.
        while let Ok(cmd) = cmd_rx.try_recv() {
            apply_led_command(client, cmd)?;
        }

        // Update active profile status for observers (and resolve fresh on each press).
        let Some(frame) = client.recv_frame(100)? else {
            continue;
        };

        match parse_frame(&frame) {
            IncomingEvent::KeyEvent {
                control,
                pressed,
                raw_index,
                ..
            } => {
                let win = get_active_window();
                let Some(profile) = cfg.match_profile(&win) else {
                    warn!(
                        control = control.label(),
                        process = %win.process,
                        title = %win.title,
                        "no matching profile"
                    );
                    continue;
                };
                if profile.name != last_profile {
                    info!(
                        profile = %profile.name,
                        process = %win.process,
                        title = %win.title,
                        "active profile"
                    );
                    last_profile = profile.name.clone();
                    status.lock().unwrap().active_profile = last_profile.clone();
                }

                info!(
                    control = control.label(),
                    state = if pressed { "DOWN" } else { "UP" },
                    raw_index,
                    process = %win.process,
                    title = %win.title,
                    profile = %profile.name,
                    "key event"
                );

                for out in gesture.handle_event_with_chords(control, pressed, profile.chord_flags())
                {
                    match out {
                        GestureOutput::Press(slot) => {
                            let binding = profile.binding_for(slot);
                            let sent_inputs = input.execute_press(slot, &binding.action);
                            info!(
                                slot = slot.config_name(),
                                spec = %binding.spec,
                                function = binding.function.as_deref().unwrap_or("-"),
                                action = %binding.action.describe(),
                                sent_inputs,
                                "action press"
                            );
                        }
                        GestureOutput::Release(slot) => {
                            if let Some((chord, sent_inputs)) = input.execute_release(slot) {
                                info!(
                                    slot = slot.config_name(),
                                    action = %format!("hold:{}", chord.format()),
                                    sent_inputs,
                                    "action release"
                                );
                            }
                        }
                        GestureOutput::Tap(slot) => {
                            let binding = profile.binding_for(slot);
                            let sent_inputs = input.execute_tap(&binding.action);
                            info!(
                                slot = slot.config_name(),
                                spec = %binding.spec,
                                function = binding.function.as_deref().unwrap_or("-"),
                                action = %binding.action.describe(),
                                sent_inputs,
                                "action tap"
                            );
                        }
                        GestureOutput::ReleaseClutch(owner) => {
                            if let Some((keys, sent_inputs)) = input.release_clutch(owner) {
                                info!(
                                    owner = owner.label(),
                                    keys = %crate::input::format_vk_list(&keys),
                                    sent_inputs,
                                    "clutch release"
                                );
                            }
                        }
                        GestureOutput::ReleaseAll => {
                            input.release_all();
                            info!("released all held keys");
                        }
                    }
                }
            }
            IncomingEvent::HeartbeatAck => {
                tracing::trace!("heartbeat ack");
            }
            IncomingEvent::Battery { percent, .. } => {
                info!(battery = percent, "battery report");
                status.lock().unwrap().battery = Some(percent);
            }
            IncomingEvent::Ack { header, .. } => {
                tracing::debug!(header = %format_hex(&header), "ack");
            }
            IncomingEvent::Raw(raw) => {
                info!(raw = %format_hex(&raw[..16]), "unrecognized SPP frame");
            }
            other => {
                tracing::debug!(event = ?other, "unhandled SPP event");
            }
        }
    }

    Ok(())
}

fn apply_led_command(client: &mut SppClient, cmd: DaemonCommand) -> Result<()> {
    match cmd {
        DaemonCommand::LedOff => {
            client.set_led_brightness(0)?;
        }
        DaemonCommand::LedSolid { brightness } => {
            client.set_led_mode(2)?;
            client.set_led_brightness(brightness.min(7))?;
        }
        DaemonCommand::LedBreathe { slot } => {
            client.set_led_work_type(slot.min(3), 1)?;
            client.set_led_mode(2)?;
        }
        DaemonCommand::LedRaw { mode, brightness } => {
            client.set_led_mode(mode)?;
            client.set_led_brightness(brightness.min(7))?;
        }
    }
    Ok(())
}

fn cmd_led(action: LedAction, port: u16, explicit_mac: Option<&str>) -> Result<()> {
    let (http_path, direct_cmd) = match action {
        LedAction::Off => ("/led/off".to_string(), DaemonCommand::LedOff),
        LedAction::Solid { brightness } => (
            format!("/led/solid?brightness={}", brightness.min(7)),
            DaemonCommand::LedSolid { brightness },
        ),
        LedAction::Breathe { slot } => (
            format!("/led/breathe?slot={}", slot.min(3)),
            DaemonCommand::LedBreathe { slot },
        ),
        LedAction::Raw { mode, brightness } => (
            format!("/led/raw?mode={mode}&brightness={}", brightness.min(7)),
            DaemonCommand::LedRaw { mode, brightness },
        ),
    };

    // Prefer the running daemon's HTTP server; fall back to direct SPP if daemon isn't running.
    if send_http_post(port, &http_path).is_ok() {
        println!("Sent LED command via running daemon on 127.0.0.1:{port}.");
        return Ok(());
    }

    let mac = resolve_target_mac(explicit_mac)?;
    let mut client = SppClient::connect_with_recovery(mac)?;
    client.authenticate(5000)?;
    apply_led_command(&mut client, direct_cmd)?;
    println!("Applied LED command directly over SPP to {}.", format_mac(mac));
    Ok(())
}

fn cmd_sleep_config(
    standby: Option<u32>,
    sleep: Option<u32>,
    explicit_mac: Option<&str>,
) -> Result<()> {
    if standby.is_none() && sleep.is_none() {
        bail!("specify at least one of --standby or --sleep (seconds, 0 = disabled)");
    }
    let mac = resolve_target_mac(explicit_mac)?;
    let mut client = SppClient::connect_with_recovery(mac)?;
    client.authenticate(5000)?;

    if let Some(secs) = standby {
        client.set_standby_secs(secs)?;
        println!("Set standby time to {secs}s.");
    }
    if let Some(secs) = sleep {
        client.set_sleep_secs(secs)?;
        println!("Set sleep time to {secs}s.");
    }
    Ok(())
}

fn cmd_flash_fallback(explicit_mac: Option<&str>) -> Result<()> {
    let mac = resolve_target_mac(explicit_mac)?;
    let mut client = SppClient::connect_with_recovery(mac)?;
    client.authenticate(5000)?;
    client.restore_offline_fallback()?;
    println!("Flashed offline fallback shortcuts (F13, Enter, Esc, Shift+Tab, wheel).");
    Ok(())
}

fn cmd_flash_noop(explicit_mac: Option<&str>) -> Result<()> {
    let mac = resolve_target_mac(explicit_mac)?;
    let mut client = SppClient::connect_with_recovery(mac)?;
    client.authenticate(5000)?;
    client.apply_hid_suppression()?;
    println!("Flashed harmless no-op shortcuts (F19..=F24) to all 6 slots.");
    Ok(())
}

fn cmd_windows() -> Result<()> {
    println!("Watching foreground window every 500ms (Ctrl+C to stop)...");
    let mut last = None;
    loop {
        let win = get_active_window();
        if last.as_ref() != Some(&win) {
            println!("process={:?} title={:?}", win.process, win.title);
            last = Some(win);
        }
        thread::sleep(Duration::from_millis(500));
    }
}

fn cmd_init_config(path: &PathBuf, force: bool) -> Result<()> {
    if path.exists() && !force {
        bail!(
            "{} already exists (pass --force to overwrite)",
            path.display()
        );
    }
    std::fs::write(path, default_config_toml())?;
    println!("Wrote default config to {}.", path.display());
    Ok(())
}

fn cmd_inspect(config_path: &PathBuf, harness_filter: Option<&str>) -> Result<()> {
    let cfg = load_config_readonly(config_path)?;
    if let Some(h) = harness_filter {
        if !cfg.harnesses.contains_key(h) {
            bail!("harness '{h}' not found in {}", config_path.display());
        }
    }

    if harness_filter.is_none() && !cfg.functions.is_empty() {
        println!("[functions]");
        for (name, binding) in &cfg.functions {
            println!("  {name:<24} -> {}", binding.action.describe());
        }
        println!();
    }

    for (name, harness) in &cfg.harnesses {
        if let Some(filter) = harness_filter {
            if name != filter {
                continue;
            }
        }
        let procs = if harness.processes.is_empty() {
            "(none)".to_string()
        } else {
            harness.processes.join(", ")
        };
        println!("[harnesses.{name}] processes=[{procs}]");
        for (fn_name, binding) in &harness.functions {
            println!("  {fn_name:<24} -> {}", binding.action.describe());
        }
        println!();
    }

    println!("Profiles:");
    for profile in &cfg.profiles {
        if let Some(filter) = harness_filter {
            if profile.harness.as_deref() != Some(filter) {
                continue;
            }
        }
        let mut tags = Vec::new();
        if let Some(h) = &profile.harness {
            tags.push(format!("harness={h}"));
        }
        if !profile.processes.is_empty() {
            tags.push(format!("processes=[{}]", profile.processes.join(", ")));
        }
        if !profile.title_contains.is_empty() {
            tags.push(format!("title_contains=[{}]", profile.title_contains.join(", ")));
        }
        if profile.default {
            tags.push("default=true".to_string());
        }
        println!("  [[profiles]] {} ({})", profile.name, tags.join(", "));
        for slot in BindingSlot::ALL {
            let b = profile.binding_for(slot);
            if slot.is_optional_knob_chord() && matches!(b.action, crate::input::Action::None) {
                continue;
            }
            let resolved = b.action.describe();
            if b.spec == resolved {
                println!("    {:<15} {:<26} -> {resolved}", slot.config_name(), b.spec);
            } else if let Some(fn_id) = &b.function {
                println!(
                    "    {:<15} {:<26} -> {resolved}  ({fn_id})",
                    slot.config_name(),
                    b.spec
                );
            } else {
                println!("    {:<15} {:<26} -> {resolved}", slot.config_name(), b.spec);
            }
        }
        println!();
    }

    Ok(())
}

fn format_endpoint_status(ep: &AudioEndpointInfo) -> String {
    let vol = ep
        .volume_percent
        .map(|v| format!("{v}%"))
        .unwrap_or_else(|| "?".into());
    let mute = match ep.muted {
        Some(true) => "muted",
        Some(false) => "unmuted",
        None => "?",
    };
    format!("{} ({vol}, {mute})", ep.name)
}

fn print_defaults(label: &str, defaults: &AudioDefaults) {
    println!("{label} defaults:");
    for role in AudioRole::ALL {
        let value = match defaults.for_role(role) {
            Some(ep) => format_endpoint_status(ep),
            None => "(none)".to_string(),
        };
        println!("  {:<15} {value}", format!("{}:", role.label()));
    }
}

fn cmd_audio(config_path: &PathBuf, fix: bool) -> Result<()> {
    if fix {
        let cfg = load_config_readonly(config_path)?;
        let report = ensure_windows_audio_config(&cfg.audio)?;
        if report.changes.is_empty() {
            println!("Windows audio configuration already matches {}.", config_path.display());
        } else {
            println!("Applied Windows audio changes:");
            for change in &report.changes {
                println!("  - {change}");
            }
        }
        for warning in &report.warnings {
            println!("  [WARN] {warning}");
        }
        println!();
    }

    let snap = inspect_audio_state()?;
    print_defaults("Capture", &snap.capture_defaults);
    println!();
    print_defaults("Render", &snap.render_defaults);
    println!();
    println!("Active Capture devices:");
    for ep in &snap.active_capture {
        println!("  - {}  [{}]", format_endpoint_status(ep), ep.id);
    }
    println!();
    println!("Active Render devices:");
    for ep in &snap.active_render {
        println!("  - {}  [{}]", format_endpoint_status(ep), ep.id);
    }
    println!();
    println!("Microphone privacy consent:");
    println!(
        "  Global:         {}",
        snap.privacy.global.as_deref().unwrap_or("(unset)")
    );
    println!(
        "  Desktop apps:   {}",
        snap.privacy.desktop_apps.as_deref().unwrap_or("(unset)")
    );

    Ok(())
}

fn sleep_while_running(running: &AtomicBool, ms: u64) {
    let deadline = Instant::now() + Duration::from_millis(ms);
    while running.load(Ordering::SeqCst) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(50));
    }
}

#[allow(dead_code)]
fn _log_err(e: anyhow::Error) {
    error!(error = %e);
}

//! TOML configuration loader, two-layer harness function-to-hotkey resolver,
//! and per-app / window-title profile matcher.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use anyhow::{bail, Context, Result};
use serde::Deserialize;

use crate::input::{format_vk_list, parse_vk_list, Action, Chord};
use crate::state_machine::{BindingSlot, ChordFlags};
use crate::window::ActiveWindow;

#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub device: DeviceConfig,
    #[serde(default)]
    pub audio: AudioConfig,
    #[serde(default)]
    pub server: ServerConfig,
    /// Shared/global function-to-action mappings (referenced as `fn:<name>` or `fn:global.<name>`).
    #[serde(default)]
    pub functions: BTreeMap<String, ActionSpec>,
    /// Per-AI-harness function-to-hotkey registries (e.g. `[harnesses.antigravity_desktop]`).
    #[serde(default)]
    pub harnesses: BTreeMap<String, HarnessConfig>,
    #[serde(default)]
    pub profiles: Vec<ProfileConfig>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DeviceConfig {
    /// Optional explicit Bluetooth MAC (e.g. `"A4C1382DE3AF"`). If omitted, auto-discovers.
    pub mac: Option<String>,
    /// Write harmless `F19`..=`F24` onboard bindings while daemon runs to suppress BT HID leaks.
    #[serde(default = "default_true")]
    pub suppress_bt_hid: bool,
    /// Restore sane offline fallback bindings (`F13`/`Enter`/`Esc`/`Shift+Tab`/wheel) on clean exit.
    #[serde(default = "default_true")]
    pub restore_fallback_on_exit: bool,
    /// Optional standby timer in seconds (`0` = off) applied on connect.
    pub standby_secs: Option<u32>,
    /// Optional sleep timer in seconds (`0` = off) applied on connect.
    pub sleep_secs: Option<u32>,
    /// Reconnect delay in milliseconds after a disconnect/sleep.
    #[serde(default = "default_reconnect_ms")]
    pub reconnect_delay_ms: u64,
}

impl Default for DeviceConfig {
    fn default() -> Self {
        Self {
            mac: None,
            suppress_bt_hid: true,
            restore_fallback_on_exit: true,
            standby_secs: None,
            sleep_secs: None,
            reconnect_delay_ms: default_reconnect_ms(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct AudioConfig {
    /// Automatically set the Vibe Key microphone as Windows default input (Console/Multimedia/Communications).
    #[serde(default = "default_true")]
    pub ensure_mic_default: bool,
    /// Case-insensitive substrings used to match the Vibe Key audio endpoints.
    #[serde(default = "default_mic_match")]
    pub mic_match: Vec<String>,
    /// Unmute the matched Vibe Key microphone if Windows muted it (and lift 0% gain to 80%).
    #[serde(default = "default_true")]
    pub unmute_mic: bool,
    /// Optional minimum capture volume percentage (0..=100). If omitted, preserves user's gain unless 0%.
    pub min_mic_volume_percent: Option<u8>,
    /// Redirect Windows Render roles away from the speakerless Vibe Key HFP playback endpoint.
    #[serde(default = "default_true")]
    pub avoid_vibekey_output: bool,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            ensure_mic_default: true,
            mic_match: default_mic_match(),
            unmute_mic: true,
            min_mic_volume_percent: None,
            avoid_vibekey_output: true,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct ServerConfig {
    /// Localhost port for the HTTP LED hook & status server.
    #[serde(default = "default_port")]
    pub control_port: u16,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            control_port: default_port(),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct HarnessConfig {
    #[serde(default)]
    pub processes: Vec<String>,
    #[serde(default)]
    pub title_contains: Vec<String>,
    #[serde(default)]
    pub functions: BTreeMap<String, ActionSpec>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ProfileConfig {
    pub name: String,
    /// Optional harness ID (inherits `processes` / `title_contains` if omitted and scopes `fn:<name>`).
    pub harness: Option<String>,
    #[serde(default)]
    pub default: bool,
    #[serde(default)]
    pub processes: Vec<String>,
    #[serde(default)]
    pub title_contains: Vec<String>,
    #[serde(default)]
    pub bindings: BindingsConfig,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct BindingsConfig {
    pub k1: Option<ActionSpec>,
    pub k2: Option<ActionSpec>,
    pub k3: Option<ActionSpec>,
    pub knob_press: Option<ActionSpec>,
    pub knob_cw: Option<ActionSpec>,
    pub knob_ccw: Option<ActionSpec>,
    pub shift_k1: Option<ActionSpec>,
    pub shift_k2: Option<ActionSpec>,
    pub shift_k3: Option<ActionSpec>,
    pub shift_knob_cw: Option<ActionSpec>,
    pub shift_knob_ccw: Option<ActionSpec>,
    pub k1_knob_cw: Option<ActionSpec>,
    pub k1_knob_ccw: Option<ActionSpec>,
    pub k2_knob_cw: Option<ActionSpec>,
    pub k2_knob_ccw: Option<ActionSpec>,
    pub k3_knob_cw: Option<ActionSpec>,
    pub k3_knob_ccw: Option<ActionSpec>,
}

/// Either a compact shorthand string (`"fn:agent_send"`, `"key:Ctrl+L"`, `"hold:Ctrl+M"`,
/// `"text:/plan\n"`, `"scroll:-3"`, `"none"`) or a legacy structured table.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum ActionSpec {
    Shorthand(String),
    Detailed(ActionConfig),
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ActionConfig {
    Fn { name: String },
    Tap { keys: String },
    Hold { keys: String },
    Text { text: String },
    Scroll { delta: i32 },
    Delay { ms: u64 },
    Focus {
        #[serde(default)]
        process: String,
        title_contains: Option<String>,
    },
    ToggleFocus {
        #[serde(default)]
        process: String,
        title_contains: Option<String>,
    },
    Clutch {
        hold: String,
        tap: String,
    },
    Sequence { steps: Vec<ActionSpec> },
    None,
}

fn escape_inline(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\\' => out.push_str("\\\\"),
            c => out.push(c),
        }
    }
    out
}

/// A compiled binding preserving both the executable `Action` and its symbolic origin.
#[derive(Debug, Clone)]
pub struct CompiledBinding {
    pub action: Action,
    pub spec: String,
    pub function: Option<String>,
}

impl CompiledBinding {
    fn unbound() -> Self {
        Self {
            action: Action::None,
            spec: "none".into(),
            function: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CompiledHarness {
    #[allow(dead_code)]
    pub name: String,
    pub processes: Vec<String>,
    #[allow(dead_code)]
    pub title_contains: Vec<String>,
    pub functions: BTreeMap<String, CompiledBinding>,
}

#[derive(Debug, Clone)]
pub struct CompiledConfig {
    pub device: DeviceConfig,
    pub audio: AudioConfig,
    pub server: ServerConfig,
    pub functions: BTreeMap<String, CompiledBinding>,
    pub harnesses: BTreeMap<String, CompiledHarness>,
    pub profiles: Vec<CompiledProfile>,
}

#[derive(Debug, Clone)]
pub struct CompiledProfile {
    pub name: String,
    pub harness: Option<String>,
    pub default: bool,
    pub processes: Vec<String>,
    pub title_contains: Vec<String>,
    pub k1: CompiledBinding,
    pub k2: CompiledBinding,
    pub k3: CompiledBinding,
    pub knob_press: CompiledBinding,
    pub knob_cw: CompiledBinding,
    pub knob_ccw: CompiledBinding,
    pub shift_k1: CompiledBinding,
    pub shift_k2: CompiledBinding,
    pub shift_k3: CompiledBinding,
    pub shift_knob_cw: CompiledBinding,
    pub shift_knob_ccw: CompiledBinding,
    pub k1_knob_cw: CompiledBinding,
    pub k1_knob_ccw: CompiledBinding,
    pub k2_knob_cw: CompiledBinding,
    pub k2_knob_ccw: CompiledBinding,
    pub k3_knob_cw: CompiledBinding,
    pub k3_knob_ccw: CompiledBinding,
}

impl CompiledProfile {
    pub fn binding_for(&self, slot: BindingSlot) -> &CompiledBinding {
        match slot {
            BindingSlot::K1 => &self.k1,
            BindingSlot::K2 => &self.k2,
            BindingSlot::K3 => &self.k3,
            BindingSlot::KnobPress => &self.knob_press,
            BindingSlot::KnobCw => &self.knob_cw,
            BindingSlot::KnobCcw => &self.knob_ccw,
            BindingSlot::ShiftK1 => &self.shift_k1,
            BindingSlot::ShiftK2 => &self.shift_k2,
            BindingSlot::ShiftK3 => &self.shift_k3,
            BindingSlot::ShiftKnobCw => &self.shift_knob_cw,
            BindingSlot::ShiftKnobCcw => &self.shift_knob_ccw,
            BindingSlot::K1KnobCw => &self.k1_knob_cw,
            BindingSlot::K1KnobCcw => &self.k1_knob_ccw,
            BindingSlot::K2KnobCw => &self.k2_knob_cw,
            BindingSlot::K2KnobCcw => &self.k2_knob_ccw,
            BindingSlot::K3KnobCw => &self.k3_knob_cw,
            BindingSlot::K3KnobCcw => &self.k3_knob_ccw,
        }
    }

    pub fn chord_flags(&self) -> ChordFlags {
        ChordFlags {
            k1: !matches!(self.k1_knob_cw.action, Action::None)
                || !matches!(self.k1_knob_ccw.action, Action::None),
            k2: !matches!(self.k2_knob_cw.action, Action::None)
                || !matches!(self.k2_knob_ccw.action, Action::None),
            k3: !matches!(self.k3_knob_cw.action, Action::None)
                || !matches!(self.k3_knob_ccw.action, Action::None),
        }
    }

    #[allow(dead_code)]
    pub fn action_for(&self, slot: BindingSlot) -> &Action {
        &self.binding_for(slot).action
    }

    pub fn matches(&self, win: &ActiveWindow) -> bool {
        if self.processes.is_empty() && self.title_contains.is_empty() {
            return false;
        }
        let proc_ok = if self.processes.is_empty() {
            true
        } else {
            let p = win.process.to_ascii_lowercase();
            self.processes
                .iter()
                .any(|want| p == want.to_ascii_lowercase() || p.contains(&want.to_ascii_lowercase()))
        };
        let title_ok = if self.title_contains.is_empty() {
            true
        } else {
            let t = win.title.to_ascii_lowercase();
            self.title_contains
                .iter()
                .any(|want| t.contains(&want.to_ascii_lowercase()))
        };
        proc_ok && title_ok
    }
}

impl CompiledConfig {
    pub fn match_profile(&self, win: &ActiveWindow) -> Option<&CompiledProfile> {
        self.profiles
            .iter()
            .find(|p| p.matches(win))
            .or_else(|| self.profiles.iter().find(|p| p.default))
            .or_else(|| self.profiles.first())
    }
}

pub fn load_config(path: &Path) -> Result<CompiledConfig> {
    if !path.exists() {
        fs::write(path, default_config_toml())
            .with_context(|| format!("failed to write default config to {}", path.display()))?;
    }
    load_config_readonly(path)
}

pub fn load_config_readonly(path: &Path) -> Result<CompiledConfig> {
    let text = fs::read_to_string(path)
        .with_context(|| format!("failed to read config {}", path.display()))?;
    parse_config(&text).with_context(|| format!("failed to parse config {}", path.display()))
}

pub fn parse_config(toml_str: &str) -> Result<CompiledConfig> {
    let raw: Config = toml::from_str(toml_str)?;
    let resolver = Resolver {
        functions: &raw.functions,
        harnesses: &raw.harnesses,
    };

    // Eagerly compile and validate all global functions.
    let mut compiled_functions = BTreeMap::new();
    for (name, spec) in &raw.functions {
        let mut stack = vec![format!("global.{name}")];
        let binding = resolver
            .compile_spec(spec, None, &mut stack)
            .with_context(|| format!("global function '{name}'"))?;
        compiled_functions.insert(name.clone(), binding);
    }

    // Eagerly compile and validate all harness function tables.
    let mut compiled_harnesses = BTreeMap::new();
    for (harness_name, harness_cfg) in &raw.harnesses {
        let mut funcs = BTreeMap::new();
        for (fn_name, spec) in &harness_cfg.functions {
            let mut stack = vec![format!("{harness_name}.{fn_name}")];
            let binding = resolver
                .compile_spec(spec, Some(harness_name.as_str()), &mut stack)
                .with_context(|| format!("harness '{harness_name}' function '{fn_name}'"))?;
            funcs.insert(fn_name.clone(), binding);
        }
        compiled_harnesses.insert(
            harness_name.clone(),
            CompiledHarness {
                name: harness_name.clone(),
                processes: harness_cfg.processes.clone(),
                title_contains: harness_cfg.title_contains.clone(),
                functions: funcs,
            },
        );
    }

    // Compile all profiles, inheriting harness matchers when omitted.
    let mut profiles = Vec::with_capacity(raw.profiles.len());
    for p in &raw.profiles {
        let harness_cfg = if let Some(h) = &p.harness {
            let Some(found) = raw.harnesses.get(h) else {
                bail!(
                    "profile '{}' references unknown harness '{h}'",
                    p.name
                );
            };
            Some(found)
        } else {
            None
        };

        let processes = if p.processes.is_empty() {
            harness_cfg
                .map(|h| h.processes.clone())
                .unwrap_or_default()
        } else {
            p.processes.clone()
        };
        let title_contains = if p.title_contains.is_empty() {
            harness_cfg
                .map(|h| h.title_contains.clone())
                .unwrap_or_default()
        } else {
            p.title_contains.clone()
        };

        let active_harness = p.harness.as_deref();
        let b = &p.bindings;
        profiles.push(CompiledProfile {
            name: p.name.clone(),
            harness: p.harness.clone(),
            default: p.default,
            processes,
            title_contains,
            k1: compile_slot(&resolver, &b.k1, active_harness, &p.name, "k1")?,
            k2: compile_slot(&resolver, &b.k2, active_harness, &p.name, "k2")?,
            k3: compile_slot(&resolver, &b.k3, active_harness, &p.name, "k3")?,
            knob_press: compile_slot(
                &resolver,
                &b.knob_press,
                active_harness,
                &p.name,
                "knob_press",
            )?,
            knob_cw: compile_slot(&resolver, &b.knob_cw, active_harness, &p.name, "knob_cw")?,
            knob_ccw: compile_slot(&resolver, &b.knob_ccw, active_harness, &p.name, "knob_ccw")?,
            shift_k1: compile_slot(&resolver, &b.shift_k1, active_harness, &p.name, "shift_k1")?,
            shift_k2: compile_slot(&resolver, &b.shift_k2, active_harness, &p.name, "shift_k2")?,
            shift_k3: compile_slot(&resolver, &b.shift_k3, active_harness, &p.name, "shift_k3")?,
            shift_knob_cw: compile_slot(
                &resolver,
                &b.shift_knob_cw,
                active_harness,
                &p.name,
                "shift_knob_cw",
            )?,
            shift_knob_ccw: compile_slot(
                &resolver,
                &b.shift_knob_ccw,
                active_harness,
                &p.name,
                "shift_knob_ccw",
            )?,
            k1_knob_cw: compile_slot(
                &resolver,
                &b.k1_knob_cw,
                active_harness,
                &p.name,
                "k1_knob_cw",
            )?,
            k1_knob_ccw: compile_slot(
                &resolver,
                &b.k1_knob_ccw,
                active_harness,
                &p.name,
                "k1_knob_ccw",
            )?,
            k2_knob_cw: compile_slot(
                &resolver,
                &b.k2_knob_cw,
                active_harness,
                &p.name,
                "k2_knob_cw",
            )?,
            k2_knob_ccw: compile_slot(
                &resolver,
                &b.k2_knob_ccw,
                active_harness,
                &p.name,
                "k2_knob_ccw",
            )?,
            k3_knob_cw: compile_slot(
                &resolver,
                &b.k3_knob_cw,
                active_harness,
                &p.name,
                "k3_knob_cw",
            )?,
            k3_knob_ccw: compile_slot(
                &resolver,
                &b.k3_knob_ccw,
                active_harness,
                &p.name,
                "k3_knob_ccw",
            )?,
        });
    }

    Ok(CompiledConfig {
        device: raw.device,
        audio: raw.audio,
        server: raw.server,
        functions: compiled_functions,
        harnesses: compiled_harnesses,
        profiles,
    })
}

fn compile_slot(
    resolver: &Resolver<'_>,
    opt: &Option<ActionSpec>,
    active_harness: Option<&str>,
    profile: &str,
    field: &str,
) -> Result<CompiledBinding> {
    match opt {
        Some(spec) => {
            let mut stack = Vec::new();
            resolver
                .compile_spec(spec, active_harness, &mut stack)
                .with_context(|| format!("profile '{profile}' binding '{field}'"))
        }
        None => Ok(CompiledBinding::unbound()),
    }
}

struct Resolver<'a> {
    functions: &'a BTreeMap<String, ActionSpec>,
    harnesses: &'a BTreeMap<String, HarnessConfig>,
}

impl<'a> Resolver<'a> {
    fn compile_spec(
        &self,
        spec: &ActionSpec,
        active_harness: Option<&str>,
        stack: &mut Vec<String>,
    ) -> Result<CompiledBinding> {
        match spec {
            ActionSpec::Shorthand(s) => self.compile_shorthand(s, active_harness, stack),
            ActionSpec::Detailed(cfg) => self.compile_detailed(cfg, active_harness, stack),
        }
    }

    fn compile_shorthand(
        &self,
        raw_str: &str,
        active_harness: Option<&str>,
        stack: &mut Vec<String>,
    ) -> Result<CompiledBinding> {
        let trimmed = raw_str.trim();
        if trimmed.eq_ignore_ascii_case("none") {
            return Ok(CompiledBinding::unbound());
        }

        let Some((prefix, rest)) = raw_str.split_once(':') else {
            bail!(
                "invalid action shorthand '{raw_str}': expected prefix 'fn:', 'key:', 'hold:', 'text:', 'scroll:', 'delay:', 'focus:', 'toggle_focus:', 'clutch:', or 'none'"
            );
        };
        let prefix = prefix.trim().to_ascii_lowercase();
        match prefix.as_str() {
            "fn" => self.resolve_function(rest, active_harness, stack, raw_str.to_string()),
            "key" | "tap" => Ok(CompiledBinding {
                action: Action::Tap(Chord::parse(rest)?),
                spec: format!("key:{}", rest.trim()),
                function: None,
            }),
            "hold" => Ok(CompiledBinding {
                action: Action::Hold(Chord::parse(rest)?),
                spec: format!("hold:{}", rest.trim()),
                function: None,
            }),
            "text" => Ok(CompiledBinding {
                action: Action::Text(rest.to_string()),
                spec: format!("text:{}", escape_inline(rest)),
                function: None,
            }),
            "scroll" => {
                let delta: i32 = rest
                    .trim()
                    .parse()
                    .with_context(|| format!("invalid scroll delta in '{raw_str}'"))?;
                Ok(CompiledBinding {
                    action: Action::Scroll(delta),
                    spec: format!("scroll:{delta}"),
                    function: None,
                })
            }
            "delay" | "sleep" => {
                let trimmed_ms = rest.trim();
                let num = if trimmed_ms.len() >= 2
                    && trimmed_ms[trimmed_ms.len() - 2..].eq_ignore_ascii_case("ms")
                {
                    &trimmed_ms[..trimmed_ms.len() - 2]
                } else {
                    trimmed_ms
                };
                let ms: u64 = num
                    .trim()
                    .parse()
                    .with_context(|| format!("invalid delay milliseconds in '{raw_str}'"))?;
                Ok(CompiledBinding {
                    action: Action::Delay(ms),
                    spec: format!("delay:{ms}ms"),
                    function: None,
                })
            }
            "focus" => {
                let (proc_part, title_part) = match rest.split_once('|') {
                    Some((p, t)) => (p, Some(t)),
                    None => (rest, None),
                };
                compile_focus(proc_part, title_part, false, raw_str)
            }
            "toggle_focus" | "toggle-focus" => {
                let (proc_part, title_part) = match rest.split_once('|') {
                    Some((p, t)) => (p, Some(t)),
                    None => (rest, None),
                };
                compile_focus(proc_part, title_part, true, raw_str)
            }
            "clutch" => {
                let Some((hold_part, tap_part)) = rest.split_once('|') else {
                    bail!(
                        "invalid clutch action '{raw_str}': expected 'clutch:<HoldKeys>|<TapChord>' (e.g. 'clutch:Alt|Tab')"
                    );
                };
                compile_clutch(hold_part, tap_part, raw_str)
            }
            other => bail!(
                "unknown action prefix '{other}:' in '{raw_str}': expected 'fn:', 'key:', 'hold:', 'text:', 'scroll:', 'delay:', 'focus:', 'toggle_focus:', 'clutch:', or 'none'"
            ),
        }
    }

    fn compile_detailed(
        &self,
        cfg: &ActionConfig,
        active_harness: Option<&str>,
        stack: &mut Vec<String>,
    ) -> Result<CompiledBinding> {
        match cfg {
            ActionConfig::Fn { name } => {
                self.resolve_function(name, active_harness, stack, format!("fn:{name}"))
            }
            ActionConfig::Tap { keys } => Ok(CompiledBinding {
                action: Action::Tap(Chord::parse(keys)?),
                spec: format!("key:{}", keys.trim()),
                function: None,
            }),
            ActionConfig::Hold { keys } => Ok(CompiledBinding {
                action: Action::Hold(Chord::parse(keys)?),
                spec: format!("hold:{}", keys.trim()),
                function: None,
            }),
            ActionConfig::Text { text } => Ok(CompiledBinding {
                action: Action::Text(text.clone()),
                spec: format!("text:{}", escape_inline(text)),
                function: None,
            }),
            ActionConfig::Scroll { delta } => Ok(CompiledBinding {
                action: Action::Scroll(*delta),
                spec: format!("scroll:{delta}"),
                function: None,
            }),
            ActionConfig::Delay { ms } => Ok(CompiledBinding {
                action: Action::Delay(*ms),
                spec: format!("delay:{ms}ms"),
                function: None,
            }),
            ActionConfig::Focus {
                process,
                title_contains,
            } => compile_focus(process, title_contains.as_deref(), false, "focus"),
            ActionConfig::ToggleFocus {
                process,
                title_contains,
            } => compile_focus(process, title_contains.as_deref(), true, "toggle_focus"),
            ActionConfig::Clutch { hold, tap } => compile_clutch(hold, tap, "clutch"),
            ActionConfig::Sequence { steps } => {
                let mut compiled = Vec::with_capacity(steps.len());
                let mut specs = Vec::with_capacity(steps.len());
                for step in steps {
                    let b = self.compile_spec(step, active_harness, stack)?;
                    specs.push(b.spec);
                    compiled.push(b.action);
                }
                Ok(CompiledBinding {
                    action: Action::Sequence(compiled),
                    spec: format!("sequence:[{}]", specs.join(", ")),
                    function: None,
                })
            }
            ActionConfig::None => Ok(CompiledBinding::unbound()),
        }
    }

    fn resolve_function(
        &self,
        raw_ref: &str,
        active_harness: Option<&str>,
        stack: &mut Vec<String>,
        orig_spec: String,
    ) -> Result<CompiledBinding> {
        let name_ref = raw_ref.trim();
        if name_ref.is_empty() {
            bail!("empty function name in '{orig_spec}'");
        }

        let (canonical, next_harness, target_spec) = if let Some((scope, fn_name)) =
            name_ref.split_once('.')
        {
            let scope = scope.trim();
            let fn_name = fn_name.trim();
            if scope.is_empty() || fn_name.is_empty() {
                bail!("invalid qualified function name '{name_ref}'");
            }
            if scope == "global" || scope == "common" {
                let Some(spec) = self.functions.get(fn_name) else {
                    bail!("unknown global function '{fn_name}' (referenced as '{name_ref}')");
                };
                (format!("global.{fn_name}"), None, spec)
            } else {
                let Some(harness) = self.harnesses.get(scope) else {
                    bail!("unknown harness '{scope}' (referenced as '{name_ref}')");
                };
                let Some(spec) = harness.functions.get(fn_name) else {
                    bail!(
                        "unknown function '{fn_name}' in harness '{scope}' (referenced as '{name_ref}')"
                    );
                };
                (format!("{scope}.{fn_name}"), Some(scope), spec)
            }
        } else if let Some(h_name) = active_harness {
            if let Some(spec) = self
                .harnesses
                .get(h_name)
                .and_then(|h| h.functions.get(name_ref))
            {
                (format!("{h_name}.{name_ref}"), Some(h_name), spec)
            } else if let Some(spec) = self.functions.get(name_ref) {
                (format!("global.{name_ref}"), None, spec)
            } else {
                bail!("unknown function '{name_ref}' (checked harness '{h_name}' and [functions])");
            }
        } else if let Some(spec) = self.functions.get(name_ref) {
            (format!("global.{name_ref}"), None, spec)
        } else {
            bail!("unknown global function '{name_ref}' (no active harness in scope)");
        };

        if stack.contains(&canonical) {
            let mut path = stack.clone();
            path.push(canonical);
            bail!("cyclic function reference detected: {}", path.join(" -> "));
        }

        stack.push(canonical.clone());
        let resolved = self.compile_spec(target_spec, next_harness, stack);
        stack.pop();
        let resolved = resolved?;

        Ok(CompiledBinding {
            action: resolved.action,
            spec: format!("fn:{name_ref}"),
            function: Some(canonical),
        })
    }
}

fn compile_focus(
    raw_process: &str,
    raw_title: Option<&str>,
    toggle: bool,
    ctx: &str,
) -> Result<CompiledBinding> {
    let kind = if toggle { "toggle_focus" } else { "focus" };
    let process = raw_process.trim().to_string();
    let title_contains = raw_title
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if process.is_empty() && title_contains.is_none() {
        bail!("invalid {kind} action '{ctx}': specify a process name and/or title_contains");
    }
    let spec = match &title_contains {
        Some(t) => format!("{kind}:{process}|{t}"),
        None => format!("{kind}:{process}"),
    };
    let action = if toggle {
        Action::ToggleFocus {
            process,
            title_contains,
        }
    } else {
        Action::Focus {
            process,
            title_contains,
        }
    };
    Ok(CompiledBinding {
        action,
        spec,
        function: None,
    })
}

fn compile_clutch(raw_hold: &str, raw_tap: &str, ctx: &str) -> Result<CompiledBinding> {
    let hold = parse_vk_list(raw_hold)
        .with_context(|| format!("invalid hold keys in clutch action '{ctx}'"))?;
    let tap = Chord::parse(raw_tap)
        .with_context(|| format!("invalid tap chord in clutch action '{ctx}'"))?;
    let spec = format!("clutch:{}|{}", format_vk_list(&hold), tap.format());
    Ok(CompiledBinding {
        action: Action::Clutch { hold, tap },
        spec,
        function: None,
    })
}

fn default_true() -> bool {
    true
}

fn default_mic_match() -> Vec<String> {
    vec!["vibe key".into(), "au05".into()]
}

fn default_reconnect_ms() -> u64 {
    1500
}

fn default_port() -> u16 {
    17420
}

pub fn default_config_toml() -> &'static str {
    r#"# vibekey configuration — native Bluetooth SPP daemon for Ulanzi AU05 Vibe Key
#
# Two-layer mapping model:
#   1. [functions] and [harnesses.<id>.functions] map logical function names
#      (<domain>_<action>) to key chords, holds, text macros, or scroll deltas.
#   2. [[profiles]] map physical Vibe Key slots to either:
#        - function names: "fn:<name>" (harness-scoped, falls back to [functions])
#                          "fn:<harness>.<name>" or "fn:global.<name>"
#        - key names:      "key:<Chord>"   (e.g. "key:Esc", "key:Ctrl+/")
#                          "hold:<Chord>"  (e.g. "hold:Ctrl+M", "hold:Win+H")
#                          "text:<String>" (e.g. "text:/compact\n")
#                          "scroll:<Delta>" (negative = down, positive = up)
#                          "delay:<ms>"    (e.g. "delay:50ms" inside sequences)
#                          "focus:<proc>"        (e.g. "focus:antigravity.exe" or "focus:proc|title")
#                          "toggle_focus:<proc>" (toggle between target app and previous app)
#                          "clutch:<Hold>|<Tap>" (hold modifier across knob turns, release on key up)
#                          "none"
#      Legacy structured tables ({ type = "tap", keys = "..." }, etc.) still work.
#
# Run `vibekey inspect` to see every function name paired with its resolved key name.
# Run `vibekey windows` to inspect foreground process names and window titles.
#
# Note on non-US layouts (e.g. German QWERTZ):
#   Win32 VK_OEM_* codes follow US QWERTY physical positions. If a punctuation hotkey
#   (like Ctrl+/, Ctrl+;, Ctrl+[, Ctrl+]) differs on your layout, override that one
#   entry in [harnesses.antigravity_desktop.functions] or customize it in Antigravity
#   Desktop under Settings > Shortcuts (Ctrl+Shift+/).

[device]
# Optional explicit MAC (omit to auto-discover paired "Vibe Key" / "AU05").
# mac = "A4C1382DE3AF"
suppress_bt_hid = true
restore_fallback_on_exit = true
# Optional timers in seconds (0 = disabled). Uncomment to apply on connect.
# standby_secs = 0
# sleep_secs = 3600
reconnect_delay_ms = 1500

[audio]
# Ensure the Vibe Key mic is set as Windows default input across all roles on startup & BT reconnect.
ensure_mic_default = true
# Case-insensitive substrings used to match Vibe Key audio endpoints.
mic_match = ["vibe key", "au05"]
# Unmute the matched Vibe Key mic if muted (and raise 0% volume to 80%).
unmute_mic = true
# Optional minimum capture volume percent (0..=100). Leave commented to keep your gain unless 0%.
# min_mic_volume_percent = 70
# Redirect Windows Render roles away from the speakerless Vibe Key Hands-Free playback endpoint.
avoid_vibekey_output = true

[server]
control_port = 17420

# --- Shared / Global Functions ---
[functions]
scroll_down = "scroll:-3"
scroll_up = "scroll:3"
dictation_hold = "hold:Win+H"
enter = "key:Enter"
escape = "key:Esc"
copy = "key:Ctrl+C"
paste = "key:Ctrl+V"
undo = "key:Ctrl+Z"
tab_next = "key:Ctrl+Tab"
tab_prev = "key:Ctrl+Shift+Tab"
focus_antigravity = "focus:antigravity.exe"
toggle_antigravity = "toggle_focus:antigravity.exe"
focus_gemini = "focus:gemini.exe"
toggle_gemini = "toggle_focus:gemini.exe"
# Live Windows Alt+Tab app switcher (hold a key like K3, turn knob to step, release key to switch)
app_switch_next = "clutch:Alt|Tab"
app_switch_prev = "clutch:Alt|Shift+Tab"

# --- Antigravity Desktop Harness Function-to-Hotkey Registry ---
# Official Windows defaults from https://antigravity.google/docs/cheatsheet.md
[harnesses.antigravity_desktop]
processes = ["antigravity.exe"]

[harnesses.antigravity_desktop.functions]
# Agent & Message Box
agent_focus_input = "key:Ctrl+L"           # Also quotes selected text (alt: Ctrl+I)
agent_send = "key:Enter"
agent_new_line = "key:Shift+Enter"
agent_cancel = "key:Ctrl+D"                # Context-sensitive: cancels when running, splits right otherwise
agent_accept = "key:Alt+Enter"
agent_reject = "key:Alt+Shift+Backspace"

# Voice
voice_toggle = "key:Ctrl+M"                # Start/stop voice input
# Focus message box first (Ctrl+L) so voice toggle works even when focus is in the built-in browser.
voice_focus_toggle = { type = "sequence", steps = ["fn:agent_focus_input", "delay:50ms", "fn:voice_toggle"] }
voice_hold = "hold:Ctrl+M"                 # Hold-to-talk (on plans using hold mode)
voice_mute_mic = "key:Alt+M"
voice_mute_speaker = "key:Alt+Shift+M"

# Search & Pickers
picker_conversations = "key:Ctrl+K"
picker_files = "key:Ctrl+P"
picker_commands = "key:Ctrl+Shift+P"
picker_projects = "key:Ctrl+Shift+K"
picker_model = "key:Ctrl+/"
picker_project = "key:Ctrl+;"
picker_environment = "key:Ctrl+."
search_workspace = "key:Ctrl+Shift+F"
search_find = "key:Ctrl+F"

# Navigation
nav_back = "key:Ctrl+["
nav_forward = "key:Ctrl+]"

# Conversations
chat_new = "key:Ctrl+N"
chat_prev = "key:Alt+Up"
chat_next = "key:Alt+Down"
chat_prev_turn = "key:Ctrl+Alt+["
chat_next_turn = "key:Ctrl+Alt+]"
chat_split_right = "key:Ctrl+D"
chat_split_down = "key:Ctrl+Shift+D"
chat_pin = "key:Alt+Shift+P"
chat_archive = "key:Ctrl+Alt+A"

# Selected Text
selection_quote = "key:Ctrl+L"
selection_comment = "key:Ctrl+Alt+M"
selection_side_question = "key:Ctrl+E"

# Panels & Layout
panel_sidebar = "key:Ctrl+B"
panel_side = "key:Ctrl+Shift+B"
panel_side_maximize = "key:Ctrl+Shift+M"
panel_tab_new = "key:Ctrl+T"
panel_tab_reopen = "key:Ctrl+Shift+T"
panel_tab_next = "key:Ctrl+Tab"
panel_tab_prev = "key:Ctrl+Shift+Tab"
panel_tab_close = "key:Ctrl+W"
panel_terminal = "key:Ctrl+J"              # Alt: Ctrl+`
panel_overview = "key:Ctrl+Alt+O"

# View & App
view_zoom_in = "key:Ctrl+="
view_zoom_out = "key:Ctrl+-"
view_zoom_reset = "key:Ctrl+0"
app_settings = "key:Ctrl+,"
app_settings_search = "key:Ctrl+Alt+,"
app_shortcuts = "key:Ctrl+Shift+/"

# Slash Commands
cmd_plan = "text:/plan\n"
cmd_compact = "text:/compact\n"
cmd_btw = "text:/btw "
cmd_goal = "text:/goal\n"
cmd_grill_me = "text:/grill-me\n"
cmd_boost = "text:/boost\n"
cmd_swarm = "text:/swarm\n"

# --- Google Gemini Desktop Harness Function-to-Hotkey Registry ---
# Verified from local Gemini.exe v1.29.3 (Electron menu + %APPDATA%\Gemini\settings.json)
# and embedded gemini.google.com web shortcuts.
[harnesses.gemini_desktop]
processes = ["gemini.exe"]

[harnesses.gemini_desktop.functions]
# Agent & Message Box
agent_send = "key:Enter"
agent_new_line = "key:Shift+Enter"
agent_dismiss = "key:Esc"                  # Dismisses overlay / mini-chat

# Voice (note: fn:dictation_hold -> Win+H is also available in [functions])
voice_speak_to_window = "key:Alt+Shift+D"  # Gemini Desktop built-in Speak-to-Window (stcShortcut)

# Search & Conversations (embedded gemini.google.com shortcuts)
chat_new = "key:Ctrl+Shift+O"
picker_conversations = "key:Ctrl+Shift+K"
app_shortcuts = "key:Ctrl+/"

# App & Window Controls
app_open_full_chat = "key:Alt+Shift+G"     # Global full-chat shortcut (settings.json: shortcut)
app_open_mini_chat = "key:Alt+G"           # Global mini-chat shortcut (settings.json: minichatShortcut)
app_settings = "key:Ctrl+,"
app_reload = "key:Ctrl+R"
app_force_reload = "key:Ctrl+Shift+R"
app_fullscreen = "key:F11"
app_minimize = "key:Ctrl+M"                # Note: Ctrl+M minimizes Gemini Desktop (unlike Antigravity!)
app_close_window = "key:Ctrl+W"
app_quit = "key:Ctrl+Q"

# View
view_zoom_in = "key:Ctrl+="
view_zoom_out = "key:Ctrl+-"
view_zoom_reset = "key:Ctrl+0"

# Edit
edit_undo = "key:Ctrl+Z"
edit_redo = "key:Ctrl+Y"
edit_copy = "key:Ctrl+C"
edit_paste = "key:Ctrl+V"
edit_cut = "key:Ctrl+X"
edit_select_all = "key:Ctrl+A"

# --- Antigravity Desktop Profile ---
[[profiles]]
name = "antigravity-desktop"
harness = "antigravity_desktop"

[profiles.bindings]
# Base layer:
# Alternatives for k1: "fn:voice_toggle", "fn:voice_hold", or "fn:dictation_hold" (Win+H)
k1 = "fn:voice_focus_toggle"
k2 = "fn:agent_send"
# Explicit key name (safe Esc without risking Ctrl+D split when idle)
k3 = "key:Esc"
# Press the knob to toggle between Antigravity Desktop and the previous app.
knob_press = "fn:toggle_antigravity"
knob_cw = "fn:scroll_down"
knob_ccw = "fn:scroll_up"

# Hold K3 + turn knob for live Windows Alt+Tab app switcher (releasing K3 switches apps).
k3_knob_cw = "fn:app_switch_next"
k3_knob_ccw = "fn:app_switch_prev"

# Hold KnobPress + control for Shift layer:
shift_k1 = "fn:agent_focus_input"
shift_k2 = "fn:agent_accept"
# Alternative for shift_k3: "fn:agent_reject"
shift_k3 = "fn:agent_cancel"

# --- Google Gemini Desktop Profile ---
[[profiles]]
name = "gemini-desktop"
harness = "gemini_desktop"

[profiles.bindings]
# Base layer (mirrors Antigravity Desktop):
# Alternative for k1: "fn:dictation_hold" (Win+H)
k1 = "fn:voice_speak_to_window"
k2 = "fn:agent_send"
k3 = "key:Esc"
# Press the knob to toggle between Gemini Desktop and Antigravity Desktop
# (alternative: "fn:toggle_gemini").
knob_press = "fn:toggle_antigravity"
knob_cw = "fn:scroll_down"
knob_ccw = "fn:scroll_up"

# Hold K3 + turn knob for live Windows Alt+Tab app switcher (releasing K3 switches apps).
k3_knob_cw = "fn:app_switch_next"
k3_knob_ccw = "fn:app_switch_prev"

# Hold KnobPress + control for Shift layer:
shift_k1 = "fn:chat_new"
shift_k2 = "fn:picker_conversations"
# Alternatives for shift_k3: "fn:copy" or "fn:app_settings"
shift_k3 = "fn:app_open_mini_chat"

# --- Global Fallback Profile ---
[[profiles]]
name = "default"
default = true

[profiles.bindings]
k1 = "fn:dictation_hold"
k2 = "key:Enter"
k3 = "key:Esc"
# Press the knob from any other app to jump to Antigravity Desktop; press again to jump back.
knob_press = "fn:toggle_antigravity"
knob_cw = "fn:scroll_down"
knob_ccw = "fn:scroll_up"

# Hold K3 + turn knob for live Windows Alt+Tab app switcher (releasing K3 switches apps).
k3_knob_cw = "fn:app_switch_next"
k3_knob_ccw = "fn:app_switch_prev"

shift_k1 = "fn:paste"
shift_k3 = "fn:copy"
"#
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_parses_and_matches_antigravity_and_default() {
        let cfg = parse_config(default_config_toml()).expect("default config must parse");
        assert!(cfg.harnesses.contains_key("antigravity_desktop"));
        assert!(cfg.harnesses.contains_key("gemini_desktop"));
        assert_eq!(cfg.profiles.len(), 3);

        let ag = ActiveWindow {
            process: "Antigravity.exe".into(),
            title: "vibekey - Antigravity".into(),
        };
        let ag_profile = cfg.match_profile(&ag).unwrap();
        assert_eq!(ag_profile.name, "antigravity-desktop");
        assert_eq!(ag_profile.harness.as_deref(), Some("antigravity_desktop"));

        // Function-ref slot resolves both function metadata and underlying sequence.
        let k1 = ag_profile.binding_for(BindingSlot::K1);
        assert_eq!(k1.spec, "fn:voice_focus_toggle");
        assert_eq!(
            k1.function.as_deref(),
            Some("antigravity_desktop.voice_focus_toggle")
        );
        assert_eq!(
            k1.action.describe(),
            "sequence:[key:Ctrl+L, delay:50ms, key:Ctrl+M]"
        );

        // Explicit key-name slot has no function metadata.
        let k3 = ag_profile.binding_for(BindingSlot::K3);
        assert_eq!(k3.spec, "key:Esc");
        assert_eq!(k3.function, None);
        assert_eq!(k3.action.describe(), "key:Esc");

        // Global fallback inside a harness profile resolves to global.<name>.
        let cw = ag_profile.binding_for(BindingSlot::KnobCw);
        assert_eq!(cw.spec, "fn:scroll_down");
        assert_eq!(cw.function.as_deref(), Some("global.scroll_down"));
        assert_eq!(cw.action.describe(), "scroll:-3");

        let ag_knob = ag_profile.binding_for(BindingSlot::KnobPress);
        assert_eq!(ag_knob.spec, "fn:toggle_antigravity");
        assert_eq!(
            ag_knob.function.as_deref(),
            Some("global.toggle_antigravity")
        );
        assert_eq!(ag_knob.action.describe(), "toggle_focus:antigravity.exe");
        assert_eq!(
            ag_profile.binding_for(BindingSlot::ShiftK2).spec,
            "fn:agent_accept"
        );
        assert_eq!(
            ag_profile.binding_for(BindingSlot::ShiftK3).spec,
            "fn:agent_cancel"
        );
        assert_eq!(
            ag_profile.chord_flags(),
            ChordFlags {
                k1: false,
                k2: false,
                k3: true,
            }
        );
        assert_eq!(
            ag_profile.binding_for(BindingSlot::K3KnobCw).action.describe(),
            "clutch:Alt|Tab"
        );
        assert_eq!(
            ag_profile.binding_for(BindingSlot::K3KnobCcw).action.describe(),
            "clutch:Alt|Shift+Tab"
        );
        assert_eq!(
            ag_profile.binding_for(BindingSlot::ShiftKnobCw).action,
            Action::None
        );
        assert_eq!(
            ag_profile.binding_for(BindingSlot::ShiftKnobCcw).action,
            Action::None
        );

        let gemini = ActiveWindow {
            process: "Gemini.exe".into(),
            title: "Google Gemini".into(),
        };
        let gemini_profile = cfg.match_profile(&gemini).unwrap();
        assert_eq!(gemini_profile.name, "gemini-desktop");
        assert_eq!(gemini_profile.harness.as_deref(), Some("gemini_desktop"));
        assert_eq!(
            gemini_profile.binding_for(BindingSlot::K1).spec,
            "fn:voice_speak_to_window"
        );
        assert_eq!(
            gemini_profile.binding_for(BindingSlot::K1).action.describe(),
            "key:Alt+Shift+D"
        );
        assert_eq!(
            gemini_profile.binding_for(BindingSlot::K2).spec,
            "fn:agent_send"
        );
        assert_eq!(
            gemini_profile.binding_for(BindingSlot::K2).action.describe(),
            "key:Enter"
        );
        assert_eq!(
            gemini_profile.binding_for(BindingSlot::K3).action.describe(),
            "key:Esc"
        );
        assert_eq!(
            gemini_profile.binding_for(BindingSlot::KnobPress).spec,
            "fn:toggle_antigravity"
        );
        assert_eq!(
            gemini_profile
                .binding_for(BindingSlot::KnobPress)
                .action
                .describe(),
            "toggle_focus:antigravity.exe"
        );
        assert_eq!(
            gemini_profile.chord_flags(),
            ChordFlags {
                k1: false,
                k2: false,
                k3: true,
            }
        );
        assert_eq!(
            gemini_profile
                .binding_for(BindingSlot::K3KnobCw)
                .action
                .describe(),
            "clutch:Alt|Tab"
        );
        assert_eq!(
            gemini_profile
                .binding_for(BindingSlot::K3KnobCcw)
                .action
                .describe(),
            "clutch:Alt|Shift+Tab"
        );
        assert_eq!(
            gemini_profile
                .binding_for(BindingSlot::ShiftK1)
                .action
                .describe(),
            "key:Ctrl+Shift+O"
        );
        assert_eq!(
            gemini_profile
                .binding_for(BindingSlot::ShiftK2)
                .action
                .describe(),
            "key:Ctrl+Shift+K"
        );
        assert_eq!(
            gemini_profile
                .binding_for(BindingSlot::ShiftK3)
                .action
                .describe(),
            "key:Alt+G"
        );

        let browser = ActiveWindow {
            process: "chrome.exe".into(),
            title: "GitHub".into(),
        };
        let default_profile = cfg.match_profile(&browser).unwrap();
        assert_eq!(default_profile.name, "default");
        let default_knob = default_profile.binding_for(BindingSlot::KnobPress);
        assert_eq!(default_knob.spec, "fn:toggle_antigravity");
        assert_eq!(
            default_knob.function.as_deref(),
            Some("global.toggle_antigravity")
        );
        assert_eq!(
            default_knob.action.describe(),
            "toggle_focus:antigravity.exe"
        );
        assert_eq!(
            default_profile.chord_flags(),
            ChordFlags {
                k1: false,
                k2: false,
                k3: true,
            }
        );
        assert_eq!(
            default_profile.binding_for(BindingSlot::K3KnobCw).action.describe(),
            "clutch:Alt|Tab"
        );
        assert_eq!(
            default_profile.binding_for(BindingSlot::K3KnobCcw).action.describe(),
            "clutch:Alt|Shift+Tab"
        );
        assert_eq!(
            default_profile.binding_for(BindingSlot::ShiftKnobCw).action,
            Action::None
        );
        assert_eq!(
            default_profile.binding_for(BindingSlot::ShiftKnobCcw).action,
            Action::None
        );
    }

    #[test]
    fn supports_qualified_refs_sequences_and_legacy_tables() {
        let toml = r#"
[functions]
escape = "key:Esc"
scroll_down = { type = "scroll", delta = -5 }

[harnesses.demo]
processes = ["demo.exe"]
[harnesses.demo.functions]
submit = "key:Enter"
compact_now = { type = "sequence", steps = ["fn:global.escape", "delay:50", "text:/compact\n", "delay:50ms", { type = "delay", ms = 25 }, "fn:submit"] }

[harnesses.other]
processes = ["other.exe"]
[harnesses.other.functions]
ping = "hold:Alt+P"

[[profiles]]
name = "demo-title"
harness = "demo"
title_contains = ["alpha"]
[profiles.bindings]
k1 = "fn:other.ping"
k2 = "fn:compact_now"
k3 = { type = "tap", keys = "Ctrl+/" }
knob_press = { type = "fn", name = "global.escape" }
knob_cw = "fn:scroll_down"
knob_ccw = "none"
"#;
        let cfg = parse_config(toml).unwrap();
        let w = ActiveWindow {
            process: "demo.exe".into(),
            title: "Session alpha".into(),
        };
        let p = cfg.match_profile(&w).unwrap();
        assert_eq!(p.name, "demo-title");
        assert_eq!(p.binding_for(BindingSlot::K1).function.as_deref(), Some("other.ping"));
        assert_eq!(p.binding_for(BindingSlot::K1).action.describe(), "hold:Alt+P");
        assert_eq!(
            p.binding_for(BindingSlot::K2).action.describe(),
            "sequence:[key:Esc, delay:50ms, text:/compact\\n, delay:50ms, delay:25ms, key:Enter]"
        );
        assert_eq!(p.binding_for(BindingSlot::K3).action.describe(), "key:Ctrl+/");
        assert_eq!(
            p.binding_for(BindingSlot::KnobPress).function.as_deref(),
            Some("global.escape")
        );
        assert_eq!(p.binding_for(BindingSlot::KnobCw).action.describe(), "scroll:-5");
        assert_eq!(p.binding_for(BindingSlot::KnobCcw).action.describe(), "none");
    }

    #[test]
    fn title_filter_narrowing_works() {
        let toml = r#"
[[profiles]]
name = "codex-tab"
processes = ["windowsterminal.exe"]
title_contains = ["codex"]
[profiles.bindings]
k2 = { type = "tap", keys = "Enter" }

[[profiles]]
name = "claude-tab"
processes = ["windowsterminal.exe"]
title_contains = ["claude"]
[profiles.bindings]
k2 = { type = "tap", keys = "Space" }

[[profiles]]
name = "default"
default = true
[profiles.bindings]
k2 = { type = "tap", keys = "Tab" }
"#;
        let cfg = parse_config(toml).unwrap();
        let w = ActiveWindow {
            process: "windowsterminal.exe".into(),
            title: "My Claude session".into(),
        };
        assert_eq!(cfg.match_profile(&w).unwrap().name, "claude-tab");
    }

    #[test]
    fn rejects_invalid_references_cycles_and_prefixes() {
        let unknown_harness = r#"
[[profiles]]
name = "bad"
harness = "missing"
[profiles.bindings]
k1 = "key:Enter"
"#;
        assert!(parse_config(unknown_harness).is_err());

        let unknown_fn = r#"
[[profiles]]
name = "bad"
[profiles.bindings]
k1 = "fn:does_not_exist"
"#;
        assert!(parse_config(unknown_fn).is_err());

        let cycle = r#"
[functions]
a = "fn:b"
b = "fn:a"
"#;
        let err = format!("{:#}", parse_config(cycle).unwrap_err());
        assert!(err.contains("cyclic"), "expected cycle error, got: {err}");

        let bad_prefix = r#"
[[profiles]]
name = "bad"
[profiles.bindings]
k1 = "bogus:Enter"
"#;
        assert!(parse_config(bad_prefix).is_err());

        let empty_focus_shorthand = r#"
[[profiles]]
name = "bad"
[profiles.bindings]
k1 = "focus:"
"#;
        assert!(parse_config(empty_focus_shorthand).is_err());

        let empty_focus_table = r#"
[[profiles]]
name = "bad"
[profiles.bindings]
k1 = { type = "focus" }
"#;
        assert!(parse_config(empty_focus_table).is_err());

        let empty_toggle_shorthand = r#"
[[profiles]]
name = "bad"
[profiles.bindings]
k1 = "toggle_focus:"
"#;
        assert!(parse_config(empty_toggle_shorthand).is_err());

        let empty_toggle_table = r#"
[[profiles]]
name = "bad"
[profiles.bindings]
k1 = { type = "toggle_focus" }
"#;
        assert!(parse_config(empty_toggle_table).is_err());

        let bad_clutch = r#"
[[profiles]]
name = "bad"
[profiles.bindings]
k3_knob_cw = "clutch:Alt"
"#;
        assert!(parse_config(bad_clutch).is_err());
    }

    #[test]
    fn parses_clutch_shorthand_and_table() {
        let toml = r#"
[[profiles]]
name = "default"
default = true
[profiles.bindings]
k3_knob_cw = "clutch:Alt|Tab"
k3_knob_ccw = "clutch:Alt|Shift+Tab"
k2_knob_cw = { type = "clutch", hold = "Ctrl", tap = "Tab" }
"#;
        let cfg = parse_config(toml).unwrap();
        let p = &cfg.profiles[0];
        assert_eq!(
            p.chord_flags(),
            ChordFlags {
                k1: false,
                k2: true,
                k3: true,
            }
        );
        assert_eq!(
            p.binding_for(BindingSlot::K3KnobCw).action.describe(),
            "clutch:Alt|Tab"
        );
        assert_eq!(
            p.binding_for(BindingSlot::K3KnobCcw).action.describe(),
            "clutch:Alt|Shift+Tab"
        );
        assert_eq!(
            p.binding_for(BindingSlot::K2KnobCw).action.describe(),
            "clutch:Ctrl|Tab"
        );
    }

    #[test]
    fn parses_focus_shorthand_and_table() {
        let toml = r#"
[[profiles]]
name = "default"
default = true
[profiles.bindings]
k1 = "focus:antigravity.exe"
k2 = "focus:windowsterminal.exe|claude"
k3 = { type = "focus", process = "code.exe", title_contains = "vibekey" }
shift_k1 = "toggle_focus:antigravity.exe"
shift_k2 = "toggle_focus:windowsterminal.exe|claude"
shift_k3 = { type = "toggle_focus", process = "code.exe", title_contains = "vibekey" }
"#;
        let cfg = parse_config(toml).unwrap();
        let p = &cfg.profiles[0];
        assert_eq!(
            p.binding_for(BindingSlot::K1).action.describe(),
            "focus:antigravity.exe"
        );
        assert_eq!(
            p.binding_for(BindingSlot::K2).action.describe(),
            "focus:windowsterminal.exe|claude"
        );
        assert_eq!(
            p.binding_for(BindingSlot::K3).action.describe(),
            "focus:code.exe|vibekey"
        );
        assert_eq!(
            p.binding_for(BindingSlot::ShiftK1).action.describe(),
            "toggle_focus:antigravity.exe"
        );
        assert_eq!(
            p.binding_for(BindingSlot::ShiftK2).action.describe(),
            "toggle_focus:windowsterminal.exe|claude"
        );
        assert_eq!(
            p.binding_for(BindingSlot::ShiftK3).action.describe(),
            "toggle_focus:code.exe|vibekey"
        );
    }

    #[test]
    fn audio_config_defaults_and_overrides() {
        let minimal = parse_config("").expect("empty config must parse with defaults");
        assert!(minimal.audio.ensure_mic_default);
        assert_eq!(minimal.audio.mic_match, vec!["vibe key", "au05"]);
        assert!(minimal.audio.unmute_mic);
        assert_eq!(minimal.audio.min_mic_volume_percent, None);
        assert!(minimal.audio.avoid_vibekey_output);

        let default_cfg = parse_config(default_config_toml()).expect("default config must parse");
        assert!(default_cfg.audio.ensure_mic_default);
        assert_eq!(default_cfg.audio.mic_match, vec!["vibe key", "au05"]);
        assert!(default_cfg.audio.unmute_mic);
        assert_eq!(default_cfg.audio.min_mic_volume_percent, None);
        assert!(default_cfg.audio.avoid_vibekey_output);

        let custom_toml = r#"
[audio]
ensure_mic_default = false
mic_match = ["my mic", "usb"]
unmute_mic = false
min_mic_volume_percent = 75
avoid_vibekey_output = false
"#;
        let custom = parse_config(custom_toml).expect("custom audio config must parse");
        assert!(!custom.audio.ensure_mic_default);
        assert_eq!(custom.audio.mic_match, vec!["my mic", "usb"]);
        assert!(!custom.audio.unmute_mic);
        assert_eq!(custom.audio.min_mic_volume_percent, Some(75));
        assert!(!custom.audio.avoid_vibekey_output);
    }
}

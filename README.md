# vibekey

Native Windows Bluetooth Classic SPP (`RFCOMM`) daemon and CLI for the **Ulanzi AU05 Vibe Key**, built in Rust to replace Ulanzi Studio with zero bloat and AI-coding-harness-first mappings.

## Features

- **Direct Bluetooth Classic RFCOMM** — connects straight to the paired `Vibe Key` / `AU05` over Winsock2 `AF_BTH` (`SPP` UUID `00001101-0000-1000-8000-00805F9B34FB`). No dongle and no hardcoded COM port.
- **Two-Layer Harness Function Mappings** — define logical function names (`<domain>_<action>`) to hotkeys once per AI harness (`[harnesses.<id>.functions]`) or globally (`[functions]`), then map physical Vibe Key slots using either function names (`"fn:agent_send"`) or direct key names (`"key:Esc"`).
- **Per-App & Window-Title Profiles** — switches mappings with 0 ms overhead based on foreground executable and window title (inheriting `processes` and `title_contains` from the profile's `harness`).
- **Zero-Latency Base Layer + Chord & Shift Layers** — keys without knob chords fire immediately on press. Keys with knob chords bound (e.g. `k3_knob_cw` / `k3_knob_ccw`) tap on release, or hold a sticky modifier clutch across knob turns (such as `K3` + knob for live Windows `Alt+Tab` app switching). `KnobPress` also acts as a Shift modifier.
- **Layout-Independent Text Macros** — uses `KEYEVENTF_UNICODE` so `/plan` and `/compact` type identically on QWERTZ and QWERTY keyboards.
- **BT HID Suppression & Offline Fallback** — optionally writes harmless `F19`–`F24` onboard bindings while running so BT HID does not duplicate keystrokes, and restores `F13`/`Enter`/`Esc`/`Shift+Tab`/wheel on clean exit.
- **Automatic Windows Audio Configuration** — on startup and Bluetooth reconnect, ensures the Vibe Key microphone is set as Windows default input across `Console`, `Multimedia`, and `Communications` (unmuting if needed) and keeps the speakerless Vibe Key Hands-Free playback endpoint off Windows Render roles.
- **Yellow Indicator LED Hook Server** — exposes `http://127.0.0.1:17420` so AI coding harnesses can reflect running / waiting / idle states on the Vibe Key LED.

## Requirements

- Windows 10/11 with the Vibe Key paired over Bluetooth (`fw 4.6.8+`).
- Close **Ulanzi Studio** before running `vibekey` so only one host owns the RFCOMM SPP channel.

## Build

```powershell
cargo test
cargo build --release
```

Binary output: `target\release\vibekey.exe`

## CLI Usage

```powershell
# Read-only hardware diagnostic (discovers, connects, authenticates, logs events)
.\target\release\vibekey.exe probe --seconds 10

# Run the daemon with per-app remapping + localhost LED server
.\target\release\vibekey.exe run --config vibekey.toml

# Inspect every function name and its resolved key name / Vibe Key slot mapping
.\target\release\vibekey.exe inspect --config vibekey.toml
.\target\release\vibekey.exe inspect --config vibekey.toml --harness antigravity_desktop

# Inspect foreground window process names and titles when authoring profiles
.\target\release\vibekey.exe windows

# Inspect or fix Windows microphone/speaker defaults for the Vibe Key
.\target\release\vibekey.exe audio
.\target\release\vibekey.exe audio --fix

# Control the yellow indicator LED (uses running daemon or direct SPP)
.\target\release\vibekey.exe led off
.\target\release\vibekey.exe led solid --brightness 5
.\target\release\vibekey.exe led breathe --slot 0

# Configure onboard standby/sleep timers in seconds (0 = disabled)
.\target\release\vibekey.exe sleep-config --standby 0 --sleep 3600

# Explicitly flash onboard shortcuts
.\target\release\vibekey.exe flash-fallback
.\target\release\vibekey.exe flash-noop

# Regenerate default config (Antigravity Desktop)
.\target\release\vibekey.exe init-config --path vibekey.toml --force
```

## AI-Harness LED Hooks

While `vibekey run` is active, call the localhost HTTP API from your harness hooks:

```powershell
# Status
Invoke-RestMethod http://127.0.0.1:17420/status

# Waiting for approval (bright solid)
Invoke-RestMethod -Method Post "http://127.0.0.1:17420/led/solid?brightness=6"

# Agent running (breathe)
Invoke-RestMethod -Method Post "http://127.0.0.1:17420/led/breathe?slot=0"

# Idle (off)
Invoke-RestMethod -Method Post "http://127.0.0.1:17420/led/off"
```

## Configuration (`vibekey.toml`)

`vibekey.toml` separates **what a harness does** from **which Vibe Key button triggers it**:

1. **`[audio]`** — controls automatic Windows audio checks (`ensure_mic_default`, `mic_match`, `unmute_mic`, optional `min_mic_volume_percent`, and `avoid_vibekey_output`; bypass temporarily with `vibekey run --no-audio`).
2. **`[functions]`** — shared/global function-to-action mappings (e.g. `scroll_down`, `dictation_hold`, `copy`, `paste`).
3. **`[harnesses.<id>]`** — per-harness process matchers and **`[harnesses.<id>.functions]`** registry (using `<domain>_<action>` `snake_case` names such as `agent_send`, `voice_toggle`, `picker_model`). Ships with `antigravity_desktop` mapped to the official Antigravity Desktop Windows shortcuts.
4. **`[[profiles]]`** — matches foreground windows (inheriting `processes` / `title_contains` from `harness` when omitted) and binds Vibe Key slots (`k1`, `k2`, `k3`, `knob_press`, `knob_cw`, `knob_ccw`, `shift_k1`, `shift_k2`, `shift_k3`, `shift_knob_cw`, `shift_knob_ccw`, plus key+knob chords `k1_knob_cw`, `k1_knob_ccw`, `k2_knob_cw`, `k2_knob_ccw`, `k3_knob_cw`, `k3_knob_ccw`).

### Unified Action Shorthand (Function Names + Key Names)

- `"fn:<name>"` — resolves `<name>` in the profile's `harness` first, then global `[functions]`
- `"fn:<harness>.<name>"` — explicit cross-harness function reference
- `"fn:global.<name>"` — explicit global `[functions]` reference (alias: `fn:common.<name>`)
- `"key:<Chord>"` — tap key chord (e.g. `"key:Esc"`, `"key:Ctrl+L"`, `"key:Ctrl+/"`, `"key:Alt+Shift+Backspace"`)
- `"hold:<Chord>"` — hold chord while pressed (released automatically on key up, disconnect, or exit)
- `"text:<String>"` — layout-independent Unicode macro (`\n` sends `Enter`)
- `"scroll:<Delta>"` — mouse wheel delta (negative = scroll down, positive = scroll up)
- `"delay:<ms>"` — pause in milliseconds between sequence steps (e.g. `"delay:50ms"`, alias: `"sleep:<ms>"`)
- `"focus:<process>"` — bring a visible window to the foreground (optional title filter: `"focus:<process>|<title>"`, e.g. `"focus:antigravity.exe"` or `"focus:windowsterminal.exe|claude"`)
- `"toggle_focus:<process>"` — toggle between the target app and whichever other app was active before jumping to it (optional title filter: `"toggle_focus:<process>|<title>"`, alias: `"toggle-focus:"`)
- `"clutch:<HoldKeys>|<TapChord>"` — hold modifier(s) down across repeated knob turns and release automatically when the chord key is released (e.g. `"clutch:Alt|Tab"`, `"clutch:Alt|Shift+Tab"` for live Windows `Alt+Tab` app switching)
- `"none"` — unbound / no-op

Supported punctuation key names include both symbols and words: `;`/`Semicolon`, `/`/`Slash`, `` ` ``/`Backtick`, `[`/`LeftBracket`, `\`/`Backslash`, `]`/`RightBracket`, `'`/`Quote`, `,`/`Comma`, `-`/`Minus`, `.`/`Period`, and `=`/`Equal`/`Plus`.

### Legacy Structured Table Syntax

Still supported anywhere an action string is accepted (including inside `sequence` steps):

- `{ type = "fn", name = "agent_send" }`
- `{ type = "tap", keys = "Shift+Tab" }`
- `{ type = "hold", keys = "Win+H" }`
- `{ type = "text", text = "/compact\n" }`
- `{ type = "scroll", delta = -3 }`
- `{ type = "delay", ms = 50 }`
- `{ type = "focus", process = "antigravity.exe", title_contains = "..." }` (`title_contains` optional)
- `{ type = "toggle_focus", process = "antigravity.exe", title_contains = "..." }` (`title_contains` optional)
- `{ type = "clutch", hold = "Alt", tap = "Tab" }`
- `{ type = "sequence", steps = [ "fn:agent_focus_input", "delay:50ms", "fn:voice_toggle" ] }`
- `{ type = "none" }`

> **Note on non-US keyboard layouts (e.g. German QWERTZ):** Win32 `VK_OEM_*` codes correspond to US QWERTY physical key positions. If a punctuation hotkey (`Ctrl+/`, `Ctrl+;`, `Ctrl+[`, `Ctrl+]`) differs on your layout, either customize it in Antigravity Desktop (**Settings > Shortcuts**, `Ctrl+Shift+/`) or override that single entry in `[harnesses.antigravity_desktop.functions]` without editing your profile bindings.

//! Win32 `SendInput` wrapper with layout-independent Unicode text typing,
//! chord parsing, mouse wheel scrolling, and held-key tracking.

use std::collections::HashMap;
use std::mem::{size_of, zeroed};

use anyhow::{bail, Result};
use tracing::{info, warn};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC, MOUSEEVENTF_WHEEL,
    MOUSEINPUT, VK_BACK, VK_CONTROL,
    VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_F10, VK_F11, VK_F12, VK_F13, VK_F14, VK_F15,
    VK_F16, VK_F17, VK_F18, VK_F19, VK_F2, VK_F20, VK_F21, VK_F22, VK_F23, VK_F24, VK_F3, VK_F4,
    VK_F5, VK_F6, VK_F7, VK_F8, VK_F9, VK_HOME, VK_INSERT, VK_LEFT, VK_LMENU, VK_LWIN, VK_MENU,
    VK_NEXT, VK_OEM_1, VK_OEM_2, VK_OEM_3, VK_OEM_4, VK_OEM_5, VK_OEM_6, VK_OEM_7, VK_OEM_COMMA,
    VK_OEM_MINUS, VK_OEM_PERIOD, VK_OEM_PLUS, VK_PRIOR, VK_RCONTROL, VK_RETURN, VK_RIGHT, VK_RMENU,
    VK_RSHIFT, VK_RWIN, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
};

/// Standard Windows mouse wheel notch delta (`WHEEL_DELTA`).
const WHEEL_DELTA: i32 = 120;

use crate::protocol::Control;
use crate::state_machine::BindingSlot;

/// A keyboard chord: zero or more modifiers + a primary virtual key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chord {
    pub modifiers: Vec<u16>,
    pub key: u16,
}

impl Chord {
    /// Parses human-readable chord syntax like `"Shift+Tab"`, `"Ctrl+Shift+G"`,
    /// `"Win+H"`, `"Alt+M"`, `"Ctrl+/"`, `"Enter"`, `"Esc"`, `"F13"`..`"F24"`.
    pub fn parse(spec: &str) -> Result<Self> {
        let trimmed = spec.trim();
        if trimmed.is_empty() {
            bail!("empty key chord");
        }

        let parts: Vec<&str> = trimmed.split('+').map(str::trim).collect();
        if parts.iter().any(|p| p.is_empty()) {
            bail!(
                "invalid chord '{spec}': empty key segment around '+' (use 'Equal' or 'Plus' for the '='/'+'' key)"
            );
        }

        let mut modifiers = Vec::new();
        for &m in &parts[..parts.len() - 1] {
            let vk = parse_modifier(m)
                .ok_or_else(|| anyhow::anyhow!("unknown modifier '{m}' in chord '{spec}'"))?;
            modifiers.push(vk);
        }

        let key_str = parts[parts.len() - 1];
        let key = parse_vk(key_str)
            .ok_or_else(|| anyhow::anyhow!("unknown key '{key_str}' in chord '{spec}'"))?;

        Ok(Self { modifiers, key })
    }

    /// Formats the chord into canonical human-readable key syntax (e.g. `"Ctrl+/"`,
    /// `"Alt+Shift+Backspace"`, `"Enter"`).
    pub fn format(&self) -> String {
        format_vk_list_with_key(&self.modifiers, self.key)
    }
}

/// Parses one or more `+`-separated modifiers/keys to hold down (e.g. `"Alt"`, `"Ctrl+Shift"`).
pub fn parse_vk_list(spec: &str) -> Result<Vec<u16>> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        bail!("empty hold key list");
    }
    let parts: Vec<&str> = trimmed.split('+').map(str::trim).collect();
    if parts.iter().any(|p| p.is_empty()) {
        bail!(
            "invalid key list '{spec}': empty key segment around '+' (use 'Equal' or 'Plus' for the '='/'+'' key)"
        );
    }
    let mut vks = Vec::with_capacity(parts.len());
    for part in parts {
        let vk = parse_modifier(part)
            .or_else(|| parse_vk(part))
            .ok_or_else(|| anyhow::anyhow!("unknown key '{part}' in hold list '{spec}'"))?;
        vks.push(vk);
    }
    Ok(vks)
}

/// Formats a list of virtual keys joined by `+`.
pub fn format_vk_list(vks: &[u16]) -> String {
    vks.iter()
        .map(|&vk| format_vk(vk))
        .collect::<Vec<_>>()
        .join("+")
}

fn format_vk_list_with_key(mods: &[u16], key: u16) -> String {
    let mut parts: Vec<String> = mods.iter().map(|&vk| format_vk(vk)).collect();
    parts.push(format_vk(key));
    parts.join("+")
}

fn parse_modifier(name: &str) -> Option<u16> {
    let vk = match name.to_ascii_lowercase().as_str() {
        "ctrl" | "control" | "lctrl" => VK_CONTROL,
        "rctrl" => VK_RCONTROL,
        "shift" | "lshift" => VK_SHIFT,
        "rshift" => VK_RSHIFT,
        "alt" | "lalt" => VK_MENU,
        "ralt" | "altgr" => VK_RMENU,
        "lmenu" => VK_LMENU,
        "win" | "super" | "meta" | "lwin" => VK_LWIN,
        "rwin" => VK_RWIN,
        _ => return None,
    };
    Some(vk)
}

fn format_vk(vk: u16) -> String {
    match vk {
        VK_CONTROL => "Ctrl".into(),
        VK_RCONTROL => "RCtrl".into(),
        VK_SHIFT => "Shift".into(),
        VK_RSHIFT => "RShift".into(),
        VK_MENU | VK_LMENU => "Alt".into(),
        VK_RMENU => "RAlt".into(),
        VK_LWIN => "Win".into(),
        VK_RWIN => "RWin".into(),
        VK_RETURN => "Enter".into(),
        VK_ESCAPE => "Esc".into(),
        VK_TAB => "Tab".into(),
        VK_SPACE => "Space".into(),
        VK_BACK => "Backspace".into(),
        VK_DELETE => "Delete".into(),
        VK_INSERT => "Insert".into(),
        VK_HOME => "Home".into(),
        VK_END => "End".into(),
        VK_PRIOR => "PageUp".into(),
        VK_NEXT => "PageDown".into(),
        VK_UP => "Up".into(),
        VK_DOWN => "Down".into(),
        VK_LEFT => "Left".into(),
        VK_RIGHT => "Right".into(),
        VK_F1 => "F1".into(),
        VK_F2 => "F2".into(),
        VK_F3 => "F3".into(),
        VK_F4 => "F4".into(),
        VK_F5 => "F5".into(),
        VK_F6 => "F6".into(),
        VK_F7 => "F7".into(),
        VK_F8 => "F8".into(),
        VK_F9 => "F9".into(),
        VK_F10 => "F10".into(),
        VK_F11 => "F11".into(),
        VK_F12 => "F12".into(),
        VK_F13 => "F13".into(),
        VK_F14 => "F14".into(),
        VK_F15 => "F15".into(),
        VK_F16 => "F16".into(),
        VK_F17 => "F17".into(),
        VK_F18 => "F18".into(),
        VK_F19 => "F19".into(),
        VK_F20 => "F20".into(),
        VK_F21 => "F21".into(),
        VK_F22 => "F22".into(),
        VK_F23 => "F23".into(),
        VK_F24 => "F24".into(),
        VK_OEM_1 => ";".into(),
        VK_OEM_2 => "/".into(),
        VK_OEM_3 => "`".into(),
        VK_OEM_4 => "[".into(),
        VK_OEM_5 => "\\".into(),
        VK_OEM_6 => "]".into(),
        VK_OEM_7 => "'".into(),
        VK_OEM_COMMA => ",".into(),
        VK_OEM_MINUS => "-".into(),
        VK_OEM_PERIOD => ".".into(),
        VK_OEM_PLUS => "=".into(),
        c if (b'A' as u16..=b'Z' as u16).contains(&c)
            || (b'0' as u16..=b'9' as u16).contains(&c) =>
        {
            (c as u8 as char).to_string()
        }
        other => format!("VK_0x{other:02X}"),
    }
}

fn parse_vk(name: &str) -> Option<u16> {
    let lower = name.to_ascii_lowercase();
    let vk = match lower.as_str() {
        "enter" | "return" => VK_RETURN,
        "esc" | "escape" => VK_ESCAPE,
        "tab" => VK_TAB,
        "space" => VK_SPACE,
        "backspace" | "bs" => VK_BACK,
        "delete" | "del" => VK_DELETE,
        "insert" | "ins" => VK_INSERT,
        "home" => VK_HOME,
        "end" => VK_END,
        "pageup" | "pgup" | "prior" => VK_PRIOR,
        "pagedown" | "pgdn" | "next" => VK_NEXT,
        "up" => VK_UP,
        "down" => VK_DOWN,
        "left" => VK_LEFT,
        "right" => VK_RIGHT,
        "ctrl" | "control" => VK_CONTROL,
        "shift" => VK_SHIFT,
        "alt" => VK_MENU,
        "win" | "super" | "meta" | "lwin" => VK_LWIN,
        "rwin" => VK_RWIN,
        "f1" => VK_F1,
        "f2" => VK_F2,
        "f3" => VK_F3,
        "f4" => VK_F4,
        "f5" => VK_F5,
        "f6" => VK_F6,
        "f7" => VK_F7,
        "f8" => VK_F8,
        "f9" => VK_F9,
        "f10" => VK_F10,
        "f11" => VK_F11,
        "f12" => VK_F12,
        "f13" => VK_F13,
        "f14" => VK_F14,
        "f15" => VK_F15,
        "f16" => VK_F16,
        "f17" => VK_F17,
        "f18" => VK_F18,
        "f19" => VK_F19,
        "f20" => VK_F20,
        "f21" => VK_F21,
        "f22" => VK_F22,
        "f23" => VK_F23,
        "f24" => VK_F24,
        ";" | "semicolon" => VK_OEM_1,
        "/" | "slash" => VK_OEM_2,
        "`" | "backtick" | "grave" => VK_OEM_3,
        "[" | "leftbracket" | "lbracket" => VK_OEM_4,
        "\\" | "backslash" => VK_OEM_5,
        "]" | "rightbracket" | "rbracket" => VK_OEM_6,
        "'" | "quote" | "apostrophe" => VK_OEM_7,
        "," | "comma" => VK_OEM_COMMA,
        "-" | "minus" => VK_OEM_MINUS,
        "." | "period" | "dot" => VK_OEM_PERIOD,
        "=" | "equal" | "equals" | "plus" => VK_OEM_PLUS,
        s if s.len() == 1 => {
            let ch = s.as_bytes()[0];
            if ch.is_ascii_alphabetic() {
                ch.to_ascii_uppercase() as u16
            } else if ch.is_ascii_digit() {
                ch as u16
            } else {
                return None;
            }
        }
        _ => return None,
    };
    Some(vk)
}

fn is_extended_key(vk: u16) -> bool {
    matches!(
        vk,
        VK_INSERT
            | VK_DELETE
            | VK_HOME
            | VK_END
            | VK_PRIOR
            | VK_NEXT
            | VK_LEFT
            | VK_RIGHT
            | VK_UP
            | VK_DOWN
            | VK_LWIN
            | VK_RWIN
            | VK_RCONTROL
            | VK_RMENU
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Tap(Chord),
    Hold(Chord),
    Text(String),
    Scroll(i32),
    Delay(u64),
    Focus {
        process: String,
        title_contains: Option<String>,
    },
    ToggleFocus {
        process: String,
        title_contains: Option<String>,
    },
    Clutch {
        hold: Vec<u16>,
        tap: Chord,
    },
    Sequence(Vec<Action>),
    None,
}

impl Action {
    /// Returns a canonical human-readable description matching the shorthand config syntax.
    pub fn describe(&self) -> String {
        match self {
            Self::Tap(chord) => format!("key:{}", chord.format()),
            Self::Hold(chord) => format!("hold:{}", chord.format()),
            Self::Text(text) => format!("text:{}", escape_text(text)),
            Self::Scroll(delta) => format!("scroll:{delta}"),
            Self::Delay(ms) => format!("delay:{ms}ms"),
            Self::Focus {
                process,
                title_contains: None,
            } => format!("focus:{process}"),
            Self::Focus {
                process,
                title_contains: Some(title),
            } => format!("focus:{process}|{title}"),
            Self::ToggleFocus {
                process,
                title_contains: None,
            } => format!("toggle_focus:{process}"),
            Self::ToggleFocus {
                process,
                title_contains: Some(title),
            } => format!("toggle_focus:{process}|{title}"),
            Self::Clutch { hold, tap } => {
                format!("clutch:{}|{}", format_vk_list(hold), tap.format())
            }
            Self::Sequence(steps) => {
                let inner: Vec<String> = steps.iter().map(Self::describe).collect();
                format!("sequence:[{}]", inner.join(", "))
            }
            Self::None => "none".into(),
        }
    }
}

fn escape_text(s: &str) -> String {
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

/// Injects keyboard/mouse input via Win32 `SendInput` and tracks active `Hold` actions
/// so no key can ever stay stuck across profile switches, disconnects, or exit.
#[derive(Default)]
pub struct InputEngine {
    active_holds: HashMap<u8, Chord>,
    active_clutches: HashMap<Control, Vec<u16>>,
    toggle_return_hwnds: HashMap<(String, Option<String>), usize>,
}

impl InputEngine {
    pub fn new() -> Self {
        Self::default()
    }

    /// Executes an action on physical press (for `BindingSlot` press events).
    /// Returns the number of Win32 `INPUT` events delivered by `SendInput`.
    pub fn execute_press(&mut self, slot: BindingSlot, action: &Action) -> u32 {
        match action {
            Action::Tap(chord) => send_chord_tap(chord),
            Action::Hold(chord) => {
                // Release any previous hold on the same slot first.
                let key = slot_id(slot);
                let mut sent = 0;
                if let Some(prev) = self.active_holds.remove(&key) {
                    sent += send_chord_up(&prev);
                }
                sent += send_chord_down(chord);
                self.active_holds.insert(key, chord.clone());
                sent
            }
            Action::Text(text) => send_unicode_text(text),
            Action::Scroll(delta) => send_wheel(*delta),
            Action::Delay(ms) => {
                std::thread::sleep(std::time::Duration::from_millis(*ms));
                0
            }
            Action::Focus {
                process,
                title_contains,
            } => execute_focus(process, title_contains.as_deref()),
            Action::ToggleFocus {
                process,
                title_contains,
            } => self.execute_toggle_focus(process, title_contains.as_deref()),
            Action::Clutch { hold, tap } => {
                self.execute_clutch(slot.clutch_owner(), hold, tap)
            }
            Action::Sequence(steps) => {
                let mut sent = 0;
                if let Some((last, head)) = steps.split_last() {
                    for step in head {
                        sent += self.execute_tap(step);
                    }
                    sent += self.execute_press(slot, last);
                }
                sent
            }
            Action::None => 0,
        }
    }

    /// Executes release for a slot (only releases if that slot started a `Hold`).
    pub fn execute_release(&mut self, slot: BindingSlot) -> Option<(Chord, u32)> {
        let key = slot_id(slot);
        let chord = self.active_holds.remove(&key)?;
        let sent = send_chord_up(&chord);
        Some((chord, sent))
    }

    /// Releases any sticky `Clutch` modifiers owned by `owner`.
    pub fn release_clutch(&mut self, owner: Control) -> Option<(Vec<u16>, u32)> {
        let keys = self.active_clutches.remove(&owner)?;
        let sent = send_keys_up(&keys);
        Some((keys, sent))
    }

    /// Executes a complete tap action (used for dual-role key release when not chorded).
    /// Returns the number of Win32 `INPUT` events delivered by `SendInput`.
    pub fn execute_tap(&mut self, action: &Action) -> u32 {
        match action {
            Action::Tap(chord) | Action::Hold(chord) => send_chord_tap(chord),
            Action::Text(text) => send_unicode_text(text),
            Action::Scroll(delta) => send_wheel(*delta),
            Action::Delay(ms) => {
                std::thread::sleep(std::time::Duration::from_millis(*ms));
                0
            }
            Action::Focus {
                process,
                title_contains,
            } => execute_focus(process, title_contains.as_deref()),
            Action::ToggleFocus {
                process,
                title_contains,
            } => self.execute_toggle_focus(process, title_contains.as_deref()),
            Action::Clutch { hold, tap } => {
                // Safe fallback if ever invoked as a standalone tap: hold, tap, release immediately.
                let mut sent = send_keys_down(hold);
                sent += send_chord_tap(tap);
                sent += send_keys_up(hold);
                sent
            }
            Action::Sequence(steps) => {
                let mut sent = 0;
                for step in steps {
                    sent += self.execute_tap(step);
                }
                sent
            }
            Action::None => 0,
        }
    }

    /// Releases every currently held chord and sticky clutch (called on disconnect / shutdown).
    pub fn release_all(&mut self) {
        for (_, chord) in self.active_holds.drain() {
            send_chord_up(&chord);
        }
        for (_, keys) in self.active_clutches.drain() {
            send_keys_up(&keys);
        }
    }

    fn execute_clutch(&mut self, owner: Control, hold: &[u16], tap: &Chord) -> u32 {
        let mut sent = 0;
        let already_held = match self.active_clutches.get(&owner) {
            Some(prev) if prev.as_slice() == hold => true,
            Some(_) => {
                if let Some(prev) = self.active_clutches.remove(&owner) {
                    sent += send_keys_up(&prev);
                }
                false
            }
            None => false,
        };
        if !already_held {
            sent += send_keys_down(hold);
            self.active_clutches.insert(owner, hold.to_vec());
        }
        sent += send_chord_tap(tap);
        sent
    }

    fn execute_toggle_focus(&mut self, process: &str, title_contains: Option<&str>) -> u32 {
        let key = (
            process.to_ascii_lowercase(),
            title_contains.map(|t| t.to_ascii_lowercase()),
        );
        let mut saved = self.toggle_return_hwnds.get(&key).copied();
        let result = crate::window::toggle_focus_window(process, title_contains, &mut saved);
        if let Some(h) = saved {
            self.toggle_return_hwnds.insert(key, h);
        }
        match result {
            Some(res) if res.focused => {
                let direction = match res.direction {
                    crate::window::ToggleDirection::ToTarget => "to_target",
                    crate::window::ToggleDirection::ToPrevious => "to_previous",
                };
                info!(
                    direction,
                    process = %res.target.process,
                    title = %res.target.title,
                    "toggled window focus"
                );
                1
            }
            Some(res) => {
                let direction = match res.direction {
                    crate::window::ToggleDirection::ToTarget => "to_target",
                    crate::window::ToggleDirection::ToPrevious => "to_previous",
                };
                warn!(
                    direction,
                    process = %res.target.process,
                    title = %res.target.title,
                    "matched window for toggle but SetForegroundWindow did not gain focus"
                );
                0
            }
            None => {
                warn!(
                    process,
                    title_contains = title_contains.unwrap_or(""),
                    "no matching visible window found to toggle focus"
                );
                0
            }
        }
    }
}

impl Drop for InputEngine {
    fn drop(&mut self) {
        self.release_all();
    }
}

fn execute_focus(process: &str, title_contains: Option<&str>) -> u32 {
    match crate::window::focus_window(process, title_contains) {
        Some(res) if res.focused => {
            info!(
                process = %res.matched.process,
                title = %res.matched.title,
                "focused window"
            );
            1
        }
        Some(res) => {
            warn!(
                process = %res.matched.process,
                title = %res.matched.title,
                "matched window but SetForegroundWindow did not gain focus"
            );
            0
        }
        None => {
            warn!(
                process,
                title_contains = title_contains.unwrap_or(""),
                "no matching visible window found to focus"
            );
            0
        }
    }
}

fn slot_id(slot: BindingSlot) -> u8 {
    match slot {
        BindingSlot::K1 => 0,
        BindingSlot::K2 => 1,
        BindingSlot::K3 => 2,
        BindingSlot::KnobPress => 3,
        BindingSlot::KnobCw => 4,
        BindingSlot::KnobCcw => 5,
        BindingSlot::ShiftK1 => 6,
        BindingSlot::ShiftK2 => 7,
        BindingSlot::ShiftK3 => 8,
        BindingSlot::ShiftKnobCw => 9,
        BindingSlot::ShiftKnobCcw => 10,
        BindingSlot::K1KnobCw => 11,
        BindingSlot::K1KnobCcw => 12,
        BindingSlot::K2KnobCw => 13,
        BindingSlot::K2KnobCcw => 14,
        BindingSlot::K3KnobCw => 15,
        BindingSlot::K3KnobCcw => 16,
    }
}

fn key_input(vk: u16, flags: u32) -> INPUT {
    let mut extra_flags = flags;
    if is_extended_key(vk) {
        extra_flags |= KEYEVENTF_EXTENDEDKEY;
    }
    let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) as u16 };
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: scan,
                dwFlags: extra_flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn unicode_input(code_unit: u16, key_up: bool) -> INPUT {
    let mut flags = KEYEVENTF_UNICODE;
    if key_up {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: 0,
                wScan: code_unit,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn send_inputs(inputs: &[INPUT]) -> u32 {
    if inputs.is_empty() {
        return 0;
    }
    let expected = inputs.len() as u32;
    let sent = unsafe {
        SendInput(expected, inputs.as_ptr(), size_of::<INPUT>() as i32)
    };
    if sent != expected {
        warn!(
            sent,
            expected,
            error = %std::io::Error::last_os_error(),
            "SendInput did not deliver all events (target window may be elevated / UIPI blocked)"
        );
    }
    sent
}

fn send_keys_down(vks: &[u16]) -> u32 {
    let inputs: Vec<INPUT> = vks.iter().map(|&vk| key_input(vk, 0)).collect();
    send_inputs(&inputs)
}

fn send_keys_up(vks: &[u16]) -> u32 {
    let inputs: Vec<INPUT> = vks
        .iter()
        .rev()
        .map(|&vk| key_input(vk, KEYEVENTF_KEYUP))
        .collect();
    send_inputs(&inputs)
}

fn send_chord_down(chord: &Chord) -> u32 {
    let mut inputs = Vec::with_capacity(chord.modifiers.len() + 1);
    for &m in &chord.modifiers {
        inputs.push(key_input(m, 0));
    }
    inputs.push(key_input(chord.key, 0));
    send_inputs(&inputs)
}

fn send_chord_up(chord: &Chord) -> u32 {
    let mut inputs = Vec::with_capacity(chord.modifiers.len() + 1);
    inputs.push(key_input(chord.key, KEYEVENTF_KEYUP));
    for &m in chord.modifiers.iter().rev() {
        inputs.push(key_input(m, KEYEVENTF_KEYUP));
    }
    send_inputs(&inputs)
}

fn send_chord_tap(chord: &Chord) -> u32 {
    let mut inputs = Vec::with_capacity((chord.modifiers.len() + 1) * 2);
    for &m in &chord.modifiers {
        inputs.push(key_input(m, 0));
    }
    inputs.push(key_input(chord.key, 0));
    inputs.push(key_input(chord.key, KEYEVENTF_KEYUP));
    for &m in chord.modifiers.iter().rev() {
        inputs.push(key_input(m, KEYEVENTF_KEYUP));
    }
    send_inputs(&inputs)
}

/// Emits text using `KEYEVENTF_UNICODE` so punctuation like `/` works identically
/// on German (QWERTZ), US (QWERTY), and other layouts. `\n` sends `VK_RETURN`.
fn send_unicode_text(text: &str) -> u32 {
    let mut inputs = Vec::with_capacity(text.len() * 2);
    for ch in text.chars() {
        if ch == '\r' {
            continue;
        }
        if ch == '\n' {
            inputs.push(key_input(VK_RETURN, 0));
            inputs.push(key_input(VK_RETURN, KEYEVENTF_KEYUP));
            continue;
        }
        let mut units = [0u16; 2];
        for &mut u in ch.encode_utf16(&mut units) {
            inputs.push(unicode_input(u, false));
            inputs.push(unicode_input(u, true));
        }
    }
    send_inputs(&inputs)
}

fn send_wheel(delta_notches: i32) -> u32 {
    let mut mi: MOUSEINPUT = unsafe { zeroed() };
    mi.dwFlags = MOUSEEVENTF_WHEEL;
    mi.mouseData = (delta_notches.saturating_mul(WHEEL_DELTA as i32)) as u32;
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi },
    };
    send_inputs(&[input])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_common_chords() {
        assert_eq!(
            Chord::parse("Shift+Tab").unwrap(),
            Chord {
                modifiers: vec![VK_SHIFT],
                key: VK_TAB,
            }
        );
        assert_eq!(
            Chord::parse("Ctrl+Shift+G").unwrap(),
            Chord {
                modifiers: vec![VK_CONTROL, VK_SHIFT],
                key: b'G' as u16,
            }
        );
        assert_eq!(
            Chord::parse("Win+H").unwrap(),
            Chord {
                modifiers: vec![VK_LWIN],
                key: b'H' as u16,
            }
        );
        assert_eq!(
            Chord::parse("Alt+M").unwrap(),
            Chord {
                modifiers: vec![VK_MENU],
                key: b'M' as u16,
            }
        );
        assert_eq!(
            Chord::parse("F24").unwrap(),
            Chord {
                modifiers: vec![],
                key: VK_F24,
            }
        );
        assert_eq!(
            Chord::parse("Ctrl+PageDown").unwrap(),
            Chord {
                modifiers: vec![VK_CONTROL],
                key: VK_NEXT,
            }
        );
        assert_eq!(
            Chord::parse("Esc").unwrap(),
            Chord {
                modifiers: vec![],
                key: VK_ESCAPE,
            }
        );
        assert!(Chord::parse("").is_err());
        assert!(Chord::parse("BogusMod+A").is_err());
        assert!(Chord::parse("Ctrl+NotAKey").is_err());
        assert!(Chord::parse("Ctrl++").is_err());
        assert!(Chord::parse("Ctrl+").is_err());
    }

    #[test]
    fn parses_oem_punctuation_and_antigravity_chords() {
        let cases = [
            ("Ctrl+/", vec![VK_CONTROL], VK_OEM_2, "Ctrl+/"),
            ("Ctrl+Slash", vec![VK_CONTROL], VK_OEM_2, "Ctrl+/"),
            ("Ctrl+;", vec![VK_CONTROL], VK_OEM_1, "Ctrl+;"),
            ("Ctrl+Semicolon", vec![VK_CONTROL], VK_OEM_1, "Ctrl+;"),
            ("Ctrl+.", vec![VK_CONTROL], VK_OEM_PERIOD, "Ctrl+."),
            ("Ctrl+Period", vec![VK_CONTROL], VK_OEM_PERIOD, "Ctrl+."),
            ("Ctrl+,", vec![VK_CONTROL], VK_OEM_COMMA, "Ctrl+,"),
            ("Ctrl+Comma", vec![VK_CONTROL], VK_OEM_COMMA, "Ctrl+,"),
            (
                "Ctrl+Alt+,",
                vec![VK_CONTROL, VK_MENU],
                VK_OEM_COMMA,
                "Ctrl+Alt+,",
            ),
            ("Ctrl+[", vec![VK_CONTROL], VK_OEM_4, "Ctrl+["),
            ("Ctrl+LeftBracket", vec![VK_CONTROL], VK_OEM_4, "Ctrl+["),
            ("Ctrl+]", vec![VK_CONTROL], VK_OEM_6, "Ctrl+]"),
            ("Ctrl+RightBracket", vec![VK_CONTROL], VK_OEM_6, "Ctrl+]"),
            (
                "Ctrl+Alt+[",
                vec![VK_CONTROL, VK_MENU],
                VK_OEM_4,
                "Ctrl+Alt+[",
            ),
            ("Ctrl+`", vec![VK_CONTROL], VK_OEM_3, "Ctrl+`"),
            ("Ctrl+Backtick", vec![VK_CONTROL], VK_OEM_3, "Ctrl+`"),
            ("Ctrl+\\", vec![VK_CONTROL], VK_OEM_5, "Ctrl+\\"),
            ("Ctrl+'", vec![VK_CONTROL], VK_OEM_7, "Ctrl+'"),
            ("Ctrl+=", vec![VK_CONTROL], VK_OEM_PLUS, "Ctrl+="),
            ("Ctrl+Equal", vec![VK_CONTROL], VK_OEM_PLUS, "Ctrl+="),
            ("Ctrl+Plus", vec![VK_CONTROL], VK_OEM_PLUS, "Ctrl+="),
            ("Ctrl+-", vec![VK_CONTROL], VK_OEM_MINUS, "Ctrl+-"),
            ("Ctrl+Minus", vec![VK_CONTROL], VK_OEM_MINUS, "Ctrl+-"),
            (
                "Ctrl+Shift+/",
                vec![VK_CONTROL, VK_SHIFT],
                VK_OEM_2,
                "Ctrl+Shift+/",
            ),
            (
                "Alt+Shift+Backspace",
                vec![VK_MENU, VK_SHIFT],
                VK_BACK,
                "Alt+Shift+Backspace",
            ),
            ("Alt+Up", vec![VK_MENU], VK_UP, "Alt+Up"),
            ("Alt+Down", vec![VK_MENU], VK_DOWN, "Alt+Down"),
        ];

        for (spec, mods, key, formatted) in cases {
            let chord = Chord::parse(spec).unwrap_or_else(|e| panic!("failed '{spec}': {e}"));
            assert_eq!(chord.modifiers, mods, "modifiers mismatch for '{spec}'");
            assert_eq!(chord.key, key, "key mismatch for '{spec}'");
            assert_eq!(chord.format(), formatted, "format mismatch for '{spec}'");
        }
    }

    #[test]
    fn describes_actions() {
        assert_eq!(
            Action::Tap(Chord::parse("Ctrl+/").unwrap()).describe(),
            "key:Ctrl+/"
        );
        assert_eq!(
            Action::Hold(Chord::parse("Ctrl+M").unwrap()).describe(),
            "hold:Ctrl+M"
        );
        assert_eq!(Action::Text("/plan\n".into()).describe(), "text:/plan\\n");
        assert_eq!(Action::Scroll(-3).describe(), "scroll:-3");
        assert_eq!(Action::Delay(50).describe(), "delay:50ms");
        assert_eq!(
            Action::Focus {
                process: "antigravity.exe".into(),
                title_contains: None,
            }
            .describe(),
            "focus:antigravity.exe"
        );
        assert_eq!(
            Action::Focus {
                process: "windowsterminal.exe".into(),
                title_contains: Some("claude".into()),
            }
            .describe(),
            "focus:windowsterminal.exe|claude"
        );
        assert_eq!(
            Action::ToggleFocus {
                process: "antigravity.exe".into(),
                title_contains: None,
            }
            .describe(),
            "toggle_focus:antigravity.exe"
        );
        assert_eq!(
            Action::ToggleFocus {
                process: "windowsterminal.exe".into(),
                title_contains: Some("claude".into()),
            }
            .describe(),
            "toggle_focus:windowsterminal.exe|claude"
        );
        assert_eq!(
            Action::Clutch {
                hold: parse_vk_list("Alt").unwrap(),
                tap: Chord::parse("Tab").unwrap(),
            }
            .describe(),
            "clutch:Alt|Tab"
        );
        assert_eq!(
            Action::Clutch {
                hold: parse_vk_list("Alt").unwrap(),
                tap: Chord::parse("Shift+Tab").unwrap(),
            }
            .describe(),
            "clutch:Alt|Shift+Tab"
        );
        assert_eq!(
            Action::Sequence(vec![
                Action::Tap(Chord::parse("Esc").unwrap()),
                Action::Text("/compact\n".into()),
            ])
            .describe(),
            "sequence:[key:Esc, text:/compact\\n]"
        );
        assert_eq!(Action::None.describe(), "none");
    }

    #[test]
    fn key_input_populates_scan_code() {
        let inp = key_input(VK_RETURN, 0);
        let scan = unsafe { inp.Anonymous.ki.wScan };
        assert_ne!(scan, 0, "expected non-zero hardware scan code for VK_RETURN");
    }

    #[test]
    fn parses_and_formats_vk_lists() {
        assert_eq!(parse_vk_list("Alt").unwrap(), vec![VK_MENU]);
        assert_eq!(
            parse_vk_list("Ctrl+Shift").unwrap(),
            vec![VK_CONTROL, VK_SHIFT]
        );
        assert_eq!(format_vk_list(&[VK_MENU, VK_SHIFT]), "Alt+Shift");
        assert!(parse_vk_list("").is_err());
        assert!(parse_vk_list("Alt+").is_err());
        assert!(parse_vk_list("NotAKey").is_err());
    }
}

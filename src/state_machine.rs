//! Pure, testable gesture state machine (zero Win32 dependencies).
//!
//! Design goals:
//! - Zero added latency on `K2` (Enter) and `K3` (Esc): trigger immediately on press.
//! - `K1` supports push-to-talk `Hold` (press-down on key down, release on key up) or `Tap`.
//! - `KnobPress` doubles as a Shift modifier: holding it and interacting with any other
//!   control fires the Shift-layer binding immediately and suppresses the base `KnobPress`
//!   tap on release. Releasing `KnobPress` without using another control fires the base
//!   `KnobPress` action immediately.

use crate::protocol::Control;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindingSlot {
    K1,
    K2,
    K3,
    KnobPress,
    KnobCw,
    KnobCcw,
    ShiftK1,
    ShiftK2,
    ShiftK3,
    ShiftKnobCw,
    ShiftKnobCcw,
}

impl BindingSlot {
    pub const ALL: [BindingSlot; 11] = [
        Self::K1,
        Self::K2,
        Self::K3,
        Self::KnobPress,
        Self::KnobCw,
        Self::KnobCcw,
        Self::ShiftK1,
        Self::ShiftK2,
        Self::ShiftK3,
        Self::ShiftKnobCw,
        Self::ShiftKnobCcw,
    ];

    pub fn config_name(self) -> &'static str {
        match self {
            Self::K1 => "k1",
            Self::K2 => "k2",
            Self::K3 => "k3",
            Self::KnobPress => "knob_press",
            Self::KnobCw => "knob_cw",
            Self::KnobCcw => "knob_ccw",
            Self::ShiftK1 => "shift_k1",
            Self::ShiftK2 => "shift_k2",
            Self::ShiftK3 => "shift_k3",
            Self::ShiftKnobCw => "shift_knob_cw",
            Self::ShiftKnobCcw => "shift_knob_ccw",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GestureOutput {
    /// Physical press for a slot (trigger `Tap`/`Text`/`Scroll`/`Sequence`, or press `Hold`).
    Press(BindingSlot),
    /// Physical release for a slot (release `Hold` if active).
    Release(BindingSlot),
    /// Complete tap (press + release) emitted on `KnobPress` release when not used as Shift.
    Tap(BindingSlot),
    /// Release all currently held keys (sent on disconnect / shutdown).
    ReleaseAll,
}

#[derive(Debug, Default)]
pub struct GestureState {
    knob_held: bool,
    knob_used_as_shift: bool,
    k1_active_slot: Option<BindingSlot>,
    k2_active_slot: Option<BindingSlot>,
    k3_active_slot: Option<BindingSlot>,
}

impl GestureState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn handle_event(&mut self, control: Control, pressed: bool) -> Vec<GestureOutput> {
        let mut out = Vec::new();
        match control {
            Control::KnobPress => {
                if pressed {
                    if !self.knob_held {
                        self.knob_held = true;
                        self.knob_used_as_shift = false;
                    }
                } else if self.knob_held {
                    let used = self.knob_used_as_shift;
                    self.knob_held = false;
                    self.knob_used_as_shift = false;
                    if !used {
                        out.push(GestureOutput::Tap(BindingSlot::KnobPress));
                    }
                }
            }
            Control::KnobCw => {
                if pressed {
                    let slot = if self.knob_held {
                        self.knob_used_as_shift = true;
                        BindingSlot::ShiftKnobCw
                    } else {
                        BindingSlot::KnobCw
                    };
                    out.push(GestureOutput::Press(slot));
                }
            }
            Control::KnobCcw => {
                if pressed {
                    let slot = if self.knob_held {
                        self.knob_used_as_shift = true;
                        BindingSlot::ShiftKnobCcw
                    } else {
                        BindingSlot::KnobCcw
                    };
                    out.push(GestureOutput::Press(slot));
                }
            }
            Control::K1 => self.handle_key(
                pressed,
                BindingSlot::K1,
                BindingSlot::ShiftK1,
                KeySlot::K1,
                &mut out,
            ),
            Control::K2 => self.handle_key(
                pressed,
                BindingSlot::K2,
                BindingSlot::ShiftK2,
                KeySlot::K2,
                &mut out,
            ),
            Control::K3 => self.handle_key(
                pressed,
                BindingSlot::K3,
                BindingSlot::ShiftK3,
                KeySlot::K3,
                &mut out,
            ),
        }
        out
    }

    pub fn reset(&mut self) -> Vec<GestureOutput> {
        *self = Self::default();
        vec![GestureOutput::ReleaseAll]
    }

    fn handle_key(
        &mut self,
        pressed: bool,
        base: BindingSlot,
        shifted: BindingSlot,
        which: KeySlot,
        out: &mut Vec<GestureOutput>,
    ) {
        let active = match which {
            KeySlot::K1 => &mut self.k1_active_slot,
            KeySlot::K2 => &mut self.k2_active_slot,
            KeySlot::K3 => &mut self.k3_active_slot,
        };

        if pressed {
            let slot = if self.knob_held {
                self.knob_used_as_shift = true;
                shifted
            } else {
                base
            };
            *active = Some(slot);
            out.push(GestureOutput::Press(slot));
        } else if let Some(slot) = active.take() {
            out.push(GestureOutput::Release(slot));
        }
    }
}

enum KeySlot {
    K1,
    K2,
    K3,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_taps_and_ptt_hold() {
        let mut g = GestureState::new();
        assert_eq!(
            g.handle_event(Control::K2, true),
            vec![GestureOutput::Press(BindingSlot::K2)]
        );
        assert_eq!(
            g.handle_event(Control::K2, false),
            vec![GestureOutput::Release(BindingSlot::K2)]
        );
        assert_eq!(
            g.handle_event(Control::K1, true),
            vec![GestureOutput::Press(BindingSlot::K1)]
        );
        assert_eq!(
            g.handle_event(Control::K1, false),
            vec![GestureOutput::Release(BindingSlot::K1)]
        );
    }

    #[test]
    fn knob_tap_without_shift_fires_knob_press_on_release() {
        let mut g = GestureState::new();
        assert!(g.handle_event(Control::KnobPress, true).is_empty());
        assert_eq!(
            g.handle_event(Control::KnobPress, false),
            vec![GestureOutput::Tap(BindingSlot::KnobPress)]
        );
    }

    #[test]
    fn knob_hold_shift_chord_suppresses_knob_tap() {
        let mut g = GestureState::new();
        assert!(g.handle_event(Control::KnobPress, true).is_empty());
        assert_eq!(
            g.handle_event(Control::K2, true),
            vec![GestureOutput::Press(BindingSlot::ShiftK2)]
        );
        // Even if knob is released before K2, K2 release targets ShiftK2 and knob tap is suppressed
        assert!(g.handle_event(Control::KnobPress, false).is_empty());
        assert_eq!(
            g.handle_event(Control::K2, false),
            vec![GestureOutput::Release(BindingSlot::ShiftK2)]
        );
    }

    #[test]
    fn knob_hold_rotate_fires_shift_rotate_and_suppresses_knob_tap() {
        let mut g = GestureState::new();
        assert!(g.handle_event(Control::KnobPress, true).is_empty());
        assert_eq!(
            g.handle_event(Control::KnobCw, true),
            vec![GestureOutput::Press(BindingSlot::ShiftKnobCw)]
        );
        assert_eq!(
            g.handle_event(Control::KnobCcw, true),
            vec![GestureOutput::Press(BindingSlot::ShiftKnobCcw)]
        );
        assert!(g.handle_event(Control::KnobPress, false).is_empty());
    }

    #[test]
    fn reset_clears_state_and_emits_release_all() {
        let mut g = GestureState::new();
        g.handle_event(Control::KnobPress, true);
        g.handle_event(Control::K1, true);
        assert_eq!(g.reset(), vec![GestureOutput::ReleaseAll]);
        assert!(g.handle_event(Control::K1, false).is_empty());
        assert!(g.handle_event(Control::KnobPress, false).is_empty());
    }
}

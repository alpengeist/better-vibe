//! Pure, testable gesture state machine (zero Win32 dependencies).
//!
//! Design goals:
//! - Zero added latency on `K1`/`K2`/`K3` when they have no key+knob chords bound.
//! - Keys with key+knob chords bound (e.g. `k3_knob_cw` / `k3_knob_ccw`) wait for release:
//!   releasing without rotating emits `Tap(base)`, while rotating emits the chord binding
//!   and then `ReleaseClutch(key)` when the key is released.
//! - `KnobPress` doubles as a Shift modifier: holding it and interacting with any other
//!   control fires the Shift-layer binding immediately and suppresses the base `KnobPress`
//!   tap on release (emitting `ReleaseClutch(KnobPress)` instead). Releasing `KnobPress`
//!   without using another control fires the base `KnobPress` tap immediately.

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
    K1KnobCw,
    K1KnobCcw,
    K2KnobCw,
    K2KnobCcw,
    K3KnobCw,
    K3KnobCcw,
}

impl BindingSlot {
    pub const ALL: [BindingSlot; 17] = [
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
        Self::K1KnobCw,
        Self::K1KnobCcw,
        Self::K2KnobCw,
        Self::K2KnobCcw,
        Self::K3KnobCw,
        Self::K3KnobCcw,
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
            Self::K1KnobCw => "k1_knob_cw",
            Self::K1KnobCcw => "k1_knob_ccw",
            Self::K2KnobCw => "k2_knob_cw",
            Self::K2KnobCcw => "k2_knob_ccw",
            Self::K3KnobCw => "k3_knob_cw",
            Self::K3KnobCcw => "k3_knob_ccw",
        }
    }

    pub fn clutch_owner(self) -> Control {
        match self {
            Self::K1 | Self::K1KnobCw | Self::K1KnobCcw => Control::K1,
            Self::K2 | Self::K2KnobCw | Self::K2KnobCcw => Control::K2,
            Self::K3 | Self::K3KnobCw | Self::K3KnobCcw => Control::K3,
            Self::KnobPress
            | Self::ShiftK1
            | Self::ShiftK2
            | Self::ShiftK3
            | Self::ShiftKnobCw
            | Self::ShiftKnobCcw => Control::KnobPress,
            Self::KnobCw => Control::KnobCw,
            Self::KnobCcw => Control::KnobCcw,
        }
    }

    pub fn is_optional_knob_chord(self) -> bool {
        matches!(
            self,
            Self::ShiftKnobCw
                | Self::ShiftKnobCcw
                | Self::K1KnobCw
                | Self::K1KnobCcw
                | Self::K2KnobCw
                | Self::K2KnobCcw
                | Self::K3KnobCw
                | Self::K3KnobCcw
        )
    }
}

/// Indicates which keys in the active profile have knob-chord bindings
/// (`kN_knob_cw` / `kN_knob_ccw`) and therefore tap on release when no turn occurs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ChordFlags {
    pub k1: bool,
    pub k2: bool,
    pub k3: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GestureOutput {
    /// Physical press for a slot (trigger `Tap`/`Text`/`Scroll`/`Clutch`/`Sequence`, or press `Hold`).
    Press(BindingSlot),
    /// Physical release for a slot (release `Hold` if active).
    Release(BindingSlot),
    /// Complete tap (press + release) emitted on release when a dual-role key was not chorded.
    Tap(BindingSlot),
    /// Release any sticky `Clutch` modifiers owned by `Control`.
    ReleaseClutch(Control),
    /// Release all currently held keys and clutches (sent on disconnect / shutdown).
    ReleaseAll,
}

#[derive(Debug, Default)]
pub struct GestureState {
    knob_held: bool,
    knob_used_as_shift: bool,
    k1_active_slot: Option<BindingSlot>,
    k2_active_slot: Option<BindingSlot>,
    k3_active_slot: Option<BindingSlot>,
    k1_clutch_held: bool,
    k1_used_as_chord: bool,
    k2_clutch_held: bool,
    k2_used_as_chord: bool,
    k3_clutch_held: bool,
    k3_used_as_chord: bool,
}

impl GestureState {
    pub fn new() -> Self {
        Self::default()
    }

    #[allow(dead_code)]
    pub fn handle_event(&mut self, control: Control, pressed: bool) -> Vec<GestureOutput> {
        self.handle_event_with_chords(control, pressed, ChordFlags::default())
    }

    pub fn handle_event_with_chords(
        &mut self,
        control: Control,
        pressed: bool,
        chords: ChordFlags,
    ) -> Vec<GestureOutput> {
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
                    if used {
                        out.push(GestureOutput::ReleaseClutch(Control::KnobPress));
                    } else {
                        out.push(GestureOutput::Tap(BindingSlot::KnobPress));
                    }
                }
            }
            Control::KnobCw => {
                if pressed {
                    let slot = self.pick_knob_slot(true);
                    out.push(GestureOutput::Press(slot));
                }
            }
            Control::KnobCcw => {
                if pressed {
                    let slot = self.pick_knob_slot(false);
                    out.push(GestureOutput::Press(slot));
                }
            }
            Control::K1 => self.handle_key(
                control,
                pressed,
                chords.k1,
                BindingSlot::K1,
                BindingSlot::ShiftK1,
                KeySlot::K1,
                &mut out,
            ),
            Control::K2 => self.handle_key(
                control,
                pressed,
                chords.k2,
                BindingSlot::K2,
                BindingSlot::ShiftK2,
                KeySlot::K2,
                &mut out,
            ),
            Control::K3 => self.handle_key(
                control,
                pressed,
                chords.k3,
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

    fn pick_knob_slot(&mut self, cw: bool) -> BindingSlot {
        if self.k3_clutch_held {
            self.k3_used_as_chord = true;
            if cw {
                BindingSlot::K3KnobCw
            } else {
                BindingSlot::K3KnobCcw
            }
        } else if self.k2_clutch_held {
            self.k2_used_as_chord = true;
            if cw {
                BindingSlot::K2KnobCw
            } else {
                BindingSlot::K2KnobCcw
            }
        } else if self.k1_clutch_held {
            self.k1_used_as_chord = true;
            if cw {
                BindingSlot::K1KnobCw
            } else {
                BindingSlot::K1KnobCcw
            }
        } else if self.knob_held {
            self.knob_used_as_shift = true;
            if cw {
                BindingSlot::ShiftKnobCw
            } else {
                BindingSlot::ShiftKnobCcw
            }
        } else if cw {
            BindingSlot::KnobCw
        } else {
            BindingSlot::KnobCcw
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_key(
        &mut self,
        control: Control,
        pressed: bool,
        has_knob_chord: bool,
        base: BindingSlot,
        shifted: BindingSlot,
        which: KeySlot,
        out: &mut Vec<GestureOutput>,
    ) {
        let (active, clutch_held, used_as_chord) = match which {
            KeySlot::K1 => (
                &mut self.k1_active_slot,
                &mut self.k1_clutch_held,
                &mut self.k1_used_as_chord,
            ),
            KeySlot::K2 => (
                &mut self.k2_active_slot,
                &mut self.k2_clutch_held,
                &mut self.k2_used_as_chord,
            ),
            KeySlot::K3 => (
                &mut self.k3_active_slot,
                &mut self.k3_clutch_held,
                &mut self.k3_used_as_chord,
            ),
        };

        if pressed {
            if self.knob_held {
                self.knob_used_as_shift = true;
                *active = Some(shifted);
                out.push(GestureOutput::Press(shifted));
            } else if has_knob_chord {
                *clutch_held = true;
                *used_as_chord = false;
            } else {
                *active = Some(base);
                out.push(GestureOutput::Press(base));
            }
        } else if *clutch_held {
            let used = *used_as_chord;
            *clutch_held = false;
            *used_as_chord = false;
            if used {
                out.push(GestureOutput::ReleaseClutch(control));
            } else {
                out.push(GestureOutput::Tap(base));
            }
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
    fn knob_hold_shift_chord_suppresses_knob_tap_and_releases_clutch() {
        let mut g = GestureState::new();
        assert!(g.handle_event(Control::KnobPress, true).is_empty());
        assert_eq!(
            g.handle_event(Control::K2, true),
            vec![GestureOutput::Press(BindingSlot::ShiftK2)]
        );
        assert_eq!(
            g.handle_event(Control::KnobPress, false),
            vec![GestureOutput::ReleaseClutch(Control::KnobPress)]
        );
        assert_eq!(
            g.handle_event(Control::K2, false),
            vec![GestureOutput::Release(BindingSlot::ShiftK2)]
        );
    }

    #[test]
    fn knob_hold_rotate_fires_shift_rotate_and_releases_clutch() {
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
        assert_eq!(
            g.handle_event(Control::KnobPress, false),
            vec![GestureOutput::ReleaseClutch(Control::KnobPress)]
        );
    }

    #[test]
    fn k3_tap_without_knob_emits_tap_on_release() {
        let mut g = GestureState::new();
        let chords = ChordFlags {
            k3: true,
            ..Default::default()
        };
        assert!(g.handle_event_with_chords(Control::K3, true, chords).is_empty());
        assert_eq!(
            g.handle_event_with_chords(Control::K3, false, chords),
            vec![GestureOutput::Tap(BindingSlot::K3)]
        );
    }

    #[test]
    fn k3_hold_and_knob_rotate_emits_k3_knob_and_release_clutch_without_k3_tap() {
        let mut g = GestureState::new();
        let chords = ChordFlags {
            k3: true,
            ..Default::default()
        };
        assert!(g.handle_event_with_chords(Control::K3, true, chords).is_empty());
        assert_eq!(
            g.handle_event_with_chords(Control::KnobCw, true, chords),
            vec![GestureOutput::Press(BindingSlot::K3KnobCw)]
        );
        assert_eq!(
            g.handle_event_with_chords(Control::KnobCcw, true, chords),
            vec![GestureOutput::Press(BindingSlot::K3KnobCcw)]
        );
        assert_eq!(
            g.handle_event_with_chords(Control::K3, false, chords),
            vec![GestureOutput::ReleaseClutch(Control::K3)]
        );
    }

    #[test]
    fn knob_hold_plus_k3_still_fires_shift_k3_even_when_k3_chord_enabled() {
        let mut g = GestureState::new();
        let chords = ChordFlags {
            k3: true,
            ..Default::default()
        };
        assert!(g
            .handle_event_with_chords(Control::KnobPress, true, chords)
            .is_empty());
        assert_eq!(
            g.handle_event_with_chords(Control::K3, true, chords),
            vec![GestureOutput::Press(BindingSlot::ShiftK3)]
        );
        assert_eq!(
            g.handle_event_with_chords(Control::K3, false, chords),
            vec![GestureOutput::Release(BindingSlot::ShiftK3)]
        );
        assert_eq!(
            g.handle_event_with_chords(Control::KnobPress, false, chords),
            vec![GestureOutput::ReleaseClutch(Control::KnobPress)]
        );
    }

    #[test]
    fn k3_clutch_releases_cleanly_even_if_chord_flag_changes_mid_hold() {
        let mut g = GestureState::new();
        let on = ChordFlags {
            k3: true,
            ..Default::default()
        };
        let off = ChordFlags::default();
        assert!(g.handle_event_with_chords(Control::K3, true, on).is_empty());
        assert_eq!(
            g.handle_event_with_chords(Control::KnobCw, true, off),
            vec![GestureOutput::Press(BindingSlot::K3KnobCw)]
        );
        assert_eq!(
            g.handle_event_with_chords(Control::K3, false, off),
            vec![GestureOutput::ReleaseClutch(Control::K3)]
        );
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

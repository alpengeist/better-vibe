//! Wire protocol builders and parsers for the Ulanzi AU05 Vibe Key
//! over Bluetooth Classic SPP (64-byte TEA-encrypted RFCOMM frames).

use crate::tea::FRAME_LEN;

/// Lookup table extracted from `Ulanzi_Studio.dll` at `0x1800a88c0`.
pub const AUTH_TABLE: [u32; 16] = [
    0x2014_1107,
    0xC138_BF6D,
    0xA8AB_23C7,
    0x7316_5329,
    0x3062_9139,
    0xD9F4_E04C,
    0xEC8C_35BF,
    0x6410_1856,
    0x4720_1988,
    0x9821_1053,
    0xF0D4_ECA9,
    0x8299_1136,
    0x0915_3583,
    0x1614_1925,
    0xBF8A_7CED,
    0x5455_7049,
];

/// Logical controls on the AU05 Vibe Key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Control {
    K1,
    K2,
    K3,
    KnobPress,
    KnobCw,
    KnobCcw,
}

impl Control {
    pub fn from_index(idx: u8) -> Option<Self> {
        match idx {
            0 => Some(Self::K1),
            1 => Some(Self::K2),
            2 => Some(Self::K3),
            3 => Some(Self::KnobPress),
            4 => Some(Self::KnobCw),
            5 => Some(Self::KnobCcw),
            _ => None,
        }
    }

    #[allow(dead_code)]
    pub fn index(self) -> u8 {
        match self {
            Self::K1 => 0,
            Self::K2 => 1,
            Self::K3 => 2,
            Self::KnobPress => 3,
            Self::KnobCw => 4,
            Self::KnobCcw => 5,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::K1 => "K1",
            Self::K2 => "K2",
            Self::K3 => "K3",
            Self::KnobPress => "KnobPress",
            Self::KnobCw => "KnobCW",
            Self::KnobCcw => "KnobCCW",
        }
    }
}

/// Decoded incoming RFCOMM frame (plaintext, 64 bytes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IncomingEvent {
    AuthResponse {
        index: u8,
        code: u32,
    },
    KeyEvent {
        control: Control,
        pressed: bool,
        raw_index: u8,
        raw_status: u8,
        raw_keycode: u8,
    },
    HeartbeatAck,
    Battery {
        percent: u8,
        raw_flags: u8,
    },
    Version {
        major: u8,
        minor: u8,
        patch: u8,
        custom_code: [u8; 3],
        raw: [u8; 16],
    },
    StandbyTime {
        secs: u32,
    },
    SleepTime {
        secs: u32,
    },
    Ack {
        header: [u8; 4],
        payload: [u8; 16],
    },
    Raw([u8; FRAME_LEN]),
}

/// Builds the wake prefix frame sent before configuration writes by the SDK.
pub fn build_wake() -> [u8; FRAME_LEN] {
    let mut pkt = [0u8; FRAME_LEN];
    pkt[0] = 0x01;
    pkt[1] = 0x01;
    pkt[2] = 0x0D;
    pkt[3] = 0x00;
    pkt
}

/// Builds the 1000 ms host online heartbeat frame: `[0x06, 0x01, 0x23, 0x00, 0x01]`.
pub fn build_heartbeat() -> [u8; FRAME_LEN] {
    let mut pkt = [0u8; FRAME_LEN];
    pkt[0..5].copy_from_slice(&[0x06, 0x01, 0x23, 0x00, 0x01]);
    pkt
}

/// Builds the authentication challenge frame.
/// `challenge` should be in `1..=0x7FFF_FFFF` so signed/unsigned `% 200` agree.
pub fn build_auth_request(challenge: u32) -> [u8; FRAME_LEN] {
    let c = challenge & 0x7FFF_FFFF;
    let mut pkt = [0u8; FRAME_LEN];
    pkt[0] = 0x06;
    pkt[1] = 0x02;
    pkt[2] = 0x05;
    pkt[3] = 0x01;
    pkt[4] = (c % 200) as u8;
    pkt[5..9].copy_from_slice(&c.to_le_bytes());
    pkt
}

/// Verifies an authentication response against the original challenge.
pub fn verify_auth_response(challenge: u32, index: u8, code: u32) -> Result<(), String> {
    let idx = index as usize;
    if idx >= AUTH_TABLE.len() {
        return Err(format!("auth index out of range: {idx} (expected 0..15)"));
    }
    let expected = AUTH_TABLE[idx] ^ challenge;
    if code != expected {
        return Err(format!(
            "auth code mismatch for index {idx}: got 0x{code:08x}, expected 0x{expected:08x}"
        ));
    }
    Ok(())
}

/// Get firmware version: `[0x01, 0x04, 0x04, 0x01]`.
pub fn build_get_version() -> [u8; FRAME_LEN] {
    let mut pkt = [0u8; FRAME_LEN];
    pkt[0..4].copy_from_slice(&[0x01, 0x04, 0x04, 0x01]);
    pkt
}

/// Set hooks mode: `[0x01, 0x0b, 0x89, 0x04, mode]`.
#[allow(dead_code)]
pub fn build_set_hooks_mode(mode: u8) -> [u8; FRAME_LEN] {
    let mut pkt = [0u8; FRAME_LEN];
    pkt[0..5].copy_from_slice(&[0x01, 0x0B, 0x89, 0x04, mode]);
    pkt
}

/// Set LED current mode: `[0x01, 0x0b, 0x88, 0x04, 0x01, 0x00, mode]`.
pub fn build_set_led_mode(mode: u8) -> [u8; FRAME_LEN] {
    let mut pkt = [0u8; FRAME_LEN];
    pkt[0..7].copy_from_slice(&[0x01, 0x0B, 0x88, 0x04, 0x01, 0x00, mode]);
    pkt
}

/// Set LED all-on brightness level (0..=7): `[0x01, 0x0b, 0x88, 0x04, 0x02, 0x00, 0x00, level]`.
pub fn build_set_led_brightness(level: u8) -> [u8; FRAME_LEN] {
    let mut pkt = [0u8; FRAME_LEN];
    pkt[0..8].copy_from_slice(&[0x01, 0x0B, 0x88, 0x04, 0x02, 0x00, 0x00, level]);
    pkt
}

/// Set LED work-mode type for a slot (0..=3):
/// `[0x01, 0x0b, 0x88, 0x04, 0x04, slot, ...]` with `pkt[8 + slot * 5] = work_type`.
pub fn build_set_led_work_type(slot: u8, work_type: u8) -> [u8; FRAME_LEN] {
    assert!(slot < 4, "LED slot must be 0..=3");
    let mut pkt = [0u8; FRAME_LEN];
    pkt[0..6].copy_from_slice(&[0x01, 0x0B, 0x88, 0x04, 0x04, slot]);
    pkt[8 + (slot as usize) * 5] = work_type;
    pkt
}

/// Get button shortcut: `[0x01, 0x06, 0x50, 0x01, idx, 0..]` with `pkt[15] = event_type`.
#[allow(dead_code)]
pub fn build_get_button_shortcut(idx: u8, event_type: u8) -> [u8; FRAME_LEN] {
    let mut pkt = [0u8; FRAME_LEN];
    pkt[0..5].copy_from_slice(&[0x01, 0x06, 0x50, 0x01, idx]);
    pkt[15] = event_type;
    pkt
}

/// Set button shortcut:
/// `[0x01, 0x06, 0x50, 0x04, idx, 0x01, n, <page, val>*n, ...]` with `pkt[15] = event_type`.
/// Pages:
/// - `0x02`: HID keyboard usage
/// - `0x03`: modifier bitmask (`E0..E7 -> 1<<n`, e.g. `0x02` = Left Shift)
/// - `0x07`: mouse
pub fn build_set_button_shortcut(idx: u8, event_type: u8, entries: &[(u8, u8)]) -> [u8; FRAME_LEN] {
    assert!(entries.len() <= 4, "at most 4 shortcut entries fit before byte 15");
    let mut pkt = [0u8; FRAME_LEN];
    pkt[0..7].copy_from_slice(&[0x01, 0x06, 0x50, 0x04, idx, 0x01, entries.len() as u8]);
    for (i, &(page, val)) in entries.iter().enumerate() {
        pkt[7 + i * 2] = page;
        pkt[8 + i * 2] = val;
    }
    pkt[15] = event_type;
    pkt
}

/// Get standby time in seconds: `[0x01, 0x01, 0x2c, 0x01]`.
pub fn build_get_standby_time() -> [u8; FRAME_LEN] {
    let mut pkt = [0u8; FRAME_LEN];
    pkt[0..4].copy_from_slice(&[0x01, 0x01, 0x2C, 0x01]);
    pkt
}

/// Set standby time in seconds (`0` = off): `[0x01, 0x01, 0x2c, 0x02, <u32le>]`.
pub fn build_set_standby_time(secs: u32) -> [u8; FRAME_LEN] {
    let mut pkt = [0u8; FRAME_LEN];
    pkt[0..4].copy_from_slice(&[0x01, 0x01, 0x2C, 0x02]);
    pkt[4..8].copy_from_slice(&secs.to_le_bytes());
    pkt
}

/// Get sleep time in seconds: `[0x01, 0x01, 0x42, 0x01]`.
pub fn build_get_sleep_time() -> [u8; FRAME_LEN] {
    let mut pkt = [0u8; FRAME_LEN];
    pkt[0..4].copy_from_slice(&[0x01, 0x01, 0x42, 0x01]);
    pkt
}

/// Set sleep time in seconds (`0` = off): `[0x01, 0x01, 0x42, 0x02, <u32le>]`.
pub fn build_set_sleep_time(secs: u32) -> [u8; FRAME_LEN] {
    let mut pkt = [0u8; FRAME_LEN];
    pkt[0..4].copy_from_slice(&[0x01, 0x01, 0x42, 0x02]);
    pkt[4..8].copy_from_slice(&secs.to_le_bytes());
    pkt
}

/// Harmless no-op onboard mappings (`F19`..=`F24`, HID usages `0x6E`..=`0x73`)
/// for shortcut slots `0..=5` so BT HID does not leak keys/scroll while the SPP daemon runs.
/// Verified AU05 slot order from live `8b 10 <hid> <pressed> <control_index>` capture:
/// slot `0` = KnobPress (`idx=3`), `1` = K1 (`idx=0`), `2` = K2 (`idx=1`), `3` = K3 (`idx=2`),
/// `4` = KnobCW (`idx=4`), `5` = KnobCCW (`idx=5`).
pub fn noop_shortcuts() -> [(u8, Vec<(u8, u8)>); 6] {
    [
        (0, vec![(0x02, 0x71)]), // KnobPress -> F22
        (1, vec![(0x02, 0x6E)]), // K1 -> F19
        (2, vec![(0x02, 0x6F)]), // K2 -> F20
        (3, vec![(0x02, 0x70)]), // K3 -> F21
        (4, vec![(0x02, 0x72)]), // KnobCW -> F23 (overrides default wheel)
        (5, vec![(0x02, 0x73)]), // KnobCCW -> F24 (overrides default wheel)
    ]
}

/// Sane offline fallback onboard mappings when the daemon exits cleanly:
/// - slot 0 (KnobPress): Shift+Tab (`(0x03, 0x02), (0x02, 0x2B)`)
/// - slot 1 (K1): F13 (`0x68`)
/// - slot 2 (K2): Enter (`0x28`)
/// - slot 3 (K3): Esc (`0x29`)
/// - slot 4 / 5 (KnobCW / KnobCCW): empty (device falls back to mouse wheel `+1` / `-1`)
pub fn fallback_shortcuts() -> [(u8, Vec<(u8, u8)>); 6] {
    [
        (0, vec![(0x03, 0x02), (0x02, 0x2B)]), // KnobPress -> Shift+Tab
        (1, vec![(0x02, 0x68)]),               // K1 -> F13
        (2, vec![(0x02, 0x28)]),               // K2 -> Enter
        (3, vec![(0x02, 0x29)]),               // K3 -> Esc
        (4, vec![]),                           // KnobCW -> wheel
        (5, vec![]),                           // KnobCCW -> wheel
    ]
}

/// Parses a decrypted 64-byte frame into a typed `IncomingEvent`.
pub fn parse_frame(pkt: &[u8; FRAME_LEN]) -> IncomingEvent {
    let family = pkt[0] & 0x1F;

    // Auth response: (pkt[0] & 0x1f) == 0x06, (pkt[1] & 0x0f) == 0x02, pkt[2] == 0x05, (pkt[3] & 0x10) != 0
    if family == 0x06 && (pkt[1] & 0x0F) == 0x02 && pkt[2] == 0x05 && (pkt[3] & 0x10) != 0 {
        let index = pkt[4];
        let code = u32::from_le_bytes([pkt[5], pkt[6], pkt[7], pkt[8]]);
        return IncomingEvent::AuthResponse { index, code };
    }

    // Battery report/response: (pkt[0] & 0x1f) == 0x06, (pkt[1] & 0x0f) == 0x08, pkt[2] == 0x02, (pkt[3] & 0x10) != 0
    if family == 0x06 && (pkt[1] & 0x0F) == 0x08 && pkt[2] == 0x02 && (pkt[3] & 0x10) != 0 {
        return IncomingEvent::Battery {
            raw_flags: pkt[3],
            percent: pkt[4],
        };
    }

    // Heartbeat echo: [0x06, 0x01, 0x23, 0x00, 0x01, ...]
    if family == 0x06 && pkt[1] == 0x01 && pkt[2] == 0x23 {
        return IncomingEvent::HeartbeatAck;
    }

    // deviceKeyEvent: (pkt[0] & 0x1f) == 0x0b && pkt[1] == 0x10
    // Live AU05 frame layout: [0x8b, 0x10, <hid_usage>, <pressed>, <control_index>, ...]
    if family == 0x0B && pkt[1] == 0x10 {
        let raw_keycode = pkt[2];
        let raw_status = pkt[3];
        let raw_index = pkt[4];
        if let Some(control) = Control::from_index(raw_index) {
            return IncomingEvent::KeyEvent {
                control,
                pressed: raw_status != 0,
                raw_index,
                raw_status,
                raw_keycode,
            };
        }
    }

    // Version reply: (pkt[0] & 0x1f) == 0x01, pkt[1] == 0x04, pkt[2] == 0x04, (pkt[3] & 0x10) != 0
    if family == 0x01 && pkt[1] == 0x04 && pkt[2] == 0x04 && (pkt[3] & 0x10) != 0 {
        let mut raw = [0u8; 16];
        raw.copy_from_slice(&pkt[4..20]);
        return IncomingEvent::Version {
            custom_code: [pkt[4], pkt[5], pkt[6]],
            major: pkt[10],
            minor: pkt[11],
            patch: pkt[12],
            raw,
        };
    }

    // Standby time reply: (pkt[0] & 0x1f) == 0x01, pkt[1] == 0x01, pkt[2] == 0x2c, (pkt[3] & 0x10) != 0
    if family == 0x01 && pkt[1] == 0x01 && pkt[2] == 0x2C && (pkt[3] & 0x10) != 0 {
        let secs = u32::from_le_bytes([pkt[4], pkt[5], pkt[6], pkt[7]]);
        return IncomingEvent::StandbyTime { secs };
    }

    // Sleep time reply: (pkt[0] & 0x1f) == 0x01, pkt[1] == 0x01, pkt[2] == 0x42, (pkt[3] & 0x10) != 0
    if family == 0x01 && pkt[1] == 0x01 && pkt[2] == 0x42 && (pkt[3] & 0x10) != 0 {
        let secs = u32::from_le_bytes([pkt[4], pkt[5], pkt[6], pkt[7]]);
        return IncomingEvent::SleepTime { secs };
    }

    // Generic command ack (high bit set on byte 0 or family 0x01, with 0x10 bit set on byte 3)
    if ((pkt[0] & 0x80) != 0 || family == 0x01) && (pkt[3] & 0x10) != 0 {
        let mut header = [0u8; 4];
        header.copy_from_slice(&pkt[0..4]);
        let mut payload = [0u8; 16];
        payload.copy_from_slice(&pkt[4..20]);
        return IncomingEvent::Ack { header, payload };
    }

    IncomingEvent::Raw(*pkt)
}

pub fn format_hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_request_and_verify() {
        let challenge = 0x1234_5678u32;
        let req = build_auth_request(challenge);
        assert_eq!(&req[0..5], &[0x06, 0x02, 0x05, 0x01, (challenge % 200) as u8]);
        assert_eq!(u32::from_le_bytes(req[5..9].try_into().unwrap()), challenge);

        let idx = 7u8;
        let code = AUTH_TABLE[idx as usize] ^ challenge;
        let mut resp = [0u8; FRAME_LEN];
        resp[0..4].copy_from_slice(&[0x86, 0x02, 0x05, 0x11]);
        resp[4] = idx;
        resp[5..9].copy_from_slice(&code.to_le_bytes());

        match parse_frame(&resp) {
            IncomingEvent::AuthResponse { index, code: c } => {
                assert_eq!(index, idx);
                assert!(verify_auth_response(challenge, index, c).is_ok());
            }
            other => panic!("expected AuthResponse, got {other:?}"),
        }

        assert!(verify_auth_response(challenge, idx, code ^ 1).is_err());
        assert!(verify_auth_response(challenge, 16, code).is_err());
    }

    #[test]
    fn parse_key_event() {
        let cases = [
            ([0x8B, 0x10, 0x6E, 0x01, 0x03], Control::KnobPress, true, 3, 1, 0x6E),
            ([0x8B, 0x10, 0x6E, 0x00, 0x03], Control::KnobPress, false, 3, 0, 0x6E),
            ([0x8B, 0x10, 0x6F, 0x01, 0x00], Control::K1, true, 0, 1, 0x6F),
            ([0x8B, 0x10, 0x70, 0x01, 0x01], Control::K2, true, 1, 1, 0x70),
            ([0x8B, 0x10, 0x71, 0x01, 0x02], Control::K3, true, 2, 1, 0x71),
            ([0x8B, 0x10, 0x72, 0x01, 0x04], Control::KnobCw, true, 4, 1, 0x72),
            ([0x8B, 0x10, 0x73, 0x01, 0x05], Control::KnobCcw, true, 5, 1, 0x73),
        ];

        for (hdr, control, pressed, raw_index, raw_status, raw_keycode) in cases {
            let mut pkt = [0u8; FRAME_LEN];
            pkt[0..5].copy_from_slice(&hdr);
            assert_eq!(
                parse_frame(&pkt),
                IncomingEvent::KeyEvent {
                    control,
                    pressed,
                    raw_index,
                    raw_status,
                    raw_keycode,
                }
            );
        }
    }

    #[test]
    fn parse_heartbeat_ack() {
        let mut pkt = [0u8; FRAME_LEN];
        pkt[0..5].copy_from_slice(&[0x06, 0x01, 0x23, 0x00, 0x01]);
        assert_eq!(parse_frame(&pkt), IncomingEvent::HeartbeatAck);
    }

    #[test]
    fn parse_battery_event() {
        let mut pkt = [0u8; FRAME_LEN];
        pkt[0..5].copy_from_slice(&[0x86, 0x08, 0x02, 0x11, 87]);
        assert_eq!(
            parse_frame(&pkt),
            IncomingEvent::Battery {
                raw_flags: 0x11,
                percent: 87
            }
        );
    }

    #[test]
    fn shortcut_encoding() {
        let pkt = build_set_button_shortcut(3, 0, &[(0x03, 0x02), (0x02, 0x2B)]);
        assert_eq!(
            &pkt[0..16],
            &[
                0x01, 0x06, 0x50, 0x04, 0x03, 0x01, 0x02, 0x03, 0x02, 0x02, 0x2B, 0x00, 0x00, 0x00,
                0x00, 0x00
            ]
        );
        assert_eq!(noop_shortcuts().len(), 6);
        assert_eq!(fallback_shortcuts().len(), 6);
    }

    #[test]
    fn led_command_encoding() {
        let m = build_set_led_mode(2);
        assert_eq!(&m[0..7], &[0x01, 0x0B, 0x88, 0x04, 0x01, 0x00, 0x02]);

        let b = build_set_led_brightness(5);
        assert_eq!(&b[0..8], &[0x01, 0x0B, 0x88, 0x04, 0x02, 0x00, 0x00, 0x05]);

        let w = build_set_led_work_type(2, 1);
        assert_eq!(&w[0..6], &[0x01, 0x0B, 0x88, 0x04, 0x04, 0x02]);
        assert_eq!(w[8 + 2 * 5], 1);
    }

    #[test]
    fn heartbeat_encoding() {
        let hb = build_heartbeat();
        assert_eq!(&hb[0..6], &[0x06, 0x01, 0x23, 0x00, 0x01, 0x00]);
    }

    #[test]
    fn parse_live_captured_frames() {
        let mut ver = [0u8; FRAME_LEN];
        ver[0..18].copy_from_slice(&[
            0x01, 0x04, 0x04, 0x11, 0x41, 0x00, 0x00, 0x28, 0x28, 0x01, 0x04, 0x06, 0x08, 0x26,
            0x09, 0x29, 0x11, 0x30,
        ]);
        match parse_frame(&ver) {
            IncomingEvent::Version {
                major,
                minor,
                patch,
                custom_code,
                ..
            } => {
                assert_eq!((major, minor, patch), (4, 6, 8));
                assert_eq!(custom_code, [0x41, 0x00, 0x00]);
            }
            other => panic!("expected Version, got {other:?}"),
        }

        let mut standby = [0u8; FRAME_LEN];
        standby[0..8].copy_from_slice(&[0x01, 0x01, 0x2C, 0x11, 0x2C, 0x01, 0x00, 0x00]);
        assert_eq!(parse_frame(&standby), IncomingEvent::StandbyTime { secs: 300 });

        let mut sleep = [0u8; FRAME_LEN];
        sleep[0..8].copy_from_slice(&[0x01, 0x01, 0x42, 0x11, 0x10, 0x0E, 0x00, 0x00]);
        assert_eq!(parse_frame(&sleep), IncomingEvent::SleepTime { secs: 3600 });
    }
}

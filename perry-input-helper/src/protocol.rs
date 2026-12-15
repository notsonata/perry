//! The fixed-size frames between the daemon and the agent.
//!
//! A frame carries one `SendInput` event. [`InputEvent::decode`] is the trust boundary of the
//! SYSTEM process: only the events the daemon itself produces are accepted.

pub const FRAME_LEN: usize = 17;

const TAG_MOUSE: u8 = 1;
const TAG_KEY: u8 = 2;

/// Reply: the event was accepted by the OS.
pub const REPLY_SENT: u8 = 1;
/// Reply: the event was not injected.
pub const REPLY_REFUSED: u8 = 2;

// MOUSEEVENTF_* and KEYEVENTF_* values
pub const MOVE: u32 = 0x0001;
pub const LEFTDOWN: u32 = 0x0002;
pub const LEFTUP: u32 = 0x0004;
pub const RIGHTDOWN: u32 = 0x0008;
pub const RIGHTUP: u32 = 0x0010;
pub const MIDDLEDOWN: u32 = 0x0020;
pub const MIDDLEUP: u32 = 0x0040;
pub const XDOWN: u32 = 0x0080;
pub const XUP: u32 = 0x0100;
pub const WHEEL: u32 = 0x0800;
pub const HWHEEL: u32 = 0x1000;
pub const EXTENDEDKEY: u32 = 0x0001;
pub const KEYUP: u32 = 0x0002;
pub const SCANCODE: u32 = 0x0008;

/// One event, with the meaning of the `MOUSEINPUT` / `KEYBDINPUT` fields of the same name.
// no `Debug`: key and button values must not end up in a log by accident
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum InputEvent {
    Mouse {
        dx: i32,
        dy: i32,
        data: u32,
        flags: u32,
    },
    Key {
        scan: u16,
        flags: u32,
    },
}

impl InputEvent {
    pub fn encode(&self) -> [u8; FRAME_LEN] {
        let mut frame = [0; FRAME_LEN];
        match *self {
            InputEvent::Mouse {
                dx,
                dy,
                data,
                flags,
            } => {
                frame[0] = TAG_MOUSE;
                frame[1..5].copy_from_slice(&dx.to_le_bytes());
                frame[5..9].copy_from_slice(&dy.to_le_bytes());
                frame[9..13].copy_from_slice(&data.to_le_bytes());
                frame[13..17].copy_from_slice(&flags.to_le_bytes());
            }
            InputEvent::Key { scan, flags } => {
                frame[0] = TAG_KEY;
                frame[1..3].copy_from_slice(&scan.to_le_bytes());
                frame[3..7].copy_from_slice(&flags.to_le_bytes());
            }
        }
        frame
    }

    /// Strict: `None` for a wrong length, an unknown tag, anything outside the whitelist and
    /// non-zero unused fields.
    pub fn decode(frame: &[u8]) -> Option<Self> {
        let frame: &[u8; FRAME_LEN] = frame.try_into().ok()?;
        let word = |at: usize| [frame[at], frame[at + 1], frame[at + 2], frame[at + 3]];
        let event = match frame[0] {
            TAG_MOUSE => InputEvent::Mouse {
                dx: i32::from_le_bytes(word(1)),
                dy: i32::from_le_bytes(word(5)),
                data: u32::from_le_bytes(word(9)),
                flags: u32::from_le_bytes(word(13)),
            },
            TAG_KEY if frame[7..].iter().all(|b| *b == 0) => InputEvent::Key {
                scan: u16::from_le_bytes([frame[1], frame[2]]),
                flags: u32::from_le_bytes(word(3)),
            },
            _ => return None,
        };
        event.is_allowed().then_some(event)
    }

    fn is_allowed(&self) -> bool {
        match *self {
            // exactly one action per event, like the daemon sends them
            InputEvent::Mouse {
                dx,
                dy,
                data,
                flags,
            } => match flags {
                MOVE => data == 0,
                LEFTDOWN | LEFTUP | RIGHTDOWN | RIGHTUP | MIDDLEDOWN | MIDDLEUP => {
                    (dx, dy, data) == (0, 0, 0)
                }
                XDOWN | XUP => (dx, dy) == (0, 0) && matches!(data, 1 | 2),
                WHEEL | HWHEEL => (dx, dy) == (0, 0),
                _ => false,
            },
            InputEvent::Key { scan, flags } => {
                scan <= 0xff
                    && flags & SCANCODE != 0
                    && flags & !(SCANCODE | EXTENDEDKEY | KEYUP) == 0
            }
        }
    }

    pub fn is_release(&self) -> bool {
        match *self {
            InputEvent::Mouse { flags, .. } => {
                matches!(flags, LEFTUP | RIGHTUP | MIDDLEUP | XUP)
            }
            InputEvent::Key { flags, .. } => flags & KEYUP != 0,
        }
    }

    pub fn is_motion(&self) -> bool {
        matches!(self, InputEvent::Mouse { flags: MOVE, .. })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mouse(dx: i32, dy: i32, data: u32, flags: u32) -> InputEvent {
        InputEvent::Mouse {
            dx,
            dy,
            data,
            flags,
        }
    }

    fn key(scan: u16, flags: u32) -> InputEvent {
        InputEvent::Key { scan, flags }
    }

    fn accepted(event: InputEvent) -> bool {
        match InputEvent::decode(&event.encode()) {
            Some(decoded) => {
                assert!(decoded == event, "round trip must not change the event");
                true
            }
            None => false,
        }
    }

    #[test]
    fn layout_is_little_endian_and_fixed() {
        assert_eq!(
            mouse(1, -2, 0, MOVE).encode(),
            [
                1, 1, 0, 0, 0, 0xfe, 0xff, 0xff, 0xff, 0, 0, 0, 0, 1, 0, 0, 0
            ]
        );
        assert_eq!(
            key(0x1d, SCANCODE | KEYUP).encode(),
            [2, 0x1d, 0, 0x0a, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
        );
    }

    #[test]
    fn everything_the_daemon_sends_is_accepted() {
        assert!(accepted(mouse(i32::MIN, i32::MAX, 0, MOVE)));
        for flags in [LEFTDOWN, LEFTUP, RIGHTDOWN, RIGHTUP, MIDDLEDOWN, MIDDLEUP] {
            assert!(accepted(mouse(0, 0, 0, flags)));
        }
        for flags in [XDOWN, XUP] {
            assert!(accepted(mouse(0, 0, 1, flags)));
            assert!(accepted(mouse(0, 0, 2, flags)));
        }
        for flags in [WHEEL, HWHEEL] {
            assert!(accepted(mouse(0, 0, (-120i32) as u32, flags)));
        }
        for extra in [0, EXTENDEDKEY, KEYUP, EXTENDEDKEY | KEYUP] {
            assert!(accepted(key(0x5b, SCANCODE | extra)));
        }
    }

    #[test]
    fn flags_outside_the_whitelist_are_rejected() {
        const ABSOLUTE: u32 = 0x8000;
        const VIRTUALDESK: u32 = 0x4000;
        const MOVE_NOCOALESCE: u32 = 0x2000;
        const UNICODE: u32 = 0x0004;
        for flags in [
            0,
            ABSOLUTE,
            MOVE | ABSOLUTE,
            MOVE | VIRTUALDESK,
            MOVE | MOVE_NOCOALESCE,
            LEFTDOWN | LEFTUP,
            MOVE | LEFTDOWN,
            0x0200,
            u32::MAX,
        ] {
            assert!(!accepted(mouse(0, 0, 0, flags)), "{flags:#x}");
        }
        for flags in [0, KEYUP, UNICODE, SCANCODE | UNICODE, SCANCODE | 0x10] {
            assert!(!accepted(key(0x1e, flags)), "{flags:#x}");
        }
    }

    #[test]
    fn unused_fields_must_be_zero() {
        assert!(!accepted(mouse(1, 1, 1, MOVE)));
        assert!(!accepted(mouse(1, 0, 0, LEFTDOWN)));
        assert!(!accepted(mouse(0, 0, 1, LEFTDOWN)));
        assert!(!accepted(mouse(0, 1, 120, WHEEL)));
        assert!(!accepted(mouse(0, 0, 0, XDOWN)));
        assert!(!accepted(mouse(0, 0, 3, XDOWN)));
        assert!(!accepted(key(0x100, SCANCODE)));
        for at in 7..FRAME_LEN {
            let mut frame = key(0x1e, SCANCODE).encode();
            frame[at] = 1;
            assert!(InputEvent::decode(&frame).is_none());
        }
    }

    #[test]
    fn wrong_length_and_tag_are_rejected() {
        let frame = mouse(1, 1, 0, MOVE).encode();
        assert!(InputEvent::decode(&[]).is_none());
        assert!(InputEvent::decode(&frame[..FRAME_LEN - 1]).is_none());
        assert!(InputEvent::decode(&[&frame[..], &[0]].concat()).is_none());
        for tag in [0, 3, 0xff] {
            let mut frame = frame;
            frame[0] = tag;
            assert!(InputEvent::decode(&frame).is_none());
        }
    }

    #[test]
    fn releases_are_recognized() {
        for (down, up) in [
            (LEFTDOWN, LEFTUP),
            (RIGHTDOWN, RIGHTUP),
            (MIDDLEDOWN, MIDDLEUP),
            (XDOWN, XUP),
        ] {
            assert!(mouse(0, 0, 0, up).is_release());
            assert!(!mouse(0, 0, 0, down).is_release());
        }
        assert!(key(0x1d, SCANCODE | EXTENDEDKEY | KEYUP).is_release());
        assert!(!key(0x1d, SCANCODE | EXTENDEDKEY).is_release());
        assert!(!mouse(1, 0, 0, MOVE).is_release());
        assert!(!mouse(0, 0, 120, WHEEL).is_release());
    }
}

//! The keys for media and volume (Perry). Their evdev codes are like those of other keys, but
//! the systems report them in ways of their own: macOS as events with data (F7 to F12 of a Mac's
//! keyboard), Windows sometimes without a scan code.

use crate::scancode::Linux;

/// `NSEventTypeSystemDefined`
pub const SYSTEM_DEFINED: u32 = 14;
/// its subtype for such keys (`NX_SUBTYPE_AUX_CONTROL_BUTTONS`)
pub const AUX_BUTTONS: i64 = 8;
/// The fields of a `CGEvent` with the subtype and the data of an `NSEvent`. They are not
/// documented: a test compares them with what AppKit makes of them.
pub const SUBTYPE_FIELD: u32 = 99;
pub const DATA1_FIELD: u32 = 149;
pub const DATA2_FIELD: u32 = 150;

const DOWN: i64 = 0xA;
const UP: i64 = 0xB;

/// a key as macOS reports it
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Press {
    pub key: Linux,
    pub down: bool,
    pub repeated: bool,
}

/// What the data of an event of macOS says. The other keys of that kind, for example for the
/// brightness, belong to the Mac.
pub fn from_mac(data1: i64) -> Option<Press> {
    let key = match (data1 >> 16) & 0xffff {
        0 => Linux::KeyVolumeUp,
        1 => Linux::KeyVolumeDown,
        7 => Linux::KeyMute,
        16 => Linux::KeyPlayPause,
        // "next" and "previous", or as they are on Apple's keyboards: "fast" and "rewind"
        17 | 19 => Linux::KeyNextSong,
        18 | 20 => Linux::KeyPreviousSong,
        _ => return None,
    };
    let down = match (data1 >> 8) & 0xff {
        DOWN => true,
        UP => false,
        _ => return None,
    };
    let repeated = data1 & 1 != 0;
    Some(Press {
        key,
        down,
        repeated,
    })
}

/// The data of the event for this key, if it is one of them, and its flags.
pub fn to_mac(key: Linux, down: bool, repeated: bool) -> Option<(i64, u64)> {
    let code = match key {
        Linux::KeyVolumeUp => 0,
        Linux::KeyVolumeDown => 1,
        Linux::KeyMute => 7,
        Linux::KeyPlayPause => 16,
        Linux::KeyNextSong => 17,
        Linux::KeyPreviousSong => 18,
        _ => return None,
    };
    let state = if down { DOWN } else { UP };
    let data1 = (code << 16) | (state << 8) | i64::from(repeated);
    Some((data1, (state as u64) << 8))
}

/// the same for a virtual key of Windows
pub fn from_virtual_key(vk: u32) -> Option<Linux> {
    match vk {
        0xAD => Some(Linux::KeyMute),
        0xAE => Some(Linux::KeyVolumeDown),
        0xAF => Some(Linux::KeyVolumeUp),
        0xB0 => Some(Linux::KeyNextSong),
        0xB1 => Some(Linux::KeyPreviousSong),
        0xB3 => Some(Linux::KeyPlayPause),
        _ => None,
    }
}

/// Whether a key does something again while it is held. These switch: held a little too long,
/// music would pause and play many times in a second.
pub fn acts_once(key: u32) -> bool {
    let once = [
        Linux::KeyMute,
        Linux::KeyPlayPause,
        Linux::KeyNextSong,
        Linux::KeyPreviousSong,
    ];
    once.iter().any(|once| *once as u32 == key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scancode::Windows;

    const KEYS: [Linux; 6] = [
        Linux::KeyVolumeUp,
        Linux::KeyVolumeDown,
        Linux::KeyMute,
        Linux::KeyPlayPause,
        Linux::KeyNextSong,
        Linux::KeyPreviousSong,
    ];

    #[test]
    fn each_key_comes_back_as_itself() {
        for key in KEYS {
            for (down, repeated) in [(true, false), (true, true), (false, false)] {
                let (data1, _) = to_mac(key, down, repeated).unwrap();
                let press = Press {
                    key,
                    down,
                    repeated,
                };
                assert_eq!(from_mac(data1), Some(press));
            }
        }
        assert_eq!(to_mac(Linux::KeyA, true, false), None);
    }

    #[test]
    fn what_a_mac_sends() {
        // F8, F7 and F9 of an Apple keyboard, going down
        for (data1, key) in [
            (0x0010_0A00, Linux::KeyPlayPause),
            (0x0014_0A00, Linux::KeyPreviousSong),
            (0x0013_0A00, Linux::KeyNextSong),
        ] {
            let press = from_mac(data1).unwrap();
            assert_eq!((press.key, press.down), (key, true));
        }
        // brightness, and neither down nor up
        assert_eq!(from_mac(0x0002_0A00), None);
        assert_eq!(from_mac(0x0010_0000), None);
    }

    #[test]
    fn windows_knows_all_of_them() {
        for key in KEYS {
            let windows = Windows::try_from(key).unwrap();
            assert_eq!(Linux::try_from(windows), Ok(key));
        }
        let virtual_keys = [0xAF, 0xAE, 0xAD, 0xB3, 0xB0, 0xB1];
        assert_eq!(virtual_keys.map(from_virtual_key), KEYS.map(Some));
        assert_eq!(from_virtual_key(0x41), None);
    }

    #[test]
    fn only_the_volume_repeats() {
        let once = KEYS.map(|key| acts_once(key as u32));
        assert_eq!(once, [false, false, true, true, true, true]);
        assert!(!acts_once(Linux::KeyA as u32));
    }
}

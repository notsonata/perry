//! encoding and decoding of the messages described in [`super`]

use lan_mouse_ipc::{IncomingSettings, ModifierKey};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

// next to the messages of the clipboard (0xF8..=0xFA)
const REQUEST: u8 = 0xFB;
const ANSWER: u8 = 0xFC;
const ANNOUNCEMENT_KIND: u8 = 0xFD;

const VERSION: u8 = 1;

const APPLIED: u8 = 0;
const REFUSED: u8 = 1;

/// Sent along with every ping and its answer. Peers that don't know it ignore it.
pub(crate) const ANNOUNCEMENT: [u8; 2] = [ANNOUNCEMENT_KIND, VERSION];

/// Longest datagram that is accepted. What is sent today has less than 400 bytes.
pub(super) const MAX_DATAGRAM_SIZE: usize = 1100;

const _: () = assert!(MAX_DATAGRAM_SIZE < input_stream::RECEIVE_BUFFER_SIZE);

#[derive(Debug, PartialEq)]
pub(super) enum Message {
    Request {
        id: u64,
        /// or why they cannot be used
        settings: Result<IncomingSettings, String>,
    },
    Answer {
        id: u64,
        applied: bool,
    },
    Announcement,
    /// of a type of this module, but not valid
    Invalid,
}

impl Message {
    /// `None` if the datagram is none of this module's
    pub(super) fn decode(datagram: &[u8]) -> Option<Self> {
        let (kind, data) = datagram.split_first()?;
        let message = match *kind {
            REQUEST => data.split_first_chunk().map(|(id, text)| Self::Request {
                id: u64::from_be_bytes(*id),
                settings: if datagram.len() > MAX_DATAGRAM_SIZE {
                    Err("too long".to_owned())
                } else {
                    serde_json::from_slice::<Settings>(text)
                        .map(Into::into)
                        .map_err(|e| e.to_string())
                },
            }),
            ANSWER => data
                .split_first_chunk()
                .and_then(|(id, result)| match *result {
                    [result] => Some(Self::Answer {
                        id: u64::from_be_bytes(*id),
                        applied: result == APPLIED,
                    }),
                    _ => None,
                }),
            // newer versions are announced only by peers that still understand this one
            ANNOUNCEMENT_KIND => data
                .first()
                .is_some_and(|version| *version >= VERSION)
                .then_some(Self::Announcement),
            _ => return None,
        };
        Some(message.unwrap_or(Self::Invalid))
    }
}

pub(super) fn request(id: u64, settings: &IncomingSettings) -> Vec<u8> {
    let mut out = vec![REQUEST];
    out.extend(id.to_be_bytes());
    let settings = Settings::from(settings);
    out.extend(serde_json::to_vec(&settings).expect("plain data"));
    out
}

pub(super) fn answer(id: u64, applied: bool) -> Vec<u8> {
    let mut out = vec![ANSWER];
    out.extend(id.to_be_bytes());
    out.push(if applied { APPLIED } else { REFUSED });
    out
}

/// [`IncomingSettings`] with names of its own, so that a change there does not change what
/// other versions are sent.
#[derive(Deserialize, Serialize)]
#[serde(default)]
struct Settings {
    remap: BTreeMap<Key, Key>,
    invert_scroll_vertical: bool,
    invert_scroll_horizontal: bool,
    scroll_speed: f64,
    pointer_speed: f64,
    touchpad_scroll: bool,
}

#[derive(Clone, Copy, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "lowercase")]
enum Key {
    Ctrl,
    Shift,
    Alt,
    Meta,
}

impl Default for Settings {
    fn default() -> Self {
        (&IncomingSettings::default()).into()
    }
}

impl From<&IncomingSettings> for Settings {
    fn from(settings: &IncomingSettings) -> Self {
        let remap = settings.remap.iter();
        Self {
            remap: remap.map(|(a, b)| ((*a).into(), (*b).into())).collect(),
            invert_scroll_vertical: settings.invert_scroll_vertical,
            invert_scroll_horizontal: settings.invert_scroll_horizontal,
            scroll_speed: settings.scroll_speed,
            pointer_speed: settings.pointer_speed,
            touchpad_scroll: settings.touchpad_scroll,
        }
    }
}

impl From<Settings> for IncomingSettings {
    fn from(settings: Settings) -> Self {
        let remap = settings.remap.into_iter();
        Self {
            remap: remap.map(|(a, b)| (a.into(), b.into())).collect(),
            invert_scroll_vertical: settings.invert_scroll_vertical,
            invert_scroll_horizontal: settings.invert_scroll_horizontal,
            scroll_speed: settings.scroll_speed,
            pointer_speed: settings.pointer_speed,
            touchpad_scroll: settings.touchpad_scroll,
        }
    }
}

impl From<ModifierKey> for Key {
    fn from(key: ModifierKey) -> Self {
        match key {
            ModifierKey::Ctrl => Self::Ctrl,
            ModifierKey::Shift => Self::Shift,
            ModifierKey::Alt => Self::Alt,
            ModifierKey::Meta => Self::Meta,
        }
    }
}

impl From<Key> for ModifierKey {
    fn from(key: Key) -> Self {
        match key {
            Key::Ctrl => Self::Ctrl,
            Key::Shift => Self::Shift,
            Key::Alt => Self::Alt,
            Key::Meta => Self::Meta,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::listen::decode_event;
    use lan_mouse_proto::MAX_EVENT_SIZE;

    fn decode(text: &str) -> Result<IncomingSettings, String> {
        let mut datagram = vec![REQUEST];
        datagram.extend(7u64.to_be_bytes());
        datagram.extend(text.as_bytes());
        match Message::decode(&datagram) {
            Some(Message::Request { id: 7, settings }) => settings,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn messages_survive_the_round_trip() {
        use ModifierKey::*;
        let settings = IncomingSettings {
            remap: [(Ctrl, Shift), (Shift, Meta), (Alt, Shift), (Meta, Shift)].into(),
            scroll_speed: 0.123_456_789_012_345_67,
            pointer_speed: 9.876_543_210_987_654,
            ..Default::default()
        };
        let datagram = request(u64::MAX, &settings);
        assert!(datagram.len() < 400, "{}", datagram.len());
        let id = u64::MAX;
        let Some(Message::Request {
            id: u64::MAX,
            settings: Ok(decoded),
        }) = Message::decode(&datagram)
        else {
            panic!("{datagram:?}");
        };
        assert_eq!(decoded.remap, settings.remap);
        assert!((decoded.scroll_speed - settings.scroll_speed).abs() < 1e-9);
        assert!((decoded.pointer_speed - settings.pointer_speed).abs() < 1e-9);
        for applied in [false, true] {
            let decoded = Message::decode(&answer(id, applied));
            assert_eq!(decoded, Some(Message::Answer { id, applied }));
        }
        let decoded = Message::decode(&ANNOUNCEMENT);
        assert_eq!(decoded, Some(Message::Announcement));
    }

    #[test]
    fn other_versions_may_know_more_or_fewer_settings() {
        assert_eq!(decode("{}"), Ok(IncomingSettings::default()));
        let settings = decode(r#"{"scroll_speed":2,"new":{"a":[1]},"touchpad_scroll":false}"#);
        let expected = IncomingSettings {
            scroll_speed: 2.,
            touchpad_scroll: false,
            ..Default::default()
        };
        assert_eq!(settings, Ok(expected));
        assert_eq!(
            Message::decode(&[ANNOUNCEMENT_KIND, VERSION + 1, 5]),
            Some(Message::Announcement)
        );
    }

    #[test]
    fn what_is_not_valid_is_refused() {
        for text in [
            "",
            "[",
            "{} {}",
            r#"{"scroll_speed":null}"#,
            r#"{"scroll_speed":1e999}"#,
            r#"{"scroll_speed":NaN}"#,
            r#"{"scroll_speed":"1"}"#,
            r#"{"remap":{"hyper":"ctrl"}}"#,
        ] {
            assert!(decode(text).is_err(), "{text}");
        }
        let long = format!(r#"{{"new":"{}"}}"#, "x".repeat(MAX_DATAGRAM_SIZE));
        assert!(decode(&long).is_err());
        for datagram in [
            &[REQUEST, 1][..],
            &[ANSWER, 0, 0, 0, 0, 0, 0, 0, 0],
            &[ANSWER, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            &[ANNOUNCEMENT_KIND],
            &[ANNOUNCEMENT_KIND, 0],
        ] {
            assert_eq!(Message::decode(datagram), Some(Message::Invalid));
        }
    }

    #[test]
    fn the_other_protocols_do_not_know_these_messages() {
        for kind in (0..REQUEST).chain(ANNOUNCEMENT_KIND + 1..=u8::MAX) {
            assert_eq!(Message::decode(&[kind, 1, 1]), None);
        }
        for kind in REQUEST..=ANNOUNCEMENT_KIND {
            let datagram = [kind; MAX_EVENT_SIZE];
            assert!(decode_event(&datagram).is_err());
            assert!(input_stream::Message::decode(&datagram).is_none());
        }
        // older builds that receive into a buffer of this size end the connection if a
        // datagram is longer
        assert!(ANNOUNCEMENT.len() <= MAX_EVENT_SIZE);
    }
}

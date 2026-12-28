//! The few choices the app itself has to remember, kept in a small JSON file next to its
//! other data. Everything else belongs to the service and its config file.

use serde::{Deserialize, Serialize};

use crate::control::{CameraSettings, SoundSettings};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// the user stopped the service; it stays stopped until it is started again
    pub stopped: bool,
    pub detailed_logs: bool,
    /// files are dragged between this device and the others
    pub drag_files: bool,
    pub sound: SoundSettings,
    #[serde(flatten)]
    pub camera: CameraSettings,
}

impl Settings {
    /// `None` if the file is not what [`Settings::encode`] writes
    pub fn decode(contents: &str) -> Option<Self> {
        serde_json::from_str(contents).ok()
    }

    pub fn encode(&self) -> String {
        let mut json = serde_json::to_string_pretty(self).expect("plain data");
        json.push('\n');
        json
    }
}

/// What "Detailed logs" sets for the service. Never `trace`: typed keys appear there.
pub const DETAILED_LOG_LEVEL: &str = "info,lan_mouse=debug,input_capture=debug,\
    input_emulation=debug,input_stream=debug,clipboard_sync=debug,lan_mouse_ipc=debug";

/// The log level to start the service with. `None`: leave the environment alone, which
/// either has no level or one (`inherited`) that somebody chose on purpose.
pub fn service_log_level(detailed: bool, inherited: bool) -> Option<&'static str> {
    (detailed && !inherited).then_some(DETAILED_LOG_LEVEL)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::{Access, Output};

    #[test]
    fn round_trip() {
        for stopped in [false, true] {
            for detailed_logs in [false, true] {
                for drag_files in [false, true] {
                    let settings = Settings {
                        stopped,
                        detailed_logs,
                        drag_files,
                        sound: SoundSettings {
                            shared: !drag_files,
                            output: Output::Only("aa:bb".to_owned()),
                            microphone: match stopped {
                                true => Access::Only("cc:dd".to_owned()),
                                false => Access::Everyone,
                            },
                            microphone_of: drag_files.then(|| "aa:bb".to_owned()),
                            microphone_unwanted: stopped
                                .then(|| "cc:dd".to_owned())
                                .into_iter()
                                .collect(),
                        },
                        camera: CameraSettings {
                            shared: stopped.then_some(detailed_logs),
                            offered_to: match detailed_logs {
                                true => Access::Only("ee:ff".to_owned()),
                                false => Access::NoOne,
                            },
                            camera_of: stopped.then(|| "aa:bb".to_owned()),
                            camera_unwanted: drag_files
                                .then(|| "cc:dd".to_owned())
                                .into_iter()
                                .collect(),
                        },
                    };
                    assert_eq!(Settings::decode(&settings.encode()), Some(settings));
                }
            }
        }
    }

    #[test]
    fn missing_and_unknown_fields_are_fine_but_garbage_is_not() {
        let stopped = Settings {
            stopped: true,
            ..Default::default()
        };
        let newer = r#"{"stopped": true, "added_later": 3}"#;
        assert_eq!(Settings::decode(newer), Some(stopped));
        assert_eq!(Settings::decode("{}"), Some(Settings::default()));
        // sound is shared in another way since, and has to be turned on again
        let older = r#"{"sound": {"on": ["aa:bb"], "from": []}}"#;
        assert_eq!(Settings::decode(older), Some(Settings::default()));
        for broken in ["", "{", "[1]", r#"{"stopped": "yes"}"#, "{}{}"] {
            assert_eq!(Settings::decode(broken), None, "{broken}");
        }
    }

    #[test]
    fn who_may_use_the_camera_is_known_from_before() {
        let older = r#"{"camera": "aa:bb", "sound": {"shared": true, "microphone": "cc:dd"}}"#;
        let settings = Settings::decode(older).unwrap();
        assert_eq!(settings.camera.shared, None);
        let only = |device: &str| Access::Only(device.to_owned());
        assert_eq!(settings.camera.offered_to, only("aa:bb"));
        assert_eq!(settings.sound.microphone, only("cc:dd"));
        let older = Settings::decode(r#"{"camera": null}"#).unwrap();
        assert_eq!(older, Settings::default());
    }

    #[test]
    fn the_detailed_level_gives_way_to_the_environment_and_is_never_trace() {
        assert_eq!(service_log_level(true, false), Some(DETAILED_LOG_LEVEL));
        assert_eq!(service_log_level(true, true), None);
        assert_eq!(service_log_level(false, false), None);
        assert!(!DETAILED_LOG_LEVEL.contains("trace"));
        assert!(!DETAILED_LOG_LEVEL.contains(char::is_whitespace));
    }
}

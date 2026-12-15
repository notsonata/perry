//! The input settings while they are being changed: edits show at once, reach the
//! service once the user pauses, and are not overwritten by its late answers.

use std::time::{Duration, Instant};

use lan_mouse_ipc::{IncomingSettings, ModifierKey};

/// how long after the last change the settings are sent
pub const DEBOUNCE: Duration = Duration::from_millis(300);

/// how long an answer that differs from what was sent counts as an older one
const ANSWER: Duration = Duration::from_secs(2);

/// the sliders' range; the service accepts more
pub const SPEED: std::ops::RangeInclusive<f64> = 0.25..=4.0;

#[derive(Debug, Default)]
pub struct InputSettings {
    /// what the service said last
    known: Option<IncomingSettings>,
    draft: Option<Draft>,
}

#[derive(Debug)]
struct Draft {
    settings: IncomingSettings,
    progress: Progress,
}

#[derive(Debug)]
enum Progress {
    Edited { due: Instant },
    Sent { at: Instant },
}

impl InputSettings {
    /// what to show; `None` until the service has reported it
    pub fn get(&self) -> Option<&IncomingSettings> {
        let draft = self.draft.as_ref().map(|d| &d.settings);
        draft.or(self.known.as_ref())
    }

    pub fn edit(&mut self, settings: IncomingSettings, now: Instant) {
        if self.known.is_none() || self.get() == Some(&settings) {
            return;
        }
        let progress = Progress::Edited {
            due: now + DEBOUNCE,
        };
        self.draft = Some(Draft { settings, progress });
    }

    /// when there is something to send, if so
    pub fn due(&self) -> Option<Instant> {
        match self.draft.as_ref()?.progress {
            Progress::Edited { due } => Some(due),
            Progress::Sent { .. } => None,
        }
    }

    /// the settings to send now, if their time has come
    pub fn take_due(&mut self, now: Instant) -> Option<IncomingSettings> {
        self.due().filter(|due| *due <= now)?;
        self.take_unsent(now)
    }

    /// the settings not sent yet, for when the window closes
    pub fn take_unsent(&mut self, now: Instant) -> Option<IncomingSettings> {
        self.due()?;
        let draft = self.draft.as_mut()?;
        draft.progress = Progress::Sent { at: now };
        Some(draft.settings.clone())
    }

    pub fn received(&mut self, settings: IncomingSettings, now: Instant) {
        if let Some(draft) = &self.draft {
            if let Progress::Sent { at } = draft.progress {
                if same(&draft.settings, &settings) || now.duration_since(at) > ANSWER {
                    self.draft = None;
                }
            }
        }
        self.known = Some(settings);
    }

    /// The service refused what was sent; what it uses instead follows.
    pub fn refused(&mut self) {
        if matches!(&self.draft, Some(d) if matches!(d.progress, Progress::Sent { .. })) {
            self.draft = None;
        }
    }
}

/// equal but for what JSON may do to the last digit of a number
fn same(a: &IncomingSettings, b: &IncomingSettings) -> bool {
    let near = |a: f64, b: f64| (a - b).abs() < 1e-9;
    near(a.scroll_speed, b.scroll_speed)
        && near(a.pointer_speed, b.pointer_speed)
        && *a
            == IncomingSettings {
                scroll_speed: a.scroll_speed,
                pointer_speed: a.pointer_speed,
                ..b.clone()
            }
}

/// the key that `key` acts as
pub fn acts_as(settings: &IncomingSettings, key: ModifierKey) -> ModifierKey {
    settings.remap.get(&key).copied().unwrap_or(key)
}

pub fn set_acts_as(settings: &mut IncomingSettings, key: ModifierKey, target: ModifierKey) {
    if key == target {
        settings.remap.remove(&key);
    } else {
        settings.remap.insert(key, target);
    }
}

pub fn swapped(settings: &IncomingSettings) -> bool {
    acts_as(settings, ModifierKey::Ctrl) == ModifierKey::Meta
        && acts_as(settings, ModifierKey::Meta) == ModifierKey::Ctrl
}

pub fn swap(settings: &mut IncomingSettings) {
    set_acts_as(settings, ModifierKey::Ctrl, ModifierKey::Meta);
    set_acts_as(settings, ModifierKey::Meta, ModifierKey::Ctrl);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn speed(pointer_speed: f64) -> IncomingSettings {
        IncomingSettings {
            pointer_speed,
            ..Default::default()
        }
    }

    fn shown(settings: &InputSettings) -> f64 {
        settings.get().unwrap().pointer_speed
    }

    #[test]
    fn changes_are_sent_once_after_a_pause() {
        let t0 = Instant::now();
        let mut s = InputSettings::default();
        // nothing to change before the service has said what it uses
        s.edit(speed(2.), t0);
        assert!(s.get().is_none());

        s.received(speed(1.), t0);
        s.edit(speed(1.), t0);
        assert_eq!(s.due(), None);
        s.edit(speed(1.5), t0);
        let t1 = t0 + DEBOUNCE / 2;
        s.edit(speed(2.), t1);
        assert_eq!(s.take_due(t0 + DEBOUNCE), None);
        assert_eq!(s.take_due(t1 + DEBOUNCE), Some(speed(2.)));
        assert_eq!(s.take_due(t1 + DEBOUNCE * 9), None);
        assert_eq!(s.take_unsent(t1 + DEBOUNCE * 9), None);
    }

    #[test]
    fn late_answers_do_not_undo_an_edit() {
        let t0 = Instant::now();
        let mut s = InputSettings::default();
        s.received(speed(1.), t0);
        s.edit(speed(2.), t0);
        s.received(speed(1.), t0);
        assert_eq!(shown(&s), 2.);
        let sent = s.take_due(t0 + DEBOUNCE).unwrap();
        // an answer to somebody else's `Sync` that was already on its way
        s.received(speed(1.), t0 + DEBOUNCE);
        assert_eq!(shown(&s), 2.);
        // dragged on before the answer came
        s.edit(speed(3.), t0 + DEBOUNCE);
        s.received(sent, t0 + DEBOUNCE);
        assert_eq!(shown(&s), 3.);
        let sent = s.take_unsent(t0 + DEBOUNCE).unwrap();
        s.received(sent, t0 + DEBOUNCE);
        // from now on, others can change it
        s.received(speed(0.5), t0 + DEBOUNCE);
        assert_eq!(shown(&s), 0.5);
    }

    #[test]
    fn an_answer_that_never_matches_wins_in_the_end() {
        let t0 = Instant::now();
        let mut s = InputSettings::default();
        s.received(speed(1.), t0);
        s.edit(speed(2.), t0);
        s.take_unsent(t0);
        s.received(speed(1.), t0 + ANSWER * 2);
        assert_eq!(shown(&s), 1.);
    }

    #[test]
    fn a_refusal_goes_back_to_what_the_service_uses() {
        let t0 = Instant::now();
        let mut s = InputSettings::default();
        s.received(speed(1.), t0);
        s.edit(speed(2.), t0);
        // about something else
        s.refused();
        assert_eq!(shown(&s), 2.);
        s.take_unsent(t0);
        s.refused();
        assert_eq!(shown(&s), 1.);
    }

    #[test]
    fn modifiers() {
        use ModifierKey::*;
        let mut s = IncomingSettings::default();
        assert_eq!(acts_as(&s, Ctrl), Ctrl);
        set_acts_as(&mut s, Shift, Alt);
        swap(&mut s);
        assert!(swapped(&s));
        assert_eq!(acts_as(&s, Shift), Alt);
        set_acts_as(&mut s, Meta, Meta);
        assert!(!swapped(&s));
        assert!(!s.remap.contains_key(&Meta));
    }
}

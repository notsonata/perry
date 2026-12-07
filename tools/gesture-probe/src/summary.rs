//! Platform-independent part of the multitouch mode: layout sanity checks and
//! the per-touch-sequence summary a recognizer would be built on.

/// Most contacts a trackpad plausibly reports (ten fingers and a palm).
pub const MAX_PLAUSIBLE_CONTACTS: usize = 11;
/// Hard limit on the contact count the framework passes. Beyond it the frame
/// is skipped without reading the contact array at all.
pub const MAX_DECODABLE_CONTACTS: i32 = 20;

#[derive(Clone, Copy, Debug)]
pub struct Contact {
    pub identifier: i32,
    pub state: i32,
    /// normalized surface position, origin bottom-left
    pub x: f32,
    pub y: f32,
    pub vx: f32,
    pub vy: f32,
    pub size: f32,
    pub angle: f32,
    pub major: f32,
    pub minor: f32,
}

impl Contact {
    /// MakeTouch or Touching: the finger is actually on the surface.
    pub fn is_down(&self) -> bool {
        matches!(self.state, 3 | 4)
    }
}

/// Signs that the assumed struct layout does not match this macOS version.
pub fn layout_problems(contacts: &[Contact]) -> Vec<String> {
    let mut problems = Vec::new();
    if contacts.len() > MAX_PLAUSIBLE_CONTACTS {
        problems.push(format!("implausible finger count {}", contacts.len()));
    }
    for (i, c) in contacts.iter().enumerate() {
        if !(0.0..=1.0).contains(&c.x) || !(0.0..=1.0).contains(&c.y) {
            problems.push(format!(
                "contact {i}: normalized position ({}, {}) outside [0,1]",
                c.x, c.y
            ));
        }
        if !(0..=7).contains(&c.state) {
            problems.push(format!("contact {i}: state {} outside 0..=7", c.state));
        }
        // generous bounds: these only catch fields read at the wrong offset.
        // `contains` is false for NaN.
        for (name, value, range) in [
            ("vx", c.vx, -1000.0..=1000.0),
            ("vy", c.vy, -1000.0..=1000.0),
            ("size", c.size, 0.0..=100.0),
            ("angle", c.angle, -7.0..=7.0),
            ("major axis", c.major, 0.0..=1000.0),
            ("minor axis", c.minor, 0.0..=1000.0),
        ] {
            if !range.contains(&value) {
                problems.push(format!("contact {i}: implausible {name} {value}"));
            }
        }
    }
    problems
}

#[derive(Clone, Copy, Debug)]
struct Shape {
    centroid: (f64, f64),
    /// mean distance of the contacts from the centroid
    spread: f64,
}

impl Shape {
    fn of(contacts: &[&Contact]) -> Self {
        let n = contacts.len() as f64;
        let x = contacts.iter().map(|c| f64::from(c.x)).sum::<f64>() / n;
        let y = contacts.iter().map(|c| f64::from(c.y)).sum::<f64>() / n;
        let spread = contacts
            .iter()
            .map(|c| (f64::from(c.x) - x).hypot(f64::from(c.y) - y))
            .sum::<f64>()
            / n;
        Shape {
            centroid: (x, y),
            spread,
        }
    }
}

struct Sequence {
    start: f64,
    max_fingers: usize,
    /// first and latest shape seen with `max_fingers` down. Comparing across
    /// different finger counts would make the centroid jump as fingers land
    /// and lift.
    first: Shape,
    last: Shape,
}

#[derive(Debug)]
pub struct Summary {
    pub max_fingers: usize,
    pub duration_ms: f64,
    pub dx: f64,
    pub dy: f64,
    pub spread_start: f64,
    pub spread_end: f64,
}

/// Follows one device from the first finger down until the first frame with no
/// finger down. Waiting for an empty frame would merge two gestures when that
/// frame is missing. Only frames that pass [`layout_problems`] belong here.
#[derive(Default)]
pub struct Tracker {
    sequence: Option<Sequence>,
}

impl Tracker {
    /// `timestamp` is the framework's frame time in seconds.
    pub fn push(&mut self, timestamp: f64, contacts: &[Contact]) -> Option<Summary> {
        let down: Vec<&Contact> = contacts.iter().filter(|c| c.is_down()).collect();
        if down.is_empty() {
            return self.finish(timestamp);
        }
        let shape = Shape::of(&down);
        let sequence = self.sequence.get_or_insert(Sequence {
            start: timestamp,
            max_fingers: 0,
            first: shape,
            last: shape,
        });
        if down.len() > sequence.max_fingers {
            sequence.max_fingers = down.len();
            sequence.first = shape;
            sequence.last = shape;
        } else if down.len() == sequence.max_fingers {
            sequence.last = shape;
        }
        None
    }

    /// Drop the open sequence without a summary, e.g. after a suspect frame
    /// that may have been its lift. Returns whether one was open.
    pub fn abandon(&mut self) -> bool {
        self.sequence.take().is_some()
    }

    fn finish(&mut self, timestamp: f64) -> Option<Summary> {
        let s = self.sequence.take()?;
        Some(Summary {
            max_fingers: s.max_fingers,
            duration_ms: (timestamp - s.start) * 1000.0,
            dx: s.last.centroid.0 - s.first.centroid.0,
            dy: s.last.centroid.1 - s.first.centroid.1,
            spread_start: s.first.spread,
            spread_end: s.last.spread,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contact(state: i32, x: f32, y: f32) -> Contact {
        Contact {
            identifier: 1,
            state,
            x,
            y,
            vx: 0.0,
            vy: 0.0,
            size: 0.5,
            angle: 0.0,
            major: 8.0,
            minor: 7.0,
        }
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-6
    }

    #[test]
    fn measures_between_frames_at_the_peak_finger_count() {
        let mut t = Tracker::default();
        // one finger lands before the other
        assert!(t.push(1.0, &[contact(3, 0.1, 0.5)]).is_none());
        assert!(
            t.push(1.1, &[contact(4, 0.2, 0.5), contact(3, 0.4, 0.5)])
                .is_none()
        );
        assert!(
            t.push(1.2, &[contact(4, 0.5, 0.75), contact(4, 0.9, 0.75)])
                .is_none()
        );
        // one lifts (BreakTouch) before the other
        assert!(
            t.push(1.3, &[contact(5, 0.5, 0.75), contact(4, 0.9, 0.75)])
                .is_none()
        );
        // The last contact has lifted, but is still present in the raw frame.
        let s = t
            .push(1.4, &[contact(5, 0.9, 0.75)])
            .expect("sequence ended");
        assert_eq!(s.max_fingers, 2);
        assert!(close(s.duration_ms, 400.0), "{s:?}");
        assert!(close(s.dx, 0.4) && close(s.dy, 0.25), "{s:?}");
        assert!(close(s.spread_start, 0.1), "{s:?}");
        assert!(close(s.spread_end, 0.2), "{s:?}");
        assert!(t.push(1.6, &[]).is_none());
    }

    #[test]
    fn hovering_contacts_do_not_start_a_sequence() {
        let mut t = Tracker::default();
        assert!(t.push(1.0, &[contact(2, 0.5, 0.5)]).is_none());
        assert!(t.push(1.1, &[]).is_none());
    }

    #[test]
    fn a_missing_empty_frame_does_not_merge_gestures() {
        let mut t = Tracker::default();
        let three = |x| [contact(4, x, 0.5), contact(4, x, 0.6), contact(4, x, 0.7)];
        assert!(t.push(1.0, &three(0.2)).is_none());
        assert!(t.push(1.1, &three(0.5)).is_none());
        // only hovering and lifting contacts, never an empty frame
        let first = t
            .push(1.2, &[contact(5, 0.5, 0.5), contact(2, 0.5, 0.6)])
            .expect("first gesture ended");
        assert!(t.push(1.3, &[contact(7, 0.5, 0.5)]).is_none());
        let two = |y| [contact(4, 0.4, y), contact(4, 0.6, y)];
        assert!(t.push(5.0, &two(0.8)).is_none());
        assert!(t.push(5.1, &two(0.6)).is_none());
        let second = t
            .push(5.3, &[contact(6, 0.4, 0.6)])
            .expect("second gesture ended");
        assert_eq!((first.max_fingers, second.max_fingers), (3, 2));
        assert!(close(first.duration_ms, 200.0), "{first:?}");
        assert!(close(second.duration_ms, 300.0), "{second:?}");
        assert!(close(first.dx, 0.3) && close(first.dy, 0.0), "{first:?}");
        assert!(
            close(second.dx, 0.0) && close(second.dy, -0.2),
            "{second:?}"
        );
    }

    #[test]
    fn an_abandoned_sequence_is_not_merged_with_the_next_gesture() {
        let mut t = Tracker::default();
        let three = |x| [contact(4, x, 0.5), contact(4, x, 0.6), contact(4, x, 0.7)];
        assert!(t.push(1.0, &three(0.2)).is_none());
        assert!(t.push(1.1, &three(0.5)).is_none());
        // the lift frame was suspect and never reached the tracker
        assert!(t.abandon());
        assert!(!t.abandon(), "nothing left open");
        let two = |y| [contact(4, 0.4, y), contact(4, 0.6, y)];
        assert!(t.push(5.0, &two(0.8)).is_none());
        assert!(t.push(5.1, &two(0.6)).is_none());
        let next = t
            .push(5.3, &[contact(6, 0.4, 0.6)])
            .expect("second gesture ended");
        assert_eq!(next.max_fingers, 2);
        assert!(close(next.duration_ms, 300.0), "{next:?}");
        assert!(close(next.dx, 0.0) && close(next.dy, -0.2), "{next:?}");
    }

    #[test]
    fn flags_implausible_layouts() {
        assert!(layout_problems(&[contact(4, 0.0, 1.0)]).is_empty());
        assert_eq!(layout_problems(&[contact(4, 1.5, 0.5)]).len(), 1);
        assert_eq!(layout_problems(&[contact(4, f32::NAN, 0.5)]).len(), 1);
        assert_eq!(layout_problems(&[contact(99, 0.5, 0.5)]).len(), 1);
        let garbage = Contact {
            vx: f32::INFINITY,
            size: -1.0,
            major: f32::NAN,
            ..contact(4, 0.5, 0.5)
        };
        assert_eq!(layout_problems(&[garbage]).len(), 3);
        assert_eq!(layout_problems(&[contact(4, 0.5, 0.5); 12]).len(), 1);
    }
}

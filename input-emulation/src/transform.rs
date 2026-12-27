//! Receiver-side input transformation (Perry).
//!
//! Every connected peer gets a [`PeerTransform`]. It applies the peer's
//! [`PeerSettings`] (modifier remap, scroll direction and speed, pointer speed) to incoming events
//! before they reach the emulation backend, and it records what was *actually
//! emulated* (keys and mouse buttons) so everything can be released again when
//! control leaves, the peer disconnects, or the settings change.
//!
//! The module is pure: it never talks to a backend, so it is fully unit
//! testable. [`crate::InputEmulation`] feeds it events and forwards its output.
//!
//! The remap tables and mask handling follow feschber/lan-mouse#483 and #538
//! (KhacPM, Teng Lin), re-keyed onto the receiver and made per peer. The
//! held-button tracking follows #572 (zhoujinze).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::{self, Display};

use input_event::{Event, KeyboardEvent, PointerEvent, scancode::Linux};

use crate::scroll::{Carry, WHEEL_UNITS_PER_POINT};

/// axis ids carried by [`PointerEvent::Axis`] / [`PointerEvent::AxisDiscrete120`]
const AXIS_VERTICAL: u8 = 0;
const AXIS_HORIZONTAL: u8 = 1;

/// A modifier family. Each covers the left and the right key.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum Modifier {
    Ctrl,
    Shift,
    Alt,
    /// Windows key / Command
    Meta,
}

impl Modifier {
    pub const ALL: [Modifier; 4] = [
        Modifier::Ctrl,
        Modifier::Shift,
        Modifier::Alt,
        Modifier::Meta,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Modifier::Ctrl => "ctrl",
            Modifier::Shift => "shift",
            Modifier::Alt => "alt",
            Modifier::Meta => "meta",
        }
    }

    /// The key (evdev code) for one side of this modifier.
    const fn key(self, side: Side) -> u32 {
        (match (self, side) {
            (Modifier::Ctrl, Side::Left) => Linux::KeyLeftCtrl,
            (Modifier::Ctrl, Side::Right) => Linux::KeyRightCtrl,
            (Modifier::Shift, Side::Left) => Linux::KeyLeftShift,
            (Modifier::Shift, Side::Right) => Linux::KeyRightShift,
            (Modifier::Alt, Side::Left) => Linux::KeyLeftAlt,
            (Modifier::Alt, Side::Right) => Linux::KeyRightAlt,
            (Modifier::Meta, Side::Left) => Linux::KeyLeftMeta,
            (Modifier::Meta, Side::Right) => Linux::KeyRightMeta,
        }) as u32
    }

    /// The keys (evdev codes) of all modifiers, left and right.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn all_keys() -> [u32; 8] {
        let mut keys = [0; 8];
        for (i, key) in Modifier::ALL
            .into_iter()
            .flat_map(|m| [m.key(Side::Left), m.key(Side::Right)])
            .enumerate()
        {
            keys[i] = key;
        }
        keys
    }

    /// X11-style bit in the masks carried by [`KeyboardEvent::Modifiers`].
    const fn mask_bit(self) -> u32 {
        match self {
            Modifier::Shift => 1 << 0,
            Modifier::Ctrl => 1 << 2,
            Modifier::Alt => 1 << 3,  // Mod1
            Modifier::Meta => 1 << 6, // Mod4
        }
    }

    /// The modifier and side a key (evdev code) belongs to, if it is one.
    fn of_key(key: u32) -> Option<(Modifier, Side)> {
        Modifier::ALL.into_iter().find_map(|m| {
            [Side::Left, Side::Right]
                .into_iter()
                .find(|&s| m.key(s) == key)
                .map(|s| (m, s))
        })
    }
}

/// What a key is, for the log. Not which one if it may be part of what the user types.
fn kind(key: u32) -> String {
    if let Some((modifier, _)) = Modifier::of_key(key) {
        return format!("a {modifier} key");
    }
    const SCROLLING: [Linux; 8] = [
        Linux::KeyUp,
        Linux::KeyDown,
        Linux::KeyLeft,
        Linux::KeyRight,
        Linux::KeyPageUp,
        Linux::KeyPageDown,
        Linux::KeyHome,
        Linux::KeyEnd,
    ];
    if SCROLLING.iter().any(|&k| k as u32 == key) {
        "an arrow or page key"
    } else if key == Linux::KeyScrollLock as u32 {
        "the scroll lock key"
    } else {
        "a key"
    }
    .to_owned()
}

impl Display for Modifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Side {
    Left,
    Right,
}

/// How events from one peer are transformed before they are emulated.
///
/// The default changes nothing.
#[derive(Clone, Debug, PartialEq)]
pub struct PeerSettings {
    /// source modifier => emitted modifier; identity entries are dropped so
    /// that equal behavior compares equal
    remap: BTreeMap<Modifier, Modifier>,
    invert_scroll_vertical: bool,
    invert_scroll_horizontal: bool,
    /// factor for scroll distances
    scroll_speed: f64,
    /// factor for pointer movement
    pointer_speed: f64,
    /// Trackpad scrolling reaches the backend as distances (`PointerEvent::Axis`), which the
    /// Windows backend may inject as a touchpad. If this is off, they become wheel events here.
    touchpad_scroll: bool,
    /// Movement while the peer holds a button is moved twice as often (Windows only).
    smooth_drag: bool,
}

impl Default for PeerSettings {
    fn default() -> Self {
        Self::new([], false, false)
    }
}

impl PeerSettings {
    pub fn new(
        remap: impl IntoIterator<Item = (Modifier, Modifier)>,
        invert_scroll_vertical: bool,
        invert_scroll_horizontal: bool,
    ) -> Self {
        Self {
            remap: remap.into_iter().filter(|(from, to)| from != to).collect(),
            invert_scroll_vertical,
            invert_scroll_horizontal,
            scroll_speed: 1.,
            pointer_speed: 1.,
            touchpad_scroll: true,
            smooth_drag: false,
        }
    }

    pub fn with_scroll_speed(self, scroll_speed: f64) -> Self {
        Self {
            scroll_speed,
            ..self
        }
    }

    pub fn with_pointer_speed(self, pointer_speed: f64) -> Self {
        Self {
            pointer_speed,
            ..self
        }
    }

    /// `false` turns trackpad scrolling into wheel events (Windows only, other backends are not
    /// affected)
    pub fn with_touchpad_scroll(self, touchpad_scroll: bool) -> Self {
        Self {
            touchpad_scroll,
            ..self
        }
    }

    /// `true` fills in movement while the peer drags (Windows only)
    pub fn with_smooth_drag(self, smooth_drag: bool) -> Self {
        Self {
            smooth_drag,
            ..self
        }
    }

    pub(crate) fn smooth_drag(&self) -> bool {
        self.smooth_drag
    }

    /// true if events pass through unchanged
    pub fn is_identity(&self) -> bool {
        *self == Self::default()
    }

    /// the key actually emulated when `key` is pressed on the peer
    fn map_key(&self, key: u32) -> u32 {
        match Modifier::of_key(key) {
            Some((modifier, side)) => match self.remap.get(&modifier) {
                Some(to) => to.key(side),
                None => key,
            },
            None => key,
        }
    }

    /// Rewrite a modifier mask consistently with [`Self::map_key`].
    fn map_mask(&self, mask: u32) -> u32 {
        if self.remap.is_empty() {
            return mask;
        }
        // Clear every source bit before setting any target bit, so that a
        // swap (a => b together with b => a) keeps both, and so that all
        // mappings apply simultaneously instead of chaining.
        let mut out = mask;
        for from in self.remap.keys() {
            out &= !from.mask_bit();
        }
        for (from, to) in &self.remap {
            if mask & from.mask_bit() != 0 {
                out |= to.mask_bit();
            }
        }
        out
    }

    /// Are scroll distances turned into wheel events here? Only the Windows backend can do
    /// something else with them.
    fn wheel_only(&self) -> bool {
        cfg!(any(windows, test)) && !self.touchpad_scroll
    }

    /// what scroll distances on `axis` are multiplied with
    fn scroll_factor(&self, axis: u8) -> f64 {
        let invert = match axis {
            AXIS_VERTICAL => self.invert_scroll_vertical,
            AXIS_HORIZONTAL => self.invert_scroll_horizontal,
            _ => return 1.,
        };
        if invert {
            -self.scroll_speed
        } else {
            self.scroll_speed
        }
    }
}

/// Per-handle state: the settings, and what is currently held down on the
/// receiving machine because of this peer.
#[derive(Debug, Default)]
pub(crate) struct PeerTransform {
    settings: PeerSettings,
    /// physical (source) key => key that was emulated for it
    keys: HashMap<u32, u32>,
    /// emulated key => number of source keys holding it down. The emulated key
    /// is released only when this drops to zero.
    emulated: BTreeMap<u32, usize>,
    /// mouse buttons that are held down
    buttons: BTreeSet<u32>,
    /// Source keys that were flushed by [`Self::release_all`] (settings reload,
    /// control handed back) and may still be physically down on the peer. Their
    /// auto-repeats are not presses, and their final release is not forwarded
    /// again. Forgotten on the physical release, and by [`Self::new_session`].
    flushed_keys: HashSet<u32>,
    /// same for mouse buttons
    flushed_buttons: BTreeSet<u32>,
    /// fractions of wheel units
    wheel_carry: Carry,
}

impl PeerTransform {
    #[cfg(test)]
    pub(crate) fn settings(&self) -> &PeerSettings {
        &self.settings
    }

    pub(crate) fn has_pressed_keys(&self) -> bool {
        !self.keys.is_empty()
    }

    pub(crate) fn has_pressed_buttons(&self) -> bool {
        !self.buttons.is_empty()
    }

    /// Replace the settings. If they differ, the releases for everything held
    /// under the old settings are returned and must be emulated first.
    pub(crate) fn set_settings(&mut self, settings: PeerSettings) -> Vec<Event> {
        if self.settings == settings {
            return Vec::new();
        }
        let releases = self.release_all();
        self.settings = settings;
        releases
    }

    /// Transform an incoming event. Returns the event to emulate, or `None` if
    /// it must be dropped (a repeated press, or a key release that was never
    /// seen pressed).
    pub(crate) fn transform(&mut self, event: Event) -> Option<Event> {
        match event {
            Event::Keyboard(KeyboardEvent::Key { time, key, state }) => {
                if state != 0 {
                    self.press_key(time, key, state)
                } else {
                    self.release_key(time, key)
                }
            }
            Event::Keyboard(KeyboardEvent::Modifiers {
                depressed,
                latched,
                locked,
                group,
            }) => Some(Event::Keyboard(KeyboardEvent::Modifiers {
                depressed: self.settings.map_mask(depressed),
                latched: self.settings.map_mask(latched),
                locked: self.settings.map_mask(locked),
                group,
            })),
            Event::Pointer(PointerEvent::Button {
                time,
                button,
                state,
            }) => {
                if state != 0 {
                    if self.flushed_buttons.contains(&button) {
                        // still the press that was flushed
                        return None;
                    }
                    // a press of a button that is already down is dropped
                    self.buttons
                        .insert(button)
                        .then_some(Event::Pointer(PointerEvent::Button {
                            time,
                            button,
                            state,
                        }))
                } else {
                    // Always forwarded, as before this module existed: a
                    // release for a button we did not see pressed (e.g. the
                    // press predates a settings change) must not be swallowed.
                    // The release of a flushed button was already emulated.
                    if self.flushed_buttons.remove(&button) {
                        return None;
                    }
                    self.buttons.remove(&button);
                    Some(event)
                }
            }
            Event::Pointer(PointerEvent::Axis { time, axis, value }) => {
                let value = value * self.settings.scroll_factor(axis);
                if self.settings.wheel_only() && matches!(axis, AXIS_VERTICAL | AXIS_HORIZONTAL) {
                    // the units of a point are the same as for the wheel path of the backend
                    let value = self.wheel_carry.whole(axis, value * WHEEL_UNITS_PER_POINT);
                    return (value != 0).then_some(Event::Pointer(PointerEvent::AxisDiscrete120 {
                        axis,
                        value,
                    }));
                }
                Some(Event::Pointer(PointerEvent::Axis { time, axis, value }))
            }
            Event::Pointer(PointerEvent::AxisDiscrete120 { axis, value }) => {
                let value = f64::from(value) * self.settings.scroll_factor(axis);
                let value = self.wheel_carry.whole(axis, value);
                (value != 0).then_some(Event::Pointer(PointerEvent::AxisDiscrete120 {
                    axis,
                    value,
                }))
            }
            Event::Pointer(PointerEvent::Motion { time, dx, dy }) => {
                Some(Event::Pointer(PointerEvent::Motion {
                    time,
                    dx: dx * self.settings.pointer_speed,
                    dy: dy * self.settings.pointer_speed,
                }))
            }
        }
    }

    fn press_key(&mut self, time: u32, key: u32, state: u8) -> Option<Event> {
        if self.keys.contains_key(&key) || self.flushed_keys.contains(&key) {
            // double press, or the auto-repeat of a key that was flushed
            return None;
        }
        let emulated = self.settings.map_key(key);
        self.keys.insert(key, emulated);
        let holders = self.emulated.entry(emulated).or_insert(0);
        *holders += 1;
        // another source key already holds the emulated key down
        (*holders == 1).then_some(Event::Keyboard(KeyboardEvent::Key {
            time,
            key: emulated,
            state,
        }))
    }

    fn release_key(&mut self, time: u32, key: u32) -> Option<Event> {
        // the physical release of a flushed key: already emulated
        self.flushed_keys.remove(&key);
        // release of a key that is not held (or was already released)
        let emulated = self.keys.remove(&key)?;
        let holders = self.emulated.get_mut(&emulated)?;
        *holders -= 1;
        if *holders > 0 {
            // another source key still holds the emulated key down
            return None;
        }
        self.emulated.remove(&emulated);
        Some(Event::Keyboard(KeyboardEvent::Key {
            time,
            key: emulated,
            state: 0,
        }))
    }

    /// A new session with the peer begins: nothing flushed earlier can still be
    /// waiting for its release (it may have been lost).
    pub(crate) fn new_session(&mut self) {
        self.flushed_keys.clear();
        self.flushed_buttons.clear();
    }

    /// Releases for everything currently emulated as held (keys, then
    /// buttons), and forget about it. Does not include the modifier mask reset;
    /// see [`crate::InputEmulation::release_keys`].
    ///
    /// The physical keys and buttons stay remembered as flushed until they are
    /// physically released.
    pub(crate) fn release_all(&mut self) -> Vec<Event> {
        self.flushed_keys.extend(self.keys.keys());
        self.flushed_buttons.extend(self.buttons.iter());
        self.keys.clear();
        let keys = std::mem::take(&mut self.emulated)
            .into_keys()
            .map(|key| {
                log::warn!("releasing {} that was still held", kind(key));
                Event::Keyboard(KeyboardEvent::Key {
                    time: 0,
                    key,
                    state: 0,
                })
            })
            .collect::<Vec<_>>();
        let buttons = std::mem::take(&mut self.buttons).into_iter().map(|button| {
            log::warn!("releasing stuck button: {button:#x}");
            Event::Pointer(PointerEvent::Button {
                time: 0,
                button,
                state: 0,
            })
        });
        keys.into_iter().chain(buttons).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Modifier::*;
    use input_event::{BTN_LEFT, BTN_RIGHT};

    const A: u32 = Linux::KeyA as u32;
    const LCTRL: u32 = Linux::KeyLeftCtrl as u32;
    const RCTRL: u32 = Linux::KeyRightCtrl as u32;
    const LSHIFT: u32 = Linux::KeyLeftShift as u32;
    const LALT: u32 = Linux::KeyLeftAlt as u32;
    const RALT: u32 = Linux::KeyRightAlt as u32;
    const LMETA: u32 = Linux::KeyLeftMeta as u32;
    const RMETA: u32 = Linux::KeyRightMeta as u32;

    #[test]
    fn the_log_does_not_say_what_is_typed() {
        assert_eq!(kind(RMETA), "a meta key");
        assert_eq!(kind(Linux::KeyPageDown as u32), "an arrow or page key");
        assert_eq!(kind(Linux::KeyScrollLock as u32), "the scroll lock key");
        for typed in [A, Linux::KeySpace as u32, Linux::KeyKp2 as u32] {
            assert_eq!(kind(typed), "a key");
        }
    }

    fn key(key: u32, state: u8) -> Event {
        Event::Keyboard(KeyboardEvent::Key {
            time: 7,
            key,
            state,
        })
    }

    fn mods(depressed: u32, latched: u32, locked: u32) -> Event {
        Event::Keyboard(KeyboardEvent::Modifiers {
            depressed,
            latched,
            locked,
            group: 3,
        })
    }

    fn button(button: u32, state: u32) -> Event {
        Event::Pointer(PointerEvent::Button {
            time: 7,
            button,
            state,
        })
    }

    fn axis(axis: u8, value: f64) -> Event {
        Event::Pointer(PointerEvent::Axis {
            time: 7,
            axis,
            value,
        })
    }

    fn axis120(axis: u8, value: i32) -> Event {
        Event::Pointer(PointerEvent::AxisDiscrete120 { axis, value })
    }

    fn transform(settings: PeerSettings) -> PeerTransform {
        let mut t = PeerTransform::default();
        assert!(t.set_settings(settings).is_empty());
        t
    }

    fn remap(pairs: &[(Modifier, Modifier)]) -> PeerTransform {
        transform(PeerSettings::new(pairs.iter().copied(), false, false))
    }

    #[test]
    fn default_settings_change_nothing() {
        let mut t = PeerTransform::default();
        assert!(t.settings().is_identity());
        for e in [
            key(LMETA, 1),
            key(A, 1),
            key(A, 0),
            key(LMETA, 0),
            mods(1 << 6, 0, 0),
            button(BTN_LEFT, 1),
            button(BTN_LEFT, 0),
            axis(0, 1.5),
            axis120(1, 120),
            Event::Pointer(PointerEvent::Motion {
                time: 1,
                dx: 1.0,
                dy: 2.0,
            }),
        ] {
            assert_eq!(t.transform(e), Some(e));
        }
    }

    #[test]
    fn identity_entries_do_not_count_as_a_change() {
        assert_eq!(
            PeerSettings::new([(Ctrl, Ctrl)], false, false),
            PeerSettings::default()
        );
        assert!(PeerSettings::new([(Ctrl, Ctrl)], false, false).is_identity());
    }

    #[test]
    fn single_remap_meta_to_ctrl() {
        let mut t = remap(&[(Meta, Ctrl)]);
        assert_eq!(t.transform(key(LMETA, 1)), Some(key(LCTRL, 1)));
        assert_eq!(t.transform(key(A, 1)), Some(key(A, 1)));
        assert_eq!(t.transform(key(A, 0)), Some(key(A, 0)));
        assert_eq!(t.transform(key(LMETA, 0)), Some(key(LCTRL, 0)));
        // unmapped modifiers are untouched
        assert_eq!(t.transform(key(LALT, 1)), Some(key(LALT, 1)));
        assert_eq!(t.transform(key(LSHIFT, 1)), Some(key(LSHIFT, 1)));
    }

    #[test]
    fn swap_meta_and_ctrl() {
        let mut t = remap(&[(Meta, Ctrl), (Ctrl, Meta)]);
        assert_eq!(t.transform(key(LMETA, 1)), Some(key(LCTRL, 1)));
        assert_eq!(t.transform(key(LCTRL, 1)), Some(key(LMETA, 1)));
        assert_eq!(t.transform(key(LMETA, 0)), Some(key(LCTRL, 0)));
        assert_eq!(t.transform(key(LCTRL, 0)), Some(key(LMETA, 0)));
    }

    #[test]
    fn left_maps_to_left_and_right_to_right() {
        let mut t = remap(&[(Meta, Ctrl), (Alt, Meta)]);
        assert_eq!(t.transform(key(LMETA, 1)), Some(key(LCTRL, 1)));
        assert_eq!(t.transform(key(RMETA, 1)), Some(key(RCTRL, 1)));
        assert_eq!(t.transform(key(LALT, 1)), Some(key(LMETA, 1)));
        assert_eq!(t.transform(key(RALT, 1)), Some(key(RMETA, 1)));
    }

    #[test]
    fn release_uses_the_key_that_was_emulated_at_press_time() {
        let mut t = remap(&[(Meta, Ctrl)]);
        assert_eq!(t.transform(key(LMETA, 1)), Some(key(LCTRL, 1)));
        // even if the table were different now, the release matches the press
        t.settings.remap.clear();
        assert_eq!(t.transform(key(LMETA, 0)), Some(key(LCTRL, 0)));
    }

    #[test]
    fn mask_is_remapped_with_the_keys() {
        let t_meta_to_ctrl = |m| {
            remap(&[(Meta, Ctrl)])
                .transform(mods(m, 0, 0))
                .map(|e| match e {
                    Event::Keyboard(KeyboardEvent::Modifiers { depressed, .. }) => depressed,
                    _ => unreachable!(),
                })
                .unwrap()
        };
        assert_eq!(t_meta_to_ctrl(Meta.mask_bit()), Ctrl.mask_bit());
        // the source bit does not survive
        assert_eq!(
            t_meta_to_ctrl(Meta.mask_bit() | Shift.mask_bit()),
            Ctrl.mask_bit() | Shift.mask_bit()
        );
        // many-to-one merges
        assert_eq!(
            t_meta_to_ctrl(Meta.mask_bit() | Ctrl.mask_bit()),
            Ctrl.mask_bit()
        );
        // caps lock bit is not a modifier family and passes through
        assert_eq!(t_meta_to_ctrl(1 << 1), 1 << 1);
    }

    #[test]
    fn mask_swap_keeps_both_bits_and_remaps_all_three_masks() {
        let mut t = remap(&[(Meta, Ctrl), (Ctrl, Meta)]);
        assert_eq!(
            t.transform(mods(Meta.mask_bit(), Ctrl.mask_bit(), Shift.mask_bit())),
            Some(mods(Ctrl.mask_bit(), Meta.mask_bit(), Shift.mask_bit()))
        );
        assert_eq!(
            t.transform(mods(Meta.mask_bit() | Ctrl.mask_bit(), 0, 0)),
            Some(mods(Meta.mask_bit() | Ctrl.mask_bit(), 0, 0))
        );
    }

    #[test]
    fn mask_mappings_do_not_chain() {
        // meta => ctrl and ctrl => alt apply simultaneously
        let mut t = remap(&[(Meta, Ctrl), (Ctrl, Alt)]);
        assert_eq!(
            t.transform(mods(Meta.mask_bit() | Ctrl.mask_bit(), 0, 0)),
            Some(mods(Ctrl.mask_bit() | Alt.mask_bit(), 0, 0))
        );
    }

    #[test]
    fn many_to_one_releases_only_after_the_last_source_is_released() {
        // Cmd => Ctrl while Ctrl itself is unchanged
        let mut t = remap(&[(Meta, Ctrl)]);
        assert_eq!(t.transform(key(LCTRL, 1)), Some(key(LCTRL, 1)));
        // the second source for an already-held key is not pressed again
        assert_eq!(t.transform(key(LMETA, 1)), None);
        assert_eq!(t.transform(key(LMETA, 0)), None);
        assert_eq!(t.transform(key(LCTRL, 0)), Some(key(LCTRL, 0)));

        // in the other order
        assert_eq!(t.transform(key(LMETA, 1)), Some(key(LCTRL, 1)));
        assert_eq!(t.transform(key(LCTRL, 1)), None);
        assert_eq!(t.transform(key(LMETA, 0)), None);
        assert_eq!(t.transform(key(LCTRL, 0)), Some(key(LCTRL, 0)));
        assert!(!t.has_pressed_keys());
    }

    #[test]
    fn double_press_and_unseen_release_of_keys_are_dropped() {
        let mut t = remap(&[]);
        assert_eq!(t.transform(key(A, 1)), Some(key(A, 1)));
        assert_eq!(t.transform(key(A, 1)), None);
        assert_eq!(t.transform(key(A, 0)), Some(key(A, 0)));
        assert_eq!(t.transform(key(A, 0)), None);
    }

    #[test]
    fn release_all_releases_the_emulated_keys_not_the_source_keys() {
        let mut t = remap(&[(Meta, Ctrl), (Alt, Shift)]);
        t.transform(key(LMETA, 1));
        t.transform(key(LALT, 1));
        t.transform(key(A, 1));
        let mut released = t.release_all();
        released.sort_by_key(|e| e.to_string());
        let mut expected = vec![key_release(LCTRL), key_release(LSHIFT), key_release(A)];
        expected.sort_by_key(|e| e.to_string());
        assert_eq!(released, expected);
        assert!(!t.has_pressed_keys());
        // nothing left
        assert!(t.release_all().is_empty());
        // and a late physical release is swallowed
        assert_eq!(t.transform(key(LMETA, 0)), None);
    }

    #[test]
    fn many_to_one_release_all_releases_the_emulated_key_once() {
        let mut t = remap(&[(Meta, Ctrl)]);
        t.transform(key(LCTRL, 1));
        t.transform(key(LMETA, 1));
        assert_eq!(t.release_all(), vec![key_release(LCTRL)]);
    }

    fn key_release(key: u32) -> Event {
        Event::Keyboard(KeyboardEvent::Key {
            time: 0,
            key,
            state: 0,
        })
    }

    fn button_release(b: u32) -> Event {
        Event::Pointer(PointerEvent::Button {
            time: 0,
            button: b,
            state: 0,
        })
    }

    #[test]
    fn settings_change_releases_held_input_then_applies() {
        let mut t = remap(&[(Meta, Ctrl)]);
        t.transform(key(LMETA, 1));
        t.transform(button(BTN_LEFT, 1));
        let releases = t.set_settings(PeerSettings::new([(Meta, Alt)], false, false));
        assert_eq!(releases, vec![key_release(LCTRL), button_release(BTN_LEFT)]);
        // old held state is gone; the key is still physically down, so its
        // repeat is not a press and its release is not forwarded
        assert_eq!(t.transform(key(LMETA, 1)), None);
        assert_eq!(t.transform(key(LMETA, 0)), None);
        // new settings are active
        assert_eq!(t.transform(key(LMETA, 1)), Some(key(LALT, 1)));
        assert_eq!(t.transform(key(LMETA, 0)), Some(key(LALT, 0)));
    }

    #[test]
    fn unchanged_settings_do_not_release_anything() {
        let mut t = remap(&[(Meta, Ctrl)]);
        t.transform(key(LMETA, 1));
        t.transform(button(BTN_LEFT, 1));
        let same = PeerSettings::new([(Meta, Ctrl), (Alt, Alt)], false, false);
        assert!(t.set_settings(same).is_empty());
        assert_eq!(t.transform(key(LMETA, 0)), Some(key(LCTRL, 0)));
    }

    #[test]
    fn scroll_inversion_is_per_axis_and_per_event_type() {
        let mut v = transform(PeerSettings::new([], true, false));
        assert_eq!(v.transform(axis(0, 1.5)), Some(axis(0, -1.5)));
        assert_eq!(v.transform(axis120(0, 120)), Some(axis120(0, -120)));
        assert_eq!(v.transform(axis(1, 1.5)), Some(axis(1, 1.5)));
        assert_eq!(v.transform(axis120(1, 120)), Some(axis120(1, 120)));

        let mut h = transform(PeerSettings::new([], false, true));
        assert_eq!(h.transform(axis(1, 1.5)), Some(axis(1, -1.5)));
        assert_eq!(h.transform(axis120(1, -240)), Some(axis120(1, 240)));
        assert_eq!(h.transform(axis(0, 1.5)), Some(axis(0, 1.5)));
        assert_eq!(h.transform(axis120(0, 120)), Some(axis120(0, 120)));

        let mut both = transform(PeerSettings::new([], true, true));
        assert_eq!(both.transform(axis(0, 2.0)), Some(axis(0, -2.0)));
        assert_eq!(both.transform(axis120(1, 120)), Some(axis120(1, -120)));
        // unknown axes are left alone
        assert_eq!(both.transform(axis(7, 2.0)), Some(axis(7, 2.0)));
    }

    #[test]
    fn scroll_speed_scales_both_kinds_and_keeps_fractions() {
        let mut t = transform(PeerSettings::new([], true, false).with_scroll_speed(1.5));
        assert_eq!(t.transform(axis(0, 3.0)), Some(axis(0, -4.5)));
        assert_eq!(t.transform(axis(1, 3.0)), Some(axis(1, 4.5)));
        assert_eq!(t.transform(axis120(1, 120)), Some(axis120(1, 180)));

        let mut slow = transform(PeerSettings::default().with_scroll_speed(0.5));
        assert_eq!(slow.transform(axis120(0, 1)), None);
        assert_eq!(slow.transform(axis120(0, 1)), Some(axis120(0, 1)));
        assert!(!PeerSettings::default().with_scroll_speed(0.5).is_identity());
        assert!(PeerSettings::default().with_scroll_speed(1.).is_identity());
    }

    #[test]
    fn touchpad_scroll_off_turns_distances_into_wheel_events() {
        let mut t = transform(PeerSettings::default().with_touchpad_scroll(false));
        // 1.2 wheel units per point, the fractions are carried
        assert_eq!(t.transform(axis(0, 5.)), Some(axis120(0, 6)));
        assert_eq!(t.transform(axis(0, 1.)), Some(axis120(0, 1)));
        assert_eq!(t.transform(axis(0, 1.)), Some(axis120(0, 1)));
        assert_eq!(t.transform(axis(0, 0.25)), None);
        assert_eq!(t.transform(axis(0, 0.25)), Some(axis120(0, 1)));
        assert_eq!(t.transform(axis(1, -10.)), Some(axis120(1, -12)));
        // wheel events and everything else are as before, unknown axes are left alone
        assert_eq!(t.transform(axis120(0, 120)), Some(axis120(0, 120)));
        assert_eq!(t.transform(axis(7, 2.)), Some(axis(7, 2.)));
        // the default is the touchpad: distances are passed on
        let mut on = transform(PeerSettings::default());
        assert_eq!(on.transform(axis(0, 5.)), Some(axis(0, 5.)));
        assert!(
            PeerSettings::default()
                .with_touchpad_scroll(true)
                .is_identity()
        );
        assert!(
            !PeerSettings::default()
                .with_touchpad_scroll(false)
                .is_identity()
        );
    }

    #[test]
    fn touchpad_scroll_off_keeps_scroll_speed_and_inversion() {
        let settings = PeerSettings::new([], true, false)
            .with_scroll_speed(2.)
            .with_touchpad_scroll(false);
        let mut t = transform(settings);
        // inverted vertically and twice as fast: 5 points are -12 units
        assert_eq!(t.transform(axis(0, 5.)), Some(axis120(0, -12)));
        assert_eq!(t.transform(axis(1, 5.)), Some(axis120(1, 12)));
        // slow scrolling adds up
        let slow = PeerSettings::default()
            .with_scroll_speed(0.5)
            .with_touchpad_scroll(false);
        let mut t = transform(slow);
        let total: i32 = (0..100)
            .filter_map(|_| match t.transform(axis(0, 1.)) {
                Some(Event::Pointer(PointerEvent::AxisDiscrete120 { value, .. })) => Some(value),
                _ => None,
            })
            .sum();
        assert_eq!(total, 60);
    }

    #[test]
    fn changing_touchpad_scroll_releases_held_input() {
        let mut t = PeerTransform::default();
        t.transform(button(BTN_LEFT, 1));
        let releases = t.set_settings(PeerSettings::default().with_touchpad_scroll(false));
        assert_eq!(releases, vec![button_release(BTN_LEFT)]);
    }

    #[test]
    fn modifier_keys_are_all_of_them() {
        let keys = Modifier::all_keys();
        for key in [LCTRL, RCTRL, LSHIFT, LALT, RALT, LMETA, RMETA] {
            assert!(keys.contains(&key), "{key}");
        }
        assert!(!keys.contains(&A));
        assert!(!keys.contains(&0));
    }

    #[test]
    fn scroll_settings_do_not_touch_other_pointer_events() {
        let mut t = transform(PeerSettings::new([], true, true).with_scroll_speed(2.));
        let motion = Event::Pointer(PointerEvent::Motion {
            time: 1,
            dx: 3.0,
            dy: -2.0,
        });
        assert_eq!(t.transform(motion), Some(motion));
    }

    #[test]
    fn pointer_speed_scales_motion_and_nothing_else() {
        let motion = |dx, dy| Event::Pointer(PointerEvent::Motion { time: 1, dx, dy });
        let mut t = transform(
            PeerSettings::new([], true, true)
                .with_scroll_speed(2.)
                .with_pointer_speed(1.5),
        );
        assert_eq!(t.transform(motion(2., -4.)), Some(motion(3., -6.)));
        assert_eq!(t.transform(motion(0.5, 0.)), Some(motion(0.75, 0.)));
        // scrolling and buttons are not affected by it
        let mut only = transform(PeerSettings::default().with_pointer_speed(3.));
        assert_eq!(only.transform(axis(0, 1.5)), Some(axis(0, 1.5)));
        assert_eq!(
            only.transform(button(BTN_LEFT, 1)),
            Some(button(BTN_LEFT, 1))
        );
        assert!(
            !PeerSettings::default()
                .with_pointer_speed(1.5)
                .is_identity()
        );
        assert!(PeerSettings::default().with_pointer_speed(1.).is_identity());
    }

    #[test]
    fn a_pointer_speed_change_releases_held_input() {
        let mut t = PeerTransform::default();
        t.transform(button(BTN_LEFT, 1));
        let releases = t.set_settings(PeerSettings::default().with_pointer_speed(2.));
        assert_eq!(releases, vec![button_release(BTN_LEFT)]);
    }

    #[test]
    fn held_buttons_are_tracked_and_released() {
        let mut t = PeerTransform::default();
        assert_eq!(t.transform(button(BTN_LEFT, 1)), Some(button(BTN_LEFT, 1)));
        assert_eq!(
            t.transform(button(BTN_RIGHT, 1)),
            Some(button(BTN_RIGHT, 1))
        );
        // a press of an already-held button is not forwarded again
        assert_eq!(t.transform(button(BTN_LEFT, 1)), None);
        assert_eq!(
            t.release_all(),
            vec![button_release(BTN_LEFT), button_release(BTN_RIGHT)]
        );
        assert!(t.release_all().is_empty());
    }

    #[test]
    fn a_release_for_an_unseen_button_press_is_still_forwarded() {
        let mut t = PeerTransform::default();
        assert_eq!(t.transform(button(BTN_LEFT, 0)), Some(button(BTN_LEFT, 0)));
        // a normal press / release cycle afterwards works
        assert_eq!(t.transform(button(BTN_LEFT, 1)), Some(button(BTN_LEFT, 1)));
        assert_eq!(t.transform(button(BTN_LEFT, 0)), Some(button(BTN_LEFT, 0)));
        assert!(t.release_all().is_empty());
    }

    #[test]
    fn a_flushed_key_is_not_pressed_again_by_its_auto_repeat() {
        // Cmd+S held while the settings reload
        let mut t = remap(&[(Meta, Ctrl)]);
        t.transform(key(LMETA, 1));
        t.transform(key(A, 1));
        let releases = t.set_settings(PeerSettings::new([(Meta, Alt)], false, false));
        assert_eq!(releases.len(), 2);
        // the repeats of the still held keys are not fresh presses
        assert_eq!(t.transform(key(A, 1)), None);
        assert_eq!(t.transform(key(A, 1)), None);
        assert_eq!(t.transform(key(LMETA, 1)), None);
        assert!(!t.has_pressed_keys());
        // the physical releases are not forwarded (again) ...
        assert_eq!(t.transform(key(A, 0)), None);
        assert_eq!(t.transform(key(LMETA, 0)), None);
        // ... and afterwards the keys work normally under the new settings
        assert_eq!(t.transform(key(LMETA, 1)), Some(key(LALT, 1)));
        assert_eq!(t.transform(key(A, 1)), Some(key(A, 1)));
    }

    #[test]
    fn a_flushed_button_is_swallowed_until_released_but_other_releases_are_not() {
        let mut t = PeerTransform::default();
        t.transform(button(BTN_LEFT, 1));
        assert_eq!(t.release_all(), vec![button_release(BTN_LEFT)]);
        assert_eq!(t.transform(button(BTN_LEFT, 1)), None);
        assert_eq!(t.transform(button(BTN_LEFT, 0)), None);
        // a release nobody has seen the press of is still forwarded
        assert_eq!(
            t.transform(button(BTN_RIGHT, 0)),
            Some(button(BTN_RIGHT, 0))
        );
        assert_eq!(t.transform(button(BTN_LEFT, 0)), Some(button(BTN_LEFT, 0)));
        // the flushed button is a normal one again
        assert_eq!(t.transform(button(BTN_LEFT, 1)), Some(button(BTN_LEFT, 1)));
    }

    #[test]
    fn a_new_session_forgets_flushed_input_so_a_lost_release_cannot_block_a_key() {
        let mut t = PeerTransform::default();
        t.transform(key(A, 1));
        t.release_all();
        assert_eq!(t.transform(key(A, 1)), None);
        // the release of A was lost; the peer starts over
        t.new_session();
        assert_eq!(t.transform(key(A, 1)), Some(key(A, 1)));
    }
}

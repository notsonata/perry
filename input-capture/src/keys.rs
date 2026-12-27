//! Which keys are down, so that every release goes where the press went (Perry).
//!
//! A release that never arrives leaves the key held on the peer, which then repeats it: an arrow
//! or Page Down scrolls until the end of the visit. The release of a key does not always look
//! like its press: another program may send it without the scan code, or with another one. The
//! virtual key is the same then.
//!
//! Pure, so that it is tested on every system.

use std::collections::{HashMap, HashSet};

#[derive(Debug, Default)]
pub(crate) struct Keys {
    /// what is down on the peer (evdev code), and the virtual key that did it
    sent: HashMap<u32, u32>,
    /// the virtual keys whose press this system got
    local: HashSet<u32>,
}

/// Where the release of a key goes.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Release {
    /// the keys (evdev codes) to release on the peer
    pub(crate) peer: Vec<u32>,
    /// this system got the press, and needs the release as well
    pub(crate) local: bool,
    /// the release did not look like the press
    pub(crate) differs: bool,
}

impl Keys {
    /// The virtual key `vk` went down and this system gets it.
    pub(crate) fn pressed_here(&mut self, vk: u32) {
        self.local.insert(vk);
    }

    /// The virtual key `vk` went down and the peer gets it as `key`.
    pub(crate) fn pressed_there(&mut self, vk: u32, key: u32) {
        self.sent.insert(key, vk);
    }

    /// The virtual key `vk` went up, which would be `key` if that is known.
    pub(crate) fn released(&mut self, vk: u32, key: Option<u32>) -> Release {
        let local = self.local.remove(&vk);
        // First what it says it is: two keys can be the same virtual key (both Enter keys), and
        // one key two of them (the number pad, with and without Num Lock).
        if let Some(key) = key.filter(|key| self.sent.remove(key).is_some()) {
            return Release {
                peer: vec![key],
                local,
                differs: false,
            };
        }
        let mut peer: Vec<u32> = Vec::new();
        self.sent.retain(|&key, by| {
            let other = *by != vk;
            if !other {
                peer.push(key);
            }
            other
        });
        let differs = !peer.is_empty();
        if !differs {
            // nothing known about it: the peer ignores what it does not hold
            peer.extend(key);
        }
        Release {
            peer,
            local,
            differs,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VK_RETURN: u32 = 0x0D;
    const VK_NEXT: u32 = 0x22;
    const VK_DOWN: u32 = 0x28;
    const VK_NUMPAD2: u32 = 0x62;
    const ENTER: u32 = 28;
    const KP_2: u32 = 80;
    const KP_ENTER: u32 = 96;
    const PAGE_DOWN: u32 = 109;

    fn there(peer: &[u32], differs: bool) -> Release {
        Release {
            peer: peer.to_vec(),
            local: false,
            differs,
        }
    }

    #[test]
    fn a_release_that_looks_different_still_releases_the_key() {
        let mut keys = Keys::default();
        for looks_like in [None, Some(KP_2)] {
            keys.pressed_there(VK_NEXT, PAGE_DOWN);
            keys.pressed_there(VK_NEXT, PAGE_DOWN);
            let release = keys.released(VK_NEXT, looks_like);
            assert_eq!(release, there(&[PAGE_DOWN], true));
            // only once
            assert_eq!(keys.released(VK_NEXT, None), there(&[], false));
        }
    }

    #[test]
    fn keys_that_share_a_virtual_key_are_told_apart() {
        let mut keys = Keys::default();
        keys.pressed_there(VK_RETURN, ENTER);
        keys.pressed_there(VK_RETURN, KP_ENTER);
        let release = keys.released(VK_RETURN, Some(KP_ENTER));
        assert_eq!(release, there(&[KP_ENTER], false));
        let release = keys.released(VK_RETURN, Some(ENTER));
        assert_eq!(release, there(&[ENTER], false));
        // Num Lock changed while the key was down
        keys.pressed_there(VK_NUMPAD2, KP_2);
        let release = keys.released(VK_DOWN, Some(KP_2));
        assert_eq!(release, there(&[KP_2], false));
    }

    #[test]
    fn a_key_that_went_down_here_goes_up_here() {
        let mut keys = Keys::default();
        keys.pressed_here(VK_NEXT);
        // the pointer crossed, and the key repeats there
        keys.pressed_there(VK_NEXT, PAGE_DOWN);
        let release = keys.released(VK_NEXT, Some(PAGE_DOWN));
        assert!(release.local);
        assert_eq!(release.peer, [PAGE_DOWN]);
        assert!(!keys.released(VK_NEXT, Some(PAGE_DOWN)).local);
    }
}

//! Privacy (TCC) checks, prompts and polling, ported from
//! `lan-mouse-gtk/src/macos_privacy.rs` without glib.
//!
//! Upstream notes that on macOS 13+ the Accessibility grant usually confers the
//! Input Monitoring and Post Event privileges as well, so Accessibility is what
//! the user is asked for first.

use std::{ffi::c_void, process::Command, thread, time::Duration};

use objc2_core_foundation::{CFBoolean, CFDictionary, CFString};
use perry_tray::permissions::Permissions;

/// how often the grants are checked
pub const POLL: Duration = Duration::from_secs(2);

// `Boolean` is `unsigned char`, which Rust's `bool` may not stand in for
#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    static kAXTrustedCheckOptionPrompt: &'static CFString;
    safe fn AXIsProcessTrusted() -> u8;
    fn AXIsProcessTrustedWithOptions(options: &CFDictionary<CFString, CFBoolean>) -> u8;
}

type TapCallback = extern "C" fn(*const c_void, u32, *const c_void, *const c_void) -> *const c_void;

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    safe fn CGPreflightListenEventAccess() -> bool;
    safe fn CGRequestListenEventAccess() -> bool;
    safe fn CGPreflightPostEventAccess() -> bool;
    safe fn CGRequestPostEventAccess() -> bool;
    fn CGEventTapCreate(
        tap: u32,
        place: u32,
        options: u32,
        events_of_interest: u64,
        callback: TapCallback,
        user_info: *const c_void,
    ) -> *const c_void;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: *const c_void);
}

fn accessibility_granted() -> bool {
    AXIsProcessTrusted() != 0
}

pub fn current() -> Permissions {
    Permissions {
        accessibility: accessibility_granted(),
        input_monitoring: CGPreflightListenEventAccess(),
        post_event: CGPreflightPostEventAccess(),
    }
}

/// Run `request` on a thread of its own: a request or prompt can take as long
/// as the system likes, and nothing may wait for it.
fn in_background(request: impl FnOnce() + Send + 'static) {
    let spawned = thread::Builder::new()
        .name("permission-request".into())
        .spawn(request);
    if let Err(e) = spawned {
        log::warn!("cannot ask for permissions: {e}");
    }
}

/// At startup: ask for Accessibility if it is missing, else make sure the app
/// is known for the other two. Returns at once.
pub fn initial_prompts() {
    in_background(prompt_or_register);
}

fn prompt_or_register() {
    if accessibility_granted() {
        register();
    } else {
        // Only this prompt: registering the others now can put a second
        // Accessibility dialog on top of it.
        log::info!("asking for Accessibility");
        let prompt = CFBoolean::new(true);
        // SAFETY: a constant string exported by the framework
        let key = unsafe { kAXTrustedCheckOptionPrompt };
        let options = CFDictionary::from_slices(&[key], &[prompt]);
        // SAFETY: the dictionary holds CF types and outlives the call
        unsafe { AXIsProcessTrustedWithOptions(&options) };
    }
}

/// List the app for Input Monitoring and Post Event. Needs Accessibility.
fn register() {
    log::info!("registering for Input Monitoring and Post Event access");
    let listen = CGRequestListenEventAccess();
    // The request alone often does not add the app to the Input Monitoring
    // pane; attempting a tap does. It is a listen-only (1) session (1) tap for
    // key downs which is never added to a run loop and is released right away.
    // SAFETY: the callback has the signature of a `CGEventTapCallBack`
    let tap = unsafe { CGEventTapCreate(1, 0, 1, 1 << 10, pass_through, std::ptr::null()) };
    if !tap.is_null() {
        // SAFETY: we own the reference returned by `CGEventTapCreate`
        unsafe { CFRelease(tap) };
    }
    let post = CGRequestPostEventAccess();
    log::debug!("listen access: {listen}, post access: {post}");
}

extern "C" fn pass_through(
    _proxy: *const c_void,
    _type: u32,
    event: *const c_void,
    _user_info: *const c_void,
) -> *const c_void {
    event
}

/// Poll on a helper thread and call `changed` with the previous and the new
/// grants whenever they differ, starting from `last`, until it returns `false`.
/// Nothing that can block belongs on this thread: it has to react to a revoke
/// quickly.
pub fn watch(
    last: Permissions,
    changed: impl Fn(Permissions, Permissions) -> bool + Send + 'static,
) -> std::io::Result<()> {
    thread::Builder::new()
        .name("permissions".into())
        .spawn(move || {
            let sample = || {
                thread::sleep(POLL);
                current()
            };
            follow(last, sample, register, changed);
        })?;
    Ok(())
}

/// Report every change seen by `sample`, in order. A new Accessibility grant
/// also starts `register` in the background; what that grants shows up as a
/// later change.
fn follow(
    mut last: Permissions,
    mut sample: impl FnMut() -> Permissions,
    register: impl FnOnce() + Clone + Send + 'static,
    changed: impl Fn(Permissions, Permissions) -> bool,
) {
    loop {
        let now = sample();
        if now == last {
            continue;
        }
        let before = std::mem::replace(&mut last, now);
        let go_on = changed(before, now);
        log::info!("permissions changed: {now:?}");
        if !go_on {
            return;
        }
        if now.accessibility && !before.accessibility {
            in_background(register.clone());
        }
    }
}

pub fn open_accessibility_settings() {
    open_privacy_pane("Privacy_Accessibility");
}

pub fn open_input_monitoring_settings() {
    open_privacy_pane("Privacy_ListenEvent");
}

/// The name of this pane is not documented, but the Privacy & Security settings of macOS
/// list it. An unknown one would open Privacy & Security itself.
pub fn open_clipboard_settings() {
    open_privacy_pane("Privacy_Pasteboard");
}

fn open_privacy_pane(pane: &str) {
    let url = format!("x-apple.systempreferences:com.apple.preference.security?{pane}");
    match Command::new("/usr/bin/open").arg(url).spawn() {
        // reap it, or it stays a zombie
        Ok(mut child) => {
            thread::spawn(move || child.wait());
        }
        Err(e) => log::warn!("cannot open System Settings: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex, mpsc};

    use super::*;

    const fn permissions(granted: bool) -> Permissions {
        Permissions {
            accessibility: granted,
            input_monitoring: granted,
            post_event: granted,
        }
    }

    #[test]
    fn a_slow_registration_delays_no_change() {
        let (started_tx, started) = mpsc::channel();
        let (finish, blocked) = mpsc::channel::<()>();
        let blocked = Arc::new(Mutex::new(blocked));
        let (done_tx, done) = mpsc::channel();
        // hangs until the test lets go of it
        let register = move || {
            started_tx.send(()).unwrap();
            let _ = blocked.lock().unwrap().recv();
            done_tx.send(()).unwrap();
        };
        let (seen_tx, seen) = mpsc::channel();
        thread::spawn(move || {
            let mut samples = [true, true, false].into_iter();
            let sample = move || {
                let granted = samples.next().expect("stopped after the revoke");
                // revoke only once the registration is under way
                if !granted {
                    started.recv_timeout(Duration::from_secs(10)).unwrap();
                }
                permissions(granted)
            };
            follow(permissions(false), sample, register, |before, now| {
                seen_tx.send((before, now)).unwrap();
                now.accessibility
            });
        });

        let next = || seen.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(next(), (permissions(false), permissions(true)));
        assert_eq!(next(), (permissions(true), permissions(false)));
        assert!(done.try_recv().is_err(), "still registering");
        drop(finish);
        done.recv_timeout(Duration::from_secs(10)).unwrap();
    }
}

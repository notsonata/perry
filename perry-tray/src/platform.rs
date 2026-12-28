//! The few things that need per-OS code: opening files, bringing the app to the
//! front, termination signals, the native dialog, open-menu detection and the
//! hooks into [`crate::macos`].

#[cfg(target_os = "macos")]
use std::sync::atomic::{AtomicBool, Ordering};
use std::{path::Path, process::Command, thread};

use perry_tray::{
    control::{Driver, VirtualCamera},
    state::two_lines,
};

#[cfg(target_os = "macos")]
use rfd::{AsyncMessageDialog, MessageButtons, MessageDialogResult, MessageLevel};

/// open a text file (the config) with the default handler
pub fn open_text_file(path: &Path, on_error: impl FnOnce(String) + Send + 'static) {
    #[cfg(target_os = "macos")]
    let command = {
        // `-t`: the default text editor, as nothing may claim `.toml`
        let mut command = Command::new("/usr/bin/open");
        command.arg("-t").arg(path);
        command
    };
    #[cfg(windows)]
    let command = explorer(path);
    open(command, path, on_error);
}

pub fn open_folder(path: &Path, on_error: impl FnOnce(String) + Send + 'static) {
    #[cfg(target_os = "macos")]
    let command = {
        let mut command = Command::new("/usr/bin/open");
        command.arg(path);
        command
    };
    #[cfg(windows)]
    let command = explorer(path);
    open(command, path, on_error);
}

#[cfg(windows)]
fn explorer(path: &Path) -> Command {
    let mut command = Command::new("explorer.exe");
    command.arg(path);
    command
}

fn open(mut command: Command, path: &Path, on_error: impl FnOnce(String) + Send + 'static) {
    let exists = path.exists();
    let path = path.display().to_string();
    if !exists {
        return on_error(format!("{path} does not exist"));
    }
    thread::spawn(move || match command.status() {
        // explorer.exe reports failure even when it succeeds
        Ok(status) if status.success() || cfg!(windows) => {}
        Ok(status) => on_error(format!("could not open {path}: {status}")),
        Err(e) => on_error(format!("could not open {path}: {e}")),
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Allow,
    /// "Ignore", or the dialog was closed or could not be shown
    Ignore,
}

fn approval_title(name: &str) -> String {
    format!("Allow “{name}”?")
}

fn approval_text(fingerprint: &str) -> String {
    format!(
        "This device wants to connect. Its security code is:\n\n{}\n\n\
         Allow it only if this is your device: open Perry’s settings there and compare the code \
         shown under Devices. Any device can have this name, but not this code.\n\n\
         An allowed device can control this computer, and can receive what you type here and \
         text you copy here.",
        two_lines(fingerprint)
    )
}

/// Ask whether to authorize a fingerprint. Returns immediately; `done` is
/// called from another thread, so the menu stays usable meanwhile.
///
/// Return and Escape must never allow.
#[cfg(target_os = "macos")]
pub fn ask_approval(name: &str, fingerprint: &str, done: impl FnOnce(Decision) + Send + 'static) {
    activate_app();

    // The first button is the default (Return). The second is the slot system
    // alerts use for cancelling, so "Allow" goes third.
    let buttons = MessageButtons::YesNoCancelCustom(
        "Ignore".to_owned(),
        "Cancel".to_owned(),
        ALLOW.to_owned(),
    );
    let dialog = AsyncMessageDialog::new()
        .set_level(MessageLevel::Warning)
        .set_title(approval_title(name))
        .set_description(approval_text(fingerprint))
        .set_buttons(buttons)
        .show();

    thread::spawn(move || done(alert_decision(&pollster::block_on(dialog))));
}

#[cfg(target_os = "macos")]
const ALLOW: &str = "Allow";

/// only the "Allow" button allows
#[cfg(target_os = "macos")]
fn alert_decision(result: &MessageDialogResult) -> Decision {
    match result {
        MessageDialogResult::Custom(button) if button == ALLOW => Decision::Allow,
        _ => Decision::Ignore,
    }
}

/// `rfd` cannot choose the default button, and its Yes/No box defaults to
/// "Yes", so the message box is shown directly.
#[cfg(windows)]
pub fn ask_approval(name: &str, fingerprint: &str, done: impl FnOnce(Decision) + Send + 'static) {
    let text = format!(
        "{}\n\nYes = allow this device.\nNo or Cancel = ignore it.",
        approval_text(fingerprint)
    );
    ask_confirmation(&approval_title(name), &text, done);
}

/// Ask whether to go on; only "Yes" does. Returns immediately; `done` is called
/// from another thread.
///
/// "No" is the default button, and Escape and the close box mean "No" as well
/// (they give `IDCANCEL`, which a plain Yes/No box has none of).
#[cfg(windows)]
pub fn ask_confirmation(title: &str, text: &str, done: impl FnOnce(Decision) + Send + 'static) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        IDYES as SYSTEM_IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_SETFOREGROUND, MB_TOPMOST,
        MB_YESNOCANCEL, MessageBoxW,
    };
    const _: () = assert!(IDYES == SYSTEM_IDYES);

    let text = wide(text);
    let title = wide(title);
    thread::spawn(move || {
        let style = MB_YESNOCANCEL | MB_DEFBUTTON2 | MB_ICONWARNING | MB_SETFOREGROUND | MB_TOPMOST;
        // SAFETY: both strings are NUL terminated and outlive the call
        let result =
            unsafe { MessageBoxW(std::ptr::null_mut(), text.as_ptr(), title.as_ptr(), style) };
        done(message_box_decision(result));
    });
}

/// `IDYES` from winuser.h
#[cfg(any(windows, test))]
const IDYES: i32 = 6;

/// only "Yes" allows; "No", "Cancel" and failure (0) ignore
#[cfg(any(windows, test))]
fn message_box_decision(result: i32) -> Decision {
    if result == IDYES {
        Decision::Allow
    } else {
        Decision::Ignore
    }
}

/// a NUL terminated UTF-16 string for the Windows API
#[cfg(windows)]
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// Whether replacing the tray menu now would pull it away from under the user.
///
/// On Windows `TrackPopupMenu` shows the `HMENU` itself, which replacing the
/// menu destroys, and `tray-icon` reports neither opening nor closing. The
/// popup is tracked by the calling (main) thread, so ask Windows about that.
#[cfg(windows)]
pub fn menu_open() -> bool {
    use windows_sys::Win32::{
        System::Threading::GetCurrentThreadId,
        UI::WindowsAndMessaging::{
            GUI_INMENUMODE, GUI_POPUPMENUMODE, GUITHREADINFO, GetGUIThreadInfo,
        },
    };

    // SAFETY: plain data, for which all zeroes is valid
    let mut info: GUITHREADINFO = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<GUITHREADINFO>() as u32;
    // SAFETY: `info` is writable and its size is set
    let ok = unsafe { GetGUIThreadInfo(GetCurrentThreadId(), &mut info) } != 0;
    ok && info.flags & (GUI_INMENUMODE | GUI_POPUPMENUMODE) != 0
}

/// `tray-icon` keeps a macOS menu alive while it is shown
#[cfg(target_os = "macos")]
pub fn menu_open() -> bool {
    false
}

/// `opened` is called when the menu of the icon opens.
#[cfg(target_os = "macos")]
pub fn on_menu(opened: impl Fn() + 'static) {
    use objc2_app_kit::{NSMenuDidBeginTrackingNotification, NSMenuDidEndTrackingNotification};
    use objc2_foundation::NSNotificationCenter;

    let center = NSNotificationCenter::defaultCenter();
    let began = block2::RcBlock::new(move |_| {
        MENU_SHOWN.store(true, Ordering::Relaxed);
        opened();
    });
    let ended = block2::RcBlock::new(|_| MENU_SHOWN.store(false, Ordering::Relaxed));
    // SAFETY: Menus are tracked on the main thread, where this is called as well. Nobody ends
    // the observation, so the returned objects are not needed.
    unsafe {
        let began_name = NSMenuDidBeginTrackingNotification;
        center.addObserverForName_object_queue_usingBlock(Some(began_name), None, None, &began);
        let ended_name = NSMenuDidEndTrackingNotification;
        center.addObserverForName_object_queue_usingBlock(Some(ended_name), None, None, &ended);
    }
}

/// `opened` is called when the menu of the icon is about to open.
#[cfg(windows)]
pub fn on_menu(opened: impl Fn() + Send + Sync + 'static) {
    use tray_icon::{MouseButtonState, TrayIconEvent};
    TrayIconEvent::set_event_handler(Some(move |event| {
        let up = MouseButtonState::Up;
        if matches!(event, TrayIconEvent::Click { button_state, .. } if button_state == up) {
            opened();
        }
    }));
}

#[cfg(target_os = "macos")]
static MENU_SHOWN: AtomicBool = AtomicBool::new(false);

/// whether the user is looking at the menu
#[cfg(target_os = "macos")]
pub fn menu_shown() -> bool {
    MENU_SHOWN.load(Ordering::Relaxed)
}

/// whether the user is looking at the menu
#[cfg(windows)]
pub fn menu_shown() -> bool {
    menu_open()
}

/// an accessory app has to activate itself, or its dialog opens behind other
/// windows
#[cfg(target_os = "macos")]
fn activate_app() {
    match objc2::MainThreadMarker::new() {
        Some(mtm) => {
            // `activate()` is cooperative and may be refused
            #[allow(deprecated)]
            objc2_app_kit::NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
        }
        None => log::warn!("cannot activate the app off the main thread"),
    }
}

/// make a freshly created status item appear without waiting for another event
pub fn wake_run_loop() {
    #[cfg(target_os = "macos")]
    if let Some(run_loop) = objc2_core_foundation::CFRunLoop::main() {
        run_loop.wake_up();
    }
}

/// only reachable on macOS, where the menu offers it
pub fn open_accessibility_settings() {
    #[cfg(target_os = "macos")]
    crate::macos::privacy::open_accessibility_settings();
}

/// only reachable on macOS, where the menu offers it
pub fn open_input_monitoring_settings() {
    #[cfg(target_os = "macos")]
    crate::macos::privacy::open_input_monitoring_settings();
}

/// only reachable on macOS, where the menu offers it
pub fn open_clipboard_settings() {
    #[cfg(target_os = "macos")]
    crate::macos::privacy::open_clipboard_settings();
}

/// Whether other devices can connect to the helpers of Perry. Otherwise these only connect to
/// others, which is enough if one of the two can be connected to.
pub fn lets_others_in() -> bool {
    #[cfg(windows)]
    return crate::windows::firewall::lets_others_in();
    #[cfg(not(windows))]
    true
}

/// Only of use if [`lets_others_in`] says no, which is only on Windows. Blocks while the user is
/// asked, whose "No" is not an error.
pub fn open_firewall() -> Result<(), String> {
    #[cfg(windows)]
    return crate::windows::firewall::open();
    #[cfg(not(windows))]
    Ok(())
}

/// whether Perry's own virtual microphone is installed
pub fn virtual_microphone() -> Driver {
    #[cfg(target_os = "macos")]
    return crate::macos::virtual_microphone::state();
    #[cfg(windows)]
    return crate::windows::usb_driver::state();
    #[cfg(not(any(target_os = "macos", windows)))]
    Driver::Unavailable
}

/// Install or remove it. Blocks until it is done.
pub fn change_virtual_microphone(install: bool) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    return crate::macos::virtual_microphone::change(install);
    #[cfg(windows)]
    return crate::windows::usb_driver::change(install);
    #[cfg(not(any(target_os = "macos", windows)))]
    Err(format!("there is none here ({install})"))
}

/// whether programs here can choose the virtual camera
pub fn virtual_camera() -> VirtualCamera {
    crate::media::virtual_camera()
}

/// Install or remove it. Blocks until it is done, or on a Mac until the page is open where the
/// user can do it.
pub fn change_virtual_camera(install: bool) -> Result<(), String> {
    #[cfg(windows)]
    return crate::windows::virtual_camera::change(install);
    #[cfg(target_os = "macos")]
    crate::media::change_virtual_camera(install)
}

/// schedule a new instance for when this one has quit; macOS only
pub fn relaunch() -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    return crate::macos::relaunch::schedule();
    #[cfg(not(target_os = "macos"))]
    Err(std::io::ErrorKind::Unsupported.into())
}

/// call `quit` on SIGINT, SIGTERM and SIGHUP
#[cfg(target_os = "macos")]
pub fn on_termination_signal(quit: impl Fn() + Send + 'static) -> std::io::Result<()> {
    use signal_hook::{
        consts::{SIGHUP, SIGINT, SIGTERM},
        iterator::Signals,
    };

    let mut signals = Signals::new([SIGINT, SIGTERM, SIGHUP])?;
    thread::Builder::new()
        .name("signals".into())
        .spawn(move || {
            for signal in signals.forever() {
                log::info!("received signal {signal}, quitting");
                quit();
            }
        })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_approval_names_what_is_allowed() {
        let text = approval_text("aa:bb:cc:dd");
        for part in [
            "aa:bb\ncc:dd",
            "control this computer",
            "type here",
            "copy here",
        ] {
            assert!(text.contains(part), "{part}");
        }
        assert!(approval_title("DESKTOP-4F7K2").contains("DESKTOP-4F7K2"));
    }

    #[test]
    fn only_yes_allows_in_the_message_box() {
        assert_eq!(message_box_decision(6), Decision::Allow); // IDYES
        // failure, IDOK, IDCANCEL (Escape, close box), IDNO
        for result in [0, 1, 2, 7, -1] {
            assert_eq!(message_box_decision(result), Decision::Ignore, "{result}");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn only_the_allow_button_allows_in_the_alert() {
        let custom = |b: &str| MessageDialogResult::Custom(b.to_owned());
        assert_eq!(alert_decision(&custom("Allow")), Decision::Allow);
        for result in [
            custom("Ignore"),
            custom("Cancel"),
            MessageDialogResult::Cancel,
            MessageDialogResult::Ok,
            MessageDialogResult::Yes,
            MessageDialogResult::No,
        ] {
            assert_eq!(alert_decision(&result), Decision::Ignore, "{result:?}");
        }
    }
}

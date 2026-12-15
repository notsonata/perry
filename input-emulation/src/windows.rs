use super::error::{EmulationError, WindowsEmulationCreationError};
use input_event::{
    BTN_BACK, BTN_FORWARD, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, Event, KeyboardEvent, PointerEvent,
    scancode,
};

use async_trait::async_trait;
use std::ops::BitOrAssign;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::task::AbortHandle;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE,
    MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN,
    MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
    MOUSEEVENTF_WHEEL, MOUSEINPUT,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT_0, KEYEVENTF_EXTENDEDKEY, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, SendInput,
};
use windows::Win32::UI::WindowsAndMessaging::{XBUTTON1, XBUTTON2};

use super::{Emulation, EmulationHandle};
use crate::held_input::{Action, Injector, Outcome};

const DEFAULT_REPEAT_DELAY: Duration = Duration::from_millis(500);
const DEFAULT_REPEAT_INTERVAL: Duration = Duration::from_millis(32);

type WinInjector = Injector<fn(Action) -> Outcome>;
type Shared = Arc<Mutex<WinInjector>>;

fn lock(injector: &Shared) -> MutexGuard<'_, WinInjector> {
    injector.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) struct WindowsEmulation {
    repeat_task: Option<AbortHandle>,
    /// shared with the repeat task; see `held_input` for the refusal handling
    injector: Shared,
}

impl WindowsEmulation {
    pub(crate) fn new() -> Result<Self, WindowsEmulationCreationError> {
        Ok(Self {
            repeat_task: None,
            injector: Arc::new(Mutex::new(Injector::new(send_action))),
        })
    }

    fn submit(&self, action: Action) -> Outcome {
        lock(&self.injector).submit(action)
    }
}

#[async_trait]
impl Emulation for WindowsEmulation {
    async fn consume(&mut self, event: Event, _: EmulationHandle) -> Result<(), EmulationError> {
        // `SendInput` refusals (UIPI, secure desktop) are handled in `Injector`: one attempt
        // per event, refused releases are retried, the log is not flooded. They are not
        // reported as errors because nothing the caller could do would help.
        match event {
            Event::Pointer(pointer_event) => match pointer_event {
                PointerEvent::Motion { time: _, dx, dy } => {
                    self.submit(Action::Motion {
                        dx: dx as i32,
                        dy: dy as i32,
                    });
                }
                PointerEvent::Button {
                    time: _,
                    button,
                    state,
                } => match state {
                    0 | 1 => {
                        self.submit(Action::Button {
                            button,
                            down: state == 1,
                        });
                    }
                    _ => {}
                },
                PointerEvent::Axis {
                    time: _,
                    axis,
                    value,
                } => {
                    self.submit(Action::Scroll {
                        axis,
                        value: value as i32,
                    });
                }
                PointerEvent::AxisDiscrete120 { axis, value } => {
                    self.submit(Action::Scroll { axis, value });
                }
            },
            Event::Keyboard(keyboard_event) => match keyboard_event {
                KeyboardEvent::Key {
                    time: _,
                    key,
                    state,
                } => {
                    // there can only be one repeating key and it's
                    // always the last to be pressed
                    self.kill_repeat_task();
                    let outcome = self.submit(Action::Key {
                        key,
                        down: state != 0,
                    });
                    // only repeat a key the OS actually accepted
                    if state == 1 && outcome == Outcome::Sent {
                        self.spawn_repeat_task(key);
                    }
                }
                KeyboardEvent::Modifiers { .. } => {}
            },
        }
        // FIXME
        Ok(())
    }

    async fn create(&mut self, _handle: EmulationHandle) {}

    async fn destroy(&mut self, _handle: EmulationHandle) {
        // Windows input state is global, not per handle, so this releases everything
        // still held. `InputEmulation::destroy` has normally released the handle's keys
        // already, this covers refused releases and buttons.
        self.release_held();
    }

    async fn terminate(&mut self) {
        self.release_held();
    }
}

impl WindowsEmulation {
    fn release_held(&mut self) {
        self.kill_repeat_task();
        lock(&self.injector).release_all();
    }

    fn spawn_repeat_task(&mut self, key: u32) {
        let injector = Arc::clone(&self.injector);
        let repeat_task = tokio::task::spawn_local(async move {
            tokio::time::sleep(DEFAULT_REPEAT_DELAY).await;
            // ends when the key is released (task aborted), `Injector` says stop
            // (refused by the OS, or key no longer held)
            while lock(&injector).repeat_key(key) {
                tokio::time::sleep(DEFAULT_REPEAT_INTERVAL).await;
            }
        });
        self.repeat_task = Some(repeat_task.abort_handle());
    }

    fn kill_repeat_task(&mut self) {
        if let Some(task) = self.repeat_task.take() {
            task.abort();
        }
    }
}

impl Drop for WindowsEmulation {
    fn drop(&mut self) {
        self.kill_repeat_task();
    }
}

/// Submit one event to the OS with a single `SendInput` call.
///
/// `SendInput` returns the number of events inserted; 0 means it was blocked (UIPI while an
/// elevated window has focus, or the secure desktop). This must never be retried in a loop:
/// it would freeze the daemon for as long as the refusal lasts, including the key releases.
fn send_input(input: INPUT) -> Outcome {
    // SAFETY: `input` is a fully initialized `INPUT` and `cbSize` is its size.
    if unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) } == 0 {
        Outcome::Refused
    } else {
        Outcome::Sent
    }
}

fn send_action(action: Action) -> Outcome {
    let input = match action {
        Action::Motion { dx, dy } => rel_mouse(dx, dy),
        Action::Button { button, down } => mouse_button(button, down),
        Action::Scroll { axis, value } => scroll(axis, value),
        Action::Key { key, down } => key_event(key, down),
    };
    match input {
        Some(input) => send_input(input),
        None => Outcome::Unmapped,
    }
}

fn mouse_input(mi: MOUSEINPUT) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi },
    }
}

fn rel_mouse(dx: i32, dy: i32) -> Option<INPUT> {
    Some(mouse_input(MOUSEINPUT {
        dx,
        dy,
        mouseData: 0,
        dwFlags: MOUSEEVENTF_MOVE,
        time: 0,
        dwExtraInfo: 0,
    }))
}

fn mouse_button(button: u32, down: bool) -> Option<INPUT> {
    let dw_flags = match (down, button) {
        (false, BTN_LEFT) => MOUSEEVENTF_LEFTUP,
        (false, BTN_RIGHT) => MOUSEEVENTF_RIGHTUP,
        (false, BTN_MIDDLE) => MOUSEEVENTF_MIDDLEUP,
        (false, BTN_BACK | BTN_FORWARD) => MOUSEEVENTF_XUP,
        (true, BTN_LEFT) => MOUSEEVENTF_LEFTDOWN,
        (true, BTN_RIGHT) => MOUSEEVENTF_RIGHTDOWN,
        (true, BTN_MIDDLE) => MOUSEEVENTF_MIDDLEDOWN,
        (true, BTN_BACK | BTN_FORWARD) => MOUSEEVENTF_XDOWN,
        _ => return None,
    };
    let mouse_data = match button {
        BTN_BACK => XBUTTON1 as u32,
        BTN_FORWARD => XBUTTON2 as u32,
        _ => 0,
    };
    Some(mouse_input(MOUSEINPUT {
        dx: 0,
        dy: 0, // no movement
        mouseData: mouse_data,
        dwFlags: dw_flags,
        time: 0,
        dwExtraInfo: 0,
    }))
}

fn scroll(axis: u8, value: i32) -> Option<INPUT> {
    // WHEEL is positive up but HWHEEL positive right, like lan-mouse's horizontal axis
    let (event_type, value) = match axis {
        0 => (MOUSEEVENTF_WHEEL, value.saturating_neg()),
        1 => (MOUSEEVENTF_HWHEEL, value),
        _ => return None,
    };
    Some(mouse_input(MOUSEINPUT {
        dx: 0,
        dy: 0,
        mouseData: value as u32,
        dwFlags: event_type,
        time: 0,
        dwExtraInfo: 0,
    }))
}

fn key_event(key: u32, down: bool) -> Option<INPUT> {
    let scancode = linux_keycode_to_windows_scancode(key)?;
    let extended = scancode > 0xff;
    let scancode = scancode & 0xff;
    let mut flags = KEYEVENTF_SCANCODE;
    if extended {
        flags.bitor_assign(KEYEVENTF_EXTENDEDKEY);
    }
    if !down {
        flags.bitor_assign(KEYEVENTF_KEYUP);
    }
    Some(INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: Default::default(),
                wScan: scancode,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    })
}

fn linux_keycode_to_windows_scancode(linux_keycode: u32) -> Option<u16> {
    let linux_scancode = match scancode::Linux::try_from(linux_keycode) {
        Ok(s) => s,
        Err(_) => {
            log::warn!("unknown keycode: {linux_keycode}");
            return None;
        }
    };
    log::trace!("linux code: {linux_scancode:?}");
    let windows_scancode = match scancode::Windows::try_from(linux_scancode) {
        Ok(s) => s,
        Err(_) => {
            log::warn!("failed to translate linux code into windows scancode: {linux_scancode:?}");
            return None;
        }
    };
    log::trace!("windows code: {windows_scancode:?}");
    Some(windows_scancode as u16)
}

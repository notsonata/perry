use super::error::{EmulationError, WindowsEmulationCreationError};
use input_event::{
    BTN_BACK, BTN_FORWARD, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, Event, KeyboardEvent, PointerEvent,
    scancode,
};

use async_trait::async_trait;
use perry_input_helper::protocol::InputEvent;
use std::collections::HashMap;
use std::ops::BitOrAssign;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::task::AbortHandle;
use windows::Win32::Foundation::GetLastError;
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
use crate::held_input::{Action, Injector, Outcome, RETRY_INTERVAL, retry_pending_releases};
use crate::scroll::{Carry, WHEEL_UNITS_PER_POINT};

const DEFAULT_REPEAT_DELAY: Duration = Duration::from_millis(500);
const DEFAULT_REPEAT_INTERVAL: Duration = Duration::from_millis(32);

type WinInjector = Injector<fn(Action) -> Outcome>;
type Shared = Arc<Mutex<WinInjector>>;

fn lock(injector: &Shared) -> MutexGuard<'_, WinInjector> {
    injector.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) struct WindowsEmulation {
    /// the repeating key's task, and the handle that pressed the key
    repeat_task: Option<(EmulationHandle, AbortHandle)>,
    /// retries refused releases while any is pending, see `held_input`
    retry_task: Option<AbortHandle>,
    /// shared with the tasks; see `held_input` for the refusal handling
    injector: Shared,
    /// fractions of wheel units, for each handle that scrolled
    wheel_carry: HashMap<EmulationHandle, Carry>,
}

impl WindowsEmulation {
    pub(crate) fn new() -> Result<Self, WindowsEmulationCreationError> {
        Ok(Self {
            repeat_task: None,
            retry_task: None,
            injector: Arc::new(Mutex::new(Injector::new(send_action))),
            wheel_carry: HashMap::new(),
        })
    }

    fn submit(&mut self, handle: EmulationHandle, action: Action) -> Outcome {
        let outcome = lock(&self.injector).submit(handle, action);
        if outcome == Outcome::Refused {
            self.ensure_retry_task();
        }
        outcome
    }
}

#[async_trait]
impl Emulation for WindowsEmulation {
    async fn consume(
        &mut self,
        event: Event,
        handle: EmulationHandle,
    ) -> Result<(), EmulationError> {
        // `SendInput` refusals (UIPI, secure desktop) are handled in `Injector`: one attempt
        // per event, refused releases are retried, the log is not flooded. They are not
        // reported as errors because nothing the caller could do would help.
        match event {
            Event::Pointer(pointer_event) => match pointer_event {
                PointerEvent::Motion { time: _, dx, dy } => {
                    self.submit(
                        handle,
                        Action::Motion {
                            dx: dx as i32,
                            dy: dy as i32,
                        },
                    );
                }
                PointerEvent::Button {
                    time: _,
                    button,
                    state,
                } => match state {
                    0 | 1 => {
                        self.submit(
                            handle,
                            Action::Button {
                                button,
                                down: state == 1,
                            },
                        );
                    }
                    _ => {}
                },
                PointerEvent::Axis {
                    time: _,
                    axis,
                    value,
                } => {
                    let value = self
                        .wheel_carry
                        .entry(handle)
                        .or_default()
                        .whole(axis, value * WHEEL_UNITS_PER_POINT);
                    if value != 0 {
                        self.submit(handle, Action::Scroll { axis, value });
                    }
                }
                PointerEvent::AxisDiscrete120 { axis, value } => {
                    self.submit(handle, Action::Scroll { axis, value });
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
                    let outcome = self.submit(
                        handle,
                        Action::Key {
                            key,
                            down: state != 0,
                        },
                    );
                    // only repeat a key the OS actually accepted
                    if state == 1 && outcome == Outcome::Sent {
                        self.spawn_repeat_task(handle, key);
                    }
                }
                KeyboardEvent::Modifiers { .. } => {}
            },
        }
        // FIXME
        Ok(())
    }

    async fn create(&mut self, _handle: EmulationHandle) {}

    async fn destroy(&mut self, handle: EmulationHandle) {
        // Windows input state is global, but only what this handle pressed is released:
        // another session of the same peer may hold keys already (reconnect from a new
        // port). `InputEmulation::destroy` has normally released the handle's keys
        // already, this covers refused releases and buttons. A release the OS refuses
        // stays pending and is retried on a timer, also with the handle gone.
        if self.repeat_task.as_ref().is_some_and(|(h, _)| *h == handle) {
            self.kill_repeat_task();
        }
        self.wheel_carry.remove(&handle);
        lock(&self.injector).release_handle(handle);
        self.ensure_retry_task();
    }

    async fn terminate(&mut self) {
        self.kill_repeat_task();
        lock(&self.injector).release_all();
        // nothing will be left to retry on
        self.kill_retry_task();
    }
}

impl WindowsEmulation {
    fn spawn_repeat_task(&mut self, handle: EmulationHandle, key: u32) {
        let injector = Arc::clone(&self.injector);
        let repeat_task = tokio::task::spawn_local(async move {
            tokio::time::sleep(DEFAULT_REPEAT_DELAY).await;
            // ends when the key is released (task aborted), `Injector` says stop
            // (refused by the OS, or key no longer held)
            while lock(&injector).repeat_key(key) {
                tokio::time::sleep(DEFAULT_REPEAT_INTERVAL).await;
            }
        });
        self.repeat_task = Some((handle, repeat_task.abort_handle()));
    }

    fn kill_repeat_task(&mut self) {
        if let Some((_, task)) = self.repeat_task.take() {
            task.abort();
        }
    }

    /// Start the task that retries refused releases, unless it runs or nothing is
    /// pending. The task ends by itself once everything is released.
    fn ensure_retry_task(&mut self) {
        if !lock(&self.injector).has_pending() {
            return;
        }
        if self.retry_task.as_ref().is_some_and(|t| !t.is_finished()) {
            return;
        }
        let injector = Arc::clone(&self.injector);
        let task = tokio::task::spawn_local(async move {
            retry_pending_releases(&injector, RETRY_INTERVAL).await;
        });
        self.retry_task = Some(task.abort_handle());
    }

    fn kill_retry_task(&mut self) {
        if let Some(task) = self.retry_task.take() {
            task.abort();
        }
    }
}

impl Drop for WindowsEmulation {
    fn drop(&mut self) {
        self.kill_repeat_task();
        self.kill_retry_task();
    }
}

/// Submit one event to the OS with a single `SendInput` call.
///
/// `SendInput` returns the number of events inserted; 0 means it was blocked (UIPI while an
/// elevated window has focus, or the secure desktop). This must never be retried in a loop:
/// it would freeze the daemon for as long as the refusal lasts, including the key releases.
///
/// A blocked event gets one bounded attempt through `perry-input-helper`, if that is installed
/// (see `docs/decisions/0002-windows-input-helper.md`).
fn send_input(input: INPUT) -> Outcome {
    let direct = || {
        // SAFETY: `input` is a fully initialized `INPUT` and `cbSize` is its size.
        match unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) } {
            // SAFETY: reads the calling thread's last error, no arguments.
            0 => Err(unsafe { GetLastError() }.0),
            _ => Ok(()),
        }
    };
    if perry_input_helper::send(&helper_event(&input), direct) {
        Outcome::Sent
    } else {
        Outcome::Refused
    }
}

/// `input` (mouse or keyboard, nothing else is created here) for the helper.
fn helper_event(input: &INPUT) -> InputEvent {
    if input.r#type == INPUT_MOUSE {
        // SAFETY: `type` says that `mi` is the active field.
        let mi = unsafe { input.Anonymous.mi };
        InputEvent::Mouse {
            dx: mi.dx,
            dy: mi.dy,
            data: mi.mouseData,
            flags: mi.dwFlags.0,
        }
    } else {
        // SAFETY: the only other type is INPUT_KEYBOARD, where `ki` is the active field.
        let ki = unsafe { input.Anonymous.ki };
        InputEvent::Key {
            scan: ki.wScan,
            flags: ki.dwFlags.0,
        }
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

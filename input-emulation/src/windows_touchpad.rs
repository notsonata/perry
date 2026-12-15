//! The Windows side of trackpad scrolling as a precision touchpad (ADR 0003, decision 3).
//!
//! What to scroll and when is decided in `touch_scroll.rs`. Here the frames are injected into a
//! synthetic touchpad (`CreateSyntheticPointerDevice2` and friends, Windows 11 24H2 or later),
//! which is created on first use and kept, and a task calls in time for the next step.
//! Everything that can go wrong ends in the wheel: a missing API, a device that cannot be
//! created (tried again after a while), errors of the injection, and the user having turned
//! touchpad panning off.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use tokio::sync::Notify;
use tokio::task::AbortHandle;
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, SYSTEM_PARAMETERS_INFO_ACTION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    SystemParametersInfoW,
};

use crate::EmulationHandle;
use crate::playout::Distance;
use crate::timer::Timer;
use crate::touch_scroll::{
    InjectError, InjectFailure, Looked, Surface, TouchScroll, Unavailable, Wake, inject_in_order,
};
use crate::touchpad::{Frame, Settings, SettingsWatcher};
use crate::windows::{Wheel, modifier_down_on_this_pc};

/// After a device could not be created, it is not tried again for this long.
const CREATE_RETRY: Duration = Duration::from_secs(60);

/// After an injection failed, the wheel is used for this long.
const INJECT_RETRY: Duration = Duration::from_secs(2);

/// `ERROR_INVALID_PARAMETER`: the injection says that the touch it knew is gone
const TOUCH_LOST: u32 = 87;
/// `ERROR_NOT_READY`: the frame came too soon after the last one and has to be sent again
/// (documented for `InjectTouchInput`, which wants 0.1 ms in between)
const TOO_SOON: u32 = 21;
const TOO_SOON_PAUSE: Duration = Duration::from_micros(120);

#[cfg(target_pointer_width = "64")]
mod native {
    //! The calls and structures as they are on 64-bit Windows, as measured on the PC.

    use std::ffi::c_void;
    use std::mem::{offset_of, size_of};
    use std::sync::OnceLock;

    use windows::Win32::Foundation::GetLastError;
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows::core::{s, w};

    use crate::touchpad::{DEVICE_SIZE, Frame};

    /// `PT_TOUCHPAD`
    const TOUCHPAD: u32 = 5;
    /// `POINTER_FEEDBACK_NONE`
    const FEEDBACK_NONE: u32 = 3;
    /// `SDCO_PHYSICAL_SIZE | SDCO_TOUCHPAD_GESTURE_ONLY`
    const GESTURE_ONLY: u32 = 3;
    const MAX_CONTACTS: u32 = 5;
    /// the contacts are on the surface, and the flags of a contact that was lifted
    const FLAGS_TOUCHING: u32 = 0x4006;
    const FLAGS_LIFT: u32 = 0x4000;

    /// `SYNTHETIC_DEVICE_CREATION_PARAMS`
    #[repr(C)]
    struct CreateParams {
        pointer_type: u32,
        max_count: u32,
        feedback_mode: u32,
        monitor: usize,
        device_width: u32,
        device_height: u32,
        options: u32,
    }

    /// `POINTER_INFO`
    #[repr(C)]
    struct PointerInfo {
        pointer_type: u32,
        pointer_id: u32,
        frame_id: u32,
        pointer_flags: u32,
        source_device: usize,
        hwnd_target: usize,
        pixel_location: [i32; 2],
        himetric_location: [i32; 2],
        pixel_location_raw: [i32; 2],
        himetric_location_raw: [i32; 2],
        time: u32,
        history_count: u32,
        input_data: i32,
        key_states: u32,
        performance_count: u64,
        button_change_type: i32,
    }

    /// `POINTER_TOUCH_INFO`
    #[repr(C)]
    struct TouchInfo {
        pointer: PointerInfo,
        touch_flags: u32,
        touch_mask: u32,
        contact: [i32; 4],
        contact_raw: [i32; 4],
        orientation: u32,
        pressure: u32,
    }

    /// `POINTER_TYPE_INFO` with the touch member, which is what a touchpad contact uses and the
    /// biggest of the union
    #[repr(C)]
    struct TypeInfo {
        kind: u32,
        touch: TouchInfo,
    }

    // The measured layout: if one of these fails, the structures are not what Windows expects
    // and nothing may be injected.
    const _: () = {
        assert!(size_of::<CreateParams>() == 40);
        assert!(offset_of!(CreateParams, pointer_type) == 0);
        assert!(offset_of!(CreateParams, max_count) == 4);
        assert!(offset_of!(CreateParams, feedback_mode) == 8);
        assert!(offset_of!(CreateParams, monitor) == 16);
        assert!(offset_of!(CreateParams, device_width) == 24);
        assert!(offset_of!(CreateParams, device_height) == 28);
        assert!(offset_of!(CreateParams, options) == 32);
        assert!(size_of::<PointerInfo>() == 96);
        assert!(size_of::<TypeInfo>() == 152);
        assert!(offset_of!(TypeInfo, kind) == 0);
        assert!(offset_of!(TypeInfo, touch.pointer.pointer_id) == 12);
        assert!(offset_of!(TypeInfo, touch.pointer.pointer_flags) == 20);
        assert!(offset_of!(TypeInfo, touch.pointer.himetric_location) == 48);
        assert!(offset_of!(TypeInfo, touch.pointer.time) == 72);
    };

    type CreateFn = unsafe extern "system" fn(*mut CreateParams) -> *mut c_void;
    type InjectFn = unsafe extern "system" fn(*mut c_void, *const TypeInfo, u32) -> i32;
    type DestroyFn = unsafe extern "system" fn(*mut c_void);

    /// The functions, looked up at run time because older Windows does not have them.
    struct Api {
        create: CreateFn,
        inject: InjectFn,
        destroy: DestroyFn,
    }

    fn api() -> Option<&'static Api> {
        static API: OnceLock<Option<Api>> = OnceLock::new();
        API.get_or_init(|| {
            // SAFETY: loads a system library that every process with a window has loaded.
            let user32 = unsafe { LoadLibraryW(w!("user32.dll")) }.ok()?;
            // SAFETY: the names are those of the functions, and the types are their signatures
            // (`HSYNTHETICPOINTERDEVICE` is a pointer).
            unsafe {
                let create = GetProcAddress(user32, s!("CreateSyntheticPointerDevice2"))?;
                let inject = GetProcAddress(user32, s!("InjectSyntheticPointerInput"))?;
                let destroy = GetProcAddress(user32, s!("DestroySyntheticPointerDevice"))?;
                Some(Api {
                    create: std::mem::transmute::<unsafe extern "system" fn() -> isize, CreateFn>(
                        create,
                    ),
                    inject: std::mem::transmute::<unsafe extern "system" fn() -> isize, InjectFn>(
                        inject,
                    ),
                    destroy: std::mem::transmute::<unsafe extern "system" fn() -> isize, DestroyFn>(
                        destroy,
                    ),
                })
            }
        })
        .as_ref()
    }

    pub(super) enum CreateError {
        /// this Windows does not have the functions
        Missing,
        /// the device could not be created, the error of Windows
        Failed(u32),
    }

    /// A synthetic touchpad, destroyed when dropped.
    pub(super) struct Device {
        handle: *mut c_void,
        api: &'static Api,
    }

    // SAFETY: the handle is used from one thread at a time (behind a mutex) and may be used
    // and destroyed from any thread.
    unsafe impl Send for Device {}

    impl Device {
        pub(super) fn create() -> Result<Self, CreateError> {
            let api = api().ok_or(CreateError::Missing)?;
            let mut params = CreateParams {
                pointer_type: TOUCHPAD,
                max_count: MAX_CONTACTS,
                feedback_mode: FEEDBACK_NONE,
                monitor: 0,
                device_width: DEVICE_SIZE,
                device_height: DEVICE_SIZE,
                options: GESTURE_ONLY,
            };
            // SAFETY: `params` is a `SYNTHETIC_DEVICE_CREATION_PARAMS` that lives for the call.
            let handle = unsafe { (api.create)(&mut params) };
            if handle.is_null() {
                // SAFETY: reads the last error of this thread, no arguments.
                return Err(CreateError::Failed(unsafe { GetLastError() }.0));
            }
            Ok(Self { handle, api })
        }

        /// Inject one frame: both contacts at once. The error is the one of Windows.
        pub(super) fn inject(&self, frame: &Frame) -> Result<(), u32> {
            let flags = if frame.touching {
                FLAGS_TOUCHING
            } else {
                FLAGS_LIFT
            };
            // SAFETY: all fields are integers, for which zero is a valid value.
            let mut infos: [TypeInfo; 2] = unsafe { std::mem::zeroed() };
            for (i, (info, (x, y))) in infos.iter_mut().zip(frame.contacts).enumerate() {
                info.kind = TOUCHPAD;
                info.touch.pointer.pointer_id = i as u32;
                info.touch.pointer.pointer_flags = flags;
                info.touch.pointer.himetric_location = [x, y];
                info.touch.pointer.time = frame.time;
            }
            // SAFETY: `handle` is a live device and `infos` two valid `POINTER_TYPE_INFO`.
            let ok = unsafe { (self.api.inject)(self.handle, infos.as_ptr(), 2) };
            if ok != 0 {
                Ok(())
            } else {
                // SAFETY: reads the last error of this thread, no arguments.
                Err(unsafe { GetLastError() }.0)
            }
        }
    }

    impl Drop for Device {
        fn drop(&mut self) {
            // SAFETY: `handle` was created by `create` and is destroyed once.
            unsafe { (self.api.destroy)(self.handle) }
        }
    }
}

/// Other pointer widths have other layouts, and nothing was measured there: no touchpad.
#[cfg(not(target_pointer_width = "64"))]
mod native {
    use crate::touchpad::Frame;

    pub(super) enum CreateError {
        Missing,
        #[allow(dead_code)]
        Failed(u32),
    }

    pub(super) struct Device;

    impl Device {
        pub(super) fn create() -> Result<Self, CreateError> {
            Err(CreateError::Missing)
        }

        pub(super) fn inject(&self, _: &Frame) -> Result<(), u32> {
            Err(0)
        }
    }
}

use native::{CreateError, Device};

/// The touchpad as Windows has it, and the wheel for when it does not work.
struct Native {
    settings: SettingsWatcher,
    /// created on first use, then kept
    device: Option<Device>,
    /// no device can be created: this Windows lacks the functions
    missing: bool,
    /// the device failed: not before this
    retry_after: Option<Instant>,
    /// "the touchpad is used" was logged
    announced: bool,
    /// whether input is diverted for the window that was in front when it was asked
    looked: Looked<isize>,
    /// the wheel, and the probe whether input is diverted
    wheel: Wheel,
}

/// shared with the task that plays the scrolling out
type Shared = TouchScroll<Native>;

fn lock(shared: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(|e| e.into_inner())
}

impl Surface for Native {
    fn ready(&mut self, now: Instant, touching: bool) -> Option<bool> {
        // Off if the user turned scrolling with the touchpad off, while a modifier is held
        // (also for what is still to be played out), or if a window that takes no direct
        // input is in front. It would ignore the touch without an error.
        if !self.is_usable(now) || modifier_down_on_this_pc() || self.diverted(now, touching) {
            return None;
        }
        self.ensure_device(now)
            .then(|| self.settings.get(now).reversed)
    }

    fn inject(&mut self, frames: &[Frame]) -> Result<(), InjectFailure> {
        self.inject_all(frames).map_err(|(accepted, code)| {
            log::debug!("touchpad injection failed with error {code} after {accepted} frames");
            let error = match code {
                TOUCH_LOST => InjectError::TouchLost,
                _ => InjectError::Failed,
            };
            InjectFailure { error, accepted }
        })
    }

    /// The contacts go with the device; a new one is created at the next use.
    fn discard_device(&mut self) {
        self.device = None;
    }

    fn give_up(&mut self, now: Instant) {
        self.discard_device();
        self.retry_after = Some(now + INJECT_RETRY);
    }

    fn wheel(&mut self, handle: EmulationHandle, [dx, dy]: Distance) {
        self.wheel.scroll(handle, 0, dy);
        self.wheel.scroll(handle, 1, dx);
    }
}

impl Native {
    /// whether a step could go to the touchpad now, as far as that is known without asking
    /// Windows
    fn is_usable(&mut self, now: Instant) -> bool {
        !self.missing
            && self.retry_after.is_none_or(|after| now >= after)
            && self.settings.get(now).pan_enabled
    }

    /// Whether input does not reach the window in front the normal way (an elevated window,
    /// a UAC prompt). Windows ignores the touchpad there without an error, so it is asked with
    /// a movement by nothing, which `SendInput` refuses. That may take 50 ms (the input helper),
    /// so the answer is kept while the same window is in front, and is not asked again during
    /// a touch unless the window in front changes.
    fn diverted(&mut self, now: Instant, touching: bool) -> bool {
        // SAFETY: no arguments. Only the handle is compared, nothing is asked of the window.
        let window = unsafe { GetForegroundWindow() }.0 as isize;
        if let Some(answer) = self.looked.recall(window, now, touching) {
            return answer;
        }
        self.wheel.probe();
        let answer = perry_input_helper::diverted();
        self.looked.remember(window, now, answer);
        answer
    }

    fn ensure_device(&mut self, now: Instant) -> bool {
        if self.device.is_some() {
            return true;
        }
        if self.missing || self.retry_after.is_some_and(|after| now < after) {
            return false;
        }
        match Device::create() {
            Ok(device) => {
                self.device = Some(device);
                self.retry_after = None;
                if !std::mem::replace(&mut self.announced, true) {
                    log::info!("scrolling from other machines uses a virtual touchpad");
                }
                true
            }
            Err(CreateError::Missing) => {
                self.missing = true;
                log::info!(
                    "virtual touchpad unavailable (needs Windows 11 24H2 or later), \
                     scrolling uses wheel events"
                );
                false
            }
            Err(CreateError::Failed(code)) => {
                self.retry_after = Some(now + CREATE_RETRY);
                log::info!(
                    "virtual touchpad unavailable (error {code}), scrolling uses wheel events, \
                     trying again in {} s",
                    CREATE_RETRY.as_secs()
                );
                false
            }
        }
    }

    /// Inject the frames in order, up to the first error: how many were accepted, and the error.
    fn inject_all(&self, frames: &[Frame]) -> Result<(), (usize, u32)> {
        let Some(device) = &self.device else {
            return Err((0, 0));
        };
        inject_in_order(
            frames,
            |frame| device.inject(frame),
            TOO_SOON,
            // too short for a timer
            || {
                let start = Instant::now();
                while start.elapsed() < TOO_SOON_PAUSE {
                    std::hint::spin_loop();
                }
            },
        )
    }
}

/// The user's touchpad settings, `None` if they cannot be read.
fn read_settings() -> Option<Settings> {
    // `TOUCHPAD_PARAMETERS_V1`: 44 bytes, `versionNumber` first, the user settings are the
    // bit field at offset 16
    let mut parameters = [0u32; 11];
    parameters[0] = 1;
    // SAFETY: SPI_GETTOUCHPADPARAMETERS writes at most the 44 bytes that uiParam says.
    unsafe {
        SystemParametersInfoW(
            SYSTEM_PARAMETERS_INFO_ACTION(0x00AE),
            std::mem::size_of_val(&parameters) as u32,
            Some(parameters.as_mut_ptr() as *mut _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    }
    .ok()?;
    Some(Settings::from_bits(parameters[4]))
}

/// Scrolling as a touchpad, for the Windows backend.
pub(crate) struct Touchpad {
    shared: Arc<Mutex<Shared>>,
    /// plays the scrolling out and ends the touch, runs only during a touch
    task: Option<AbortHandle>,
    /// something was scrolled while the task waited for the end of the touch
    scrolled: Arc<Notify>,
    /// made on first use
    timer: Option<Timer>,
}

impl Touchpad {
    pub(crate) fn new(wheel: Wheel) -> Self {
        Self {
            shared: Arc::new(Mutex::new(TouchScroll::new(Native {
                settings: SettingsWatcher::new(read_settings),
                device: None,
                missing: false,
                retry_after: None,
                announced: false,
                looked: Looked::new(),
                wheel,
            }))),
            task: None,
            scrolled: Default::default(),
            timer: None,
        }
    }

    /// Scroll by `distance` pixels (positive is to the right and down) for `handle`, which
    /// happened at `time` on the sender's clock (0: unknown). `Err` means that the touchpad
    /// cannot be used for this step: use the wheel.
    pub(crate) fn scroll(
        &mut self,
        handle: EmulationHandle,
        now: Instant,
        time: u32,
        distance: Distance,
    ) -> Result<(), Unavailable> {
        let (result, wake) = {
            let mut shared = lock(&self.shared);
            let result = shared.scroll(handle, now, time, distance);
            (result, shared.next_wake())
        };
        if wake.is_some() {
            self.ensure_task();
        }
        result
    }

    /// Scroll what has arrived but is not played out yet, before something that comes after it.
    pub(crate) fn flush(&mut self) {
        lock(&self.shared).flush(Instant::now());
    }

    /// Scroll the rest and end the touch, before something else scrolls or when the session ends.
    pub(crate) fn lift(&mut self) {
        lock(&self.shared).lift(Instant::now());
    }

    /// The same if the touch is that of `handle`.
    pub(crate) fn lift_handle(&mut self, handle: EmulationHandle) {
        lock(&self.shared).lift_handle(handle, Instant::now());
    }

    /// Lift and stop the task; the device goes when this is dropped.
    pub(crate) fn terminate(&mut self) {
        self.lift();
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }

    /// One task for the whole touch, not one per step. It ends when nothing is left to do.
    fn ensure_task(&mut self) {
        if self.task.as_ref().is_some_and(|t| !t.is_finished()) {
            self.scrolled.notify_one();
            return;
        }
        let shared = Arc::clone(&self.shared);
        let scrolled = Arc::clone(&self.scrolled);
        let timer = self.timer.get_or_insert_with(Timer::new).clone();
        let task = tokio::task::spawn_local(async move {
            loop {
                let wake = lock(&shared).next_wake();
                match wake {
                    Some(Wake::Tick(at)) => timer.sleep_until(at).await,
                    Some(Wake::End(at)) => tokio::select! {
                        _ = tokio::time::sleep_until(at.into()) => {}
                        _ = scrolled.notified() => {}
                    },
                    None => return,
                }
                lock(&shared).advance(Instant::now());
            }
        });
        self.task = Some(task.abort_handle());
    }
}

impl Drop for Touchpad {
    fn drop(&mut self) {
        self.terminate();
        // destroys the device
        lock(&self.shared).surface.device = None;
    }
}

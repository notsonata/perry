//! The Windows side of trackpad scrolling as a precision touchpad (ADR 0003, decision 3).
//!
//! The frames come from the planner in `touchpad.rs`. Here they are injected into a synthetic
//! touchpad (`CreateSyntheticPointerDevice2` and friends, Windows 11 24H2 or later), which is
//! created on first use and kept. Everything that can go wrong ends in the wheel, which the
//! caller then uses for the step: a missing API, a device that cannot be created (tried again
//! after a while), errors of the injection, and the user having turned touchpad panning off.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use tokio::task::AbortHandle;
use windows::Win32::UI::WindowsAndMessaging::{
    SYSTEM_PARAMETERS_INFO_ACTION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
};

use crate::EmulationHandle;
use crate::touchpad::{Frame, Planner, Settings, SettingsWatcher};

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
const TOO_SOON_ATTEMPTS: u32 = 5;

/// the step has to go by the wheel
#[derive(Debug)]
pub(crate) struct Unavailable;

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

/// What the planner, the device and the log share, behind one lock. It is also used by the task
/// that ends the touch.
struct Shared {
    planner: Planner,
    settings: SettingsWatcher,
    /// created on first use, then kept
    device: Option<Device>,
    /// the handle (peer session) whose scrolling the touch is
    owner: Option<EmulationHandle>,
    /// no device can be created: this Windows lacks the functions
    missing: bool,
    /// the device failed: not before this
    retry_after: Option<Instant>,
    /// "the touchpad is used" was logged
    announced: bool,
}

fn lock(shared: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
    fn scroll(
        &mut self,
        handle: EmulationHandle,
        now: Instant,
        dx: f64,
        dy: f64,
    ) -> Result<(), Unavailable> {
        let settings = self.settings.get(now);
        if !settings.pan_enabled {
            // the user turned scrolling with the touchpad off
            self.lift();
            return Err(Unavailable);
        }
        if self.owner.is_some_and(|owner| owner != handle) {
            // another session scrolls: its touch is separate
            self.lift();
        }
        if !self.ensure_device(now) {
            return Err(Unavailable);
        }
        self.owner = Some(handle);
        // the second attempt is for a touch that Windows lost: a new one, once
        for attempt in 0..2 {
            let frames = self.planner.scroll(now, dx, dy, settings.reversed);
            let Err(code) = self.inject(&frames) else {
                return Ok(());
            };
            self.planner.reset();
            log::debug!("touchpad injection failed with error {code}");
            if code != TOUCH_LOST || attempt == 1 {
                self.drop_device();
                break;
            }
        }
        self.owner = None;
        Err(Unavailable)
    }

    /// After an error the contacts may still be down for Windows while the planner knows of no
    /// touch. They go with the device; a new one is created later.
    fn drop_device(&mut self) {
        self.device = None;
        self.retry_after = Some(Instant::now() + INJECT_RETRY);
    }

    /// whether a step would go to the touchpad now, as far as that is known
    fn is_usable(&mut self, now: Instant) -> bool {
        !self.missing
            && self.retry_after.is_none_or(|after| now >= after)
            && self.settings.get(now).pan_enabled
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

    /// inject the frames in order, up to the first error
    fn inject(&self, frames: &[Frame]) -> Result<(), u32> {
        let Some(device) = &self.device else {
            return Err(0);
        };
        frames.iter().try_for_each(|frame| {
            for _ in 1..TOO_SOON_ATTEMPTS {
                match device.inject(frame) {
                    Err(TOO_SOON) => {
                        // too short for a timer, and less than a millisecond in total
                        let start = Instant::now();
                        while start.elapsed() < TOO_SOON_PAUSE {
                            std::hint::spin_loop();
                        }
                    }
                    result => return result,
                }
            }
            device.inject(frame)
        })
    }

    /// End the touch, if there is one.
    fn lift(&mut self) {
        let frames = self.planner.lift();
        self.end(&frames);
    }

    /// End the touch if it has been idle for long enough. Returns whether it did.
    fn finish_if_idle(&mut self, now: Instant) -> bool {
        let frames = self.planner.finish_if_idle(now);
        if let Some(frames) = &frames {
            self.end(frames);
        }
        frames.is_some()
    }

    fn end(&mut self, frames: &[Frame]) {
        self.owner = None;
        if frames.is_empty() {
            return;
        }
        if let Err(code) = self.inject(frames) {
            log::debug!("ending the touchpad touch failed with error {code}");
            if code != TOUCH_LOST {
                self.drop_device();
            }
        }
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
    /// ends the touch when no step comes for a while, runs only during a touch
    idle_task: Option<AbortHandle>,
}

impl Touchpad {
    pub(crate) fn new() -> Self {
        Self {
            shared: Arc::new(Mutex::new(Shared {
                planner: Planner::default(),
                settings: SettingsWatcher::new(read_settings),
                device: None,
                owner: None,
                missing: false,
                retry_after: None,
                announced: false,
            })),
            idle_task: None,
        }
    }

    /// Scroll `dx` and `dy` pixels (positive is down and to the right) for `handle`. `Err`
    /// means that the touchpad cannot be used for this step: use the wheel.
    pub(crate) fn scroll(
        &mut self,
        handle: EmulationHandle,
        now: Instant,
        dx: f64,
        dy: f64,
    ) -> Result<(), Unavailable> {
        let (result, touching) = {
            let mut shared = lock(&self.shared);
            let result = shared.scroll(handle, now, dx, dy);
            (result, shared.planner.is_touching())
        };
        if touching {
            self.ensure_idle_task();
        }
        result
    }

    /// whether the next step would start a touch
    pub(crate) fn would_start(&self, now: Instant) -> bool {
        let mut shared = lock(&self.shared);
        !shared.planner.is_touching() && shared.is_usable(now)
    }

    /// End the touch now, before something else scrolls or when the session ends.
    pub(crate) fn lift(&mut self) {
        lock(&self.shared).lift();
    }

    /// End the touch if `handle` has it.
    pub(crate) fn lift_handle(&mut self, handle: EmulationHandle) {
        let mut shared = lock(&self.shared);
        if shared.owner == Some(handle) {
            shared.lift();
        }
    }

    /// Lift and stop the task; the device goes when this is dropped.
    pub(crate) fn terminate(&mut self) {
        self.lift();
        if let Some(task) = self.idle_task.take() {
            task.abort();
        }
    }

    /// One task for the whole touch, not one per step: it sleeps until the end of the touch
    /// is due, and sleeps again if steps came in the meantime.
    fn ensure_idle_task(&mut self) {
        if self.idle_task.as_ref().is_some_and(|t| !t.is_finished()) {
            return;
        }
        let shared = Arc::clone(&self.shared);
        let task = tokio::task::spawn_local(async move {
            loop {
                let Some(deadline) = lock(&shared).planner.deadline() else {
                    return;
                };
                tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)).await;
                if lock(&shared).finish_if_idle(Instant::now()) {
                    return;
                }
            }
        });
        self.idle_task = Some(task.abort_handle());
    }
}

impl Drop for Touchpad {
    fn drop(&mut self) {
        self.terminate();
        // destroys the device
        lock(&self.shared).device = None;
    }
}

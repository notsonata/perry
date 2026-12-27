//! The system's part on Windows, found out with `tools/drag-probe-windows` (ADR 0007).
//!
//! - [`catcher`] takes over a drag of the user: a nearly invisible window, and a release. It
//!   lives on the main thread. [`receive`] gets the files of the other program.
//! - [`card`] goes on with a drag from another device: a card and a native drag, on a thread
//!   of its own for each drag, so that a program that hangs only holds up this one.
//!   [`picture`] is what it looks like.
//! - [`clip`] is the clipboard, on another thread.
//! - [`data`] is what is in that drag, and [`stream`] the contents of its files.
//!
//! All of these threads are apartments of OLE that run a message loop and never wait for the
//! network. Commands are left for them and announced with a message. Other programs can call
//! at any time while one of them waits for OLE, so nothing is borrowed then.

mod card;
mod catcher;
pub mod clip;
mod data;
pub mod input;
mod picture;
mod receive;
mod stream;

use std::{
    cell::OnceCell,
    marker::PhantomData,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Mutex, OnceLock, PoisonError},
    time::{Duration, Instant},
};

use windows::Win32::{
    Foundation::{COLORREF, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM},
    Graphics::Gdi::{HMONITOR, MONITOR_DEFAULTTONEAREST, MonitorFromPoint},
    System::{
        LibraryLoader::GetModuleHandleW,
        Ole::{OleInitialize, OleUninitialize},
        Threading::{
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, GetCurrentProcess,
            SetWaitableTimer, TIMER_ALL_ACCESS, TerminateProcess,
        },
    },
    UI::{
        HiDpi::{
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI,
            SetProcessDpiAwarenessContext,
        },
        WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, HWND_TOPMOST,
            IDC_ARROW, IsWindow, LWA_ALPHA, LoadCursorW, MA_NOACTIVATE, MSG, MWMO_INPUTAVAILABLE,
            MsgWaitForMultipleObjectsEx, PEEK_MESSAGE_REMOVE_TYPE, PM_NOREMOVE, PM_REMOVE,
            PeekMessageW, PostMessageW, QS_ALLINPUT, QS_SENDMESSAGE, RegisterClassW, SMTO_NORMAL,
            SW_HIDE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SendMessageTimeoutW,
            SetLayeredWindowAttributes, SetWindowPos, ShowWindow, WM_APP, WM_CLOSE,
            WM_MOUSEACTIVATE, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
            WS_EX_TOPMOST, WS_POPUP,
        },
    },
};
use windows_core::{Error, PCWSTR, Result, w};

use super::{
    Events,
    system::{Command, Event, Shown, System},
};

/// Hide the window. This works from other threads, also while its own one waits for OLE.
const WM_HIDE: u32 = WM_APP + 1;
/// Something was left for the thread of the window.
const WM_WAKE: u32 = WM_APP + 2;
/// how long a thread may take to hide its window before the helper is ended
const HIDE: Duration = Duration::from_millis(300);
/// messages in a row before the thread looks at anything else
const MESSAGES: usize = 64;

pub struct Windows {
    events: Events,
    /// `None` if that is not possible here
    catcher: Option<catcher::Handle>,
    cards: Mutex<Vec<Arc<card::Shared>>>,
}

thread_local! {
    /// on the main thread
    static CATCHER: OnceCell<Rc<catcher::Catcher>> = const { OnceCell::new() };
}

impl Windows {
    /// on the main thread
    pub fn new(events: Events, dropped_files: Option<PathBuf>) -> Self {
        // Before there is any window; all coordinates are real pixels then.
        // SAFETY: a plain setting
        if let Err(e) =
            unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) }
        {
            log::warn!("places on the screen may be wrong: {e}");
        }
        let catcher = Ole::new().and_then(|ole| {
            // for as long as the process
            std::mem::forget(ole);
            catcher::Catcher::new(events.clone(), dropped_files)
        });
        let catcher = match catcher {
            Ok(catcher) => {
                let handle = catcher.handle();
                CATCHER.with(|cell| {
                    let _ = cell.set(catcher);
                });
                Some(handle)
            }
            Err(e) => {
                log::error!("no files can be dragged to other devices: {e}");
                None
            }
        };
        Self {
            events,
            catcher,
            cards: Mutex::default(),
        }
    }

    /// the message loop of the main thread
    pub fn run() -> ! {
        let timer = Timer::new();
        loop {
            handle_messages();
            let next = CATCHER.with(|catcher| catcher.get().and_then(|c| c.work()));
            timer.wait(next);
        }
    }

    fn card(&self, drag: u64) -> Option<Arc<card::Shared>> {
        let mut cards = lock(&self.cards);
        cards.retain(|card| !card.is_over());
        cards.iter().find(|card| card.drag == drag).cloned()
    }
}

impl System for Windows {
    fn command(&self, command: Command) {
        match command {
            Command::Catch(drag) => match &self.catcher {
                Some(catcher) => catcher.catch(drag),
                None => self.events.system(Event::NotCaught { drag }),
            },
            Command::LetGo(drag) => {
                if let Some(catcher) = &self.catcher {
                    catcher.let_go(drag);
                }
            }
            Command::Card { drag, title } => {
                let card = Arc::new(card::Shared::new(drag, title, self.events.clone()));
                let others = std::mem::replace(&mut *lock(&self.cards), vec![card.clone()]);
                // there is one drag at a time
                others.iter().for_each(|other| other.cancel(false));
                card::start(card);
            }
            Command::Fill { drag, items } => {
                if let Some(card) = self.card(drag) {
                    card.fill(items);
                }
            }
            Command::Cancel { drag, release } => match self.card(drag) {
                Some(card) => card.cancel(release),
                None => {
                    if release {
                        card::release_button();
                    }
                    let dropped = false;
                    self.events.system(Event::Ended { drag, dropped });
                }
            },
        }
    }

    /// Explorer shows its own.
    fn show_progress(&self, _: &Path, _: Box<dyn Fn() + Send + Sync>) -> Option<Box<dyn Shown>> {
        None
    }
}

/// Ends the process at once, whatever its threads are doing. Its windows go with it.
pub fn end(code: u32) -> ! {
    // SAFETY: Our own process. Unlike `exit`, this runs nothing next to the other threads.
    unsafe {
        let _ = TerminateProcess(GetCurrentProcess(), code);
    }
    std::process::abort()
}

/// only plain changes happen while something is locked
fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// OLE on the current thread, for as long as this exists.
struct Ole(PhantomData<*const ()>);

impl Ole {
    fn new() -> Result<Self> {
        // SAFETY: paired with the one in `drop`, on the same thread
        unsafe { OleInitialize(None) }.map(|()| Self(PhantomData))
    }
}

impl Drop for Ole {
    fn drop(&mut self) {
        // SAFETY: see `new`
        unsafe { OleUninitialize() }
    }
}

// --- the message loops ---

fn dispatch(message: &MSG) {
    // SAFETY: a message as it came
    unsafe { DispatchMessageW(message) };
}

/// those that are there
fn handle_messages() {
    let mut message = MSG::default();
    for _ in 0..MESSAGES {
        // SAFETY: writes to a valid structure
        if !unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
            break;
        }
        dispatch(&message);
    }
}

/// Let other programs go on that wait for one of our windows, and leave the messages alone.
fn answer_others() {
    let mut message = MSG::default();
    let flags = PM_NOREMOVE | PEEK_MESSAGE_REMOVE_TYPE(QS_SENDMESSAGE.0 << 16);
    // SAFETY: writes to a valid structure
    let _ = unsafe { PeekMessageW(&mut message, None, 0, 0, flags) };
}

/// Handle messages until there was at least one, or the time has come.
fn handle_until(until: Instant) {
    let left = until.saturating_duration_since(Instant::now()).as_millis() as u32;
    // SAFETY: a plain wait
    unsafe { MsgWaitForMultipleObjectsEx(None, left, QS_ALLINPUT, MWMO_INPUTAVAILABLE) };
    handle_messages();
}

/// For short waits: ordinary ones can take 16 ms.
struct Timer(Option<HANDLE>);

impl Timer {
    fn new() -> Self {
        // SAFETY: no name and no attributes; it is kept until the process ends
        let timer = unsafe {
            CreateWaitableTimerExW(
                None,
                PCWSTR::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            )
        };
        Self(timer.ok())
    }

    /// until there is a message, or the time is over, if there is one
    fn wait(&self, pause: Option<Duration>) {
        const FOREVER: u32 = u32::MAX;
        let set = |timer: &HANDLE, pause: Duration| {
            // in steps of 100 ns, negative as it is from now on
            let due = -((pause.as_nanos() / 100).clamp(1, i64::MAX as u128) as i64);
            // SAFETY: our own timer
            unsafe { SetWaitableTimer(*timer, &due, 0, None, None, false) }.is_ok()
        };
        let timer = pause.and_then(|pause| self.0.filter(|timer| set(timer, pause)));
        let limit = match (pause, timer) {
            (Some(pause), None) => pause.as_millis() as u32,
            _ => FOREVER,
        };
        // SAFETY: a plain wait for at most one valid handle
        unsafe {
            MsgWaitForMultipleObjectsEx(
                timer.as_ref().map(std::slice::from_ref),
                limit,
                QS_ALLINPUT,
                MWMO_INPUTAVAILABLE,
            );
        }
    }
}

// --- the windows ---

const CLASS: PCWSTR = w!("perry-files");

fn instance() -> Result<HINSTANCE> {
    // SAFETY: this program itself
    unsafe { GetModuleHandleW(None) }.map(Into::into)
}

fn register_class() -> Result<()> {
    static REGISTERED: OnceLock<Result<()>> = OnceLock::new();
    let register = || {
        // SAFETY: the procedure has the right signature, and the class stays registered
        unsafe {
            let class = WNDCLASSW {
                lpfnWndProc: Some(procedure),
                hInstance: instance()?,
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                lpszClassName: CLASS,
                ..Default::default()
            };
            match RegisterClassW(&class) {
                0 => Err(Error::from_thread()),
                _ => Ok(()),
            }
        }
    };
    REGISTERED.get_or_init(register).clone()
}

/// A window without a frame that never becomes the active one, above the taskbar. Belongs to
/// the thread that made it.
struct Window(HWND);

impl Window {
    /// hidden; `alpha`: with 0, clicks and drags would go through it
    fn new(alpha: u8) -> Result<Self> {
        register_class()?;
        // SAFETY: the class is registered, and the calling thread runs its messages
        let window = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
                CLASS,
                w!("Perry"),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(instance()?),
                None,
            )?
        };
        let window = Self(window);
        window.set_alpha(alpha)?;
        Ok(window)
    }

    fn set_alpha(&self, alpha: u8) -> Result<()> {
        // SAFETY: our own window
        unsafe { SetLayeredWindowAttributes(self.0, COLORREF(0), alpha, LWA_ALPHA) }
    }

    /// Show it here, above all others.
    fn show(&self, at: POINT, size: SIZE) -> Result<()> {
        let flags = SWP_NOACTIVATE | SWP_SHOWWINDOW;
        // SAFETY: our own window
        unsafe {
            SetWindowPos(
                self.0,
                Some(HWND_TOPMOST),
                at.x,
                at.y,
                size.cx,
                size.cy,
                flags,
            )
        }
    }

    fn hide(&self) {
        hide(self.0);
    }

    /// whether a press at this place would reach it
    fn is_at(&self, at: POINT) -> bool {
        input::window_at(at) == self.0
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: our own window; `HWND` keeps it on its thread
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

fn hide(window: HWND) {
    // SAFETY: a window that is gone is only an error
    let _ = unsafe { ShowWindow(window, SW_HIDE) };
}

/// Tell the thread of a window that something was left for it. `window` as a number, as
/// handles are not made for other threads.
fn wake(window: isize) -> bool {
    let window = HWND(window as *mut _);
    // SAFETY: a message without pointers; a window that is gone is only an error
    unsafe { PostMessageW(Some(window), WM_WAKE, WPARAM(0), LPARAM(0)) }.is_ok()
}

/// Hide a window whose thread does not get to it. If that does not work, nothing but the end
/// of the process does, and the app starts a new helper.
fn hide_or_end(window: isize) {
    let window = HWND(window as *mut _);
    let limit = HIDE.as_millis() as u32;
    // SAFETY: a message without pointers
    let hidden = unsafe {
        SendMessageTimeoutW(
            window,
            WM_HIDE,
            WPARAM(0),
            LPARAM(0),
            SMTO_NORMAL,
            limit,
            None,
        )
    };
    // it may be gone by now
    // SAFETY: a plain query
    if hidden.0 == 0 && unsafe { IsWindow(Some(window)) }.as_bool() {
        log::error!("a window cannot be hidden, so the helper ends");
        end(1);
    }
}

/// Other programs can send anything, so no message means more than its number.
unsafe extern "system" fn procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_HIDE => {
            hide(window);
            LRESULT(1)
        }
        // they stay until we destroy them
        WM_CLOSE => LRESULT(0),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        _ if card::handle(window, message) => LRESULT(0),
        // SAFETY: what Windows gave us, unchanged
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}

/// the display at a place, or the one that is closest
fn display(at: POINT) -> HMONITOR {
    // SAFETY: a plain query
    unsafe { MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST) }
}

/// how large things are shown there; 96 is the normal size
fn dpi(at: POINT) -> i32 {
    let (mut x, mut y) = (0, 0);
    // SAFETY: writes to two valid numbers
    let result = unsafe { GetDpiForMonitor(display(at), MDT_EFFECTIVE_DPI, &mut x, &mut y) };
    match result {
        Ok(()) if (48..=960).contains(&x) => x as i32,
        _ => 96,
    }
}

fn scaled(length: i32, dpi: i32) -> i32 {
    (length * dpi + 48) / 96
}

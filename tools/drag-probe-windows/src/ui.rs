//! The small windows, the native drag out of one of them, and the window that accepts drags.
//!
//! All of it lives on the main thread, a COM apartment with a message loop. The modes run on a
//! thread of their own and come here with [`on_ui`], which also works while `DoDragDrop` runs.

use std::{
    cell::RefCell,
    mem::size_of,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicIsize, Ordering},
    },
};

use windows::Win32::{
    Foundation::{
        COLORREF, DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, HINSTANCE,
        HWND, LPARAM, LRESULT, POINT, POINTL, RECT, S_OK, SIZE, WPARAM,
    },
    Graphics::Gdi::{
        BITMAPINFO, BITMAPINFOHEADER, BeginPaint, CreateCompatibleDC, CreateDIBSection,
        DEFAULT_GUI_FONT, DIB_RGB_COLORS, DT_END_ELLIPSIS, DT_NOPREFIX, DT_SINGLELINE, DeleteDC,
        DeleteObject, DrawTextW, EndPaint, FillRect, GdiFlush, GetStockObject, HBITMAP, HBRUSH,
        HDC, PAINTSTRUCT, SelectObject, SetBkMode, TRANSPARENT, WHITE_BRUSH,
    },
    Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL},
    System::{
        Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, DATADIR_GET, FORMATETC, IDataObject},
        LibraryLoader::GetModuleHandleW,
        Memory::{GlobalLock, GlobalSize, GlobalUnlock},
        Ole::{
            CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE,
            DROPEFFECT_NONE, DoDragDrop, IDropSource, IDropSource_Impl, IDropTarget,
            IDropTarget_Impl, OleInitialize, RegisterDragDrop, ReleaseStgMedium,
        },
        SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS},
    },
    UI::{
        Input::KeyboardAndMouse::ReleaseCapture,
        Shell::{
            CLSID_DragDropHelper, DragQueryFileW, FILEDESCRIPTORW, HDROP, IDragSourceHelper,
            SHDRAGIMAGE, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGFI_USEFILEATTRIBUTES,
            SHGetFileInfoW,
        },
        WindowsAndMessaging::{
            CreateWindowExW, DI_NORMAL, DefWindowProcW, DestroyIcon, DispatchMessageW, DrawIconEx,
            GWLP_USERDATA, GetMessageW, GetWindowLongPtrW, HWND_MESSAGE, HWND_TOPMOST, LWA_ALPHA,
            MA_NOACTIVATE, MSG, RegisterClassW, SW_HIDE, SWP_NOACTIVATE, SWP_SHOWWINDOW,
            SendMessageW, SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowPos, ShowWindow,
            TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_LBUTTONDOWN,
            WM_MOUSEACTIVATE, WM_PAINT, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
            WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
        },
    },
};
use windows_core::{BOOL, HRESULT, HSTRING, Ref, Result, implement, w};

use crate::{
    data::{self, Data},
    input,
    report::{lock, log, mark, mark_quietly},
};

const CARD: SIZE = SIZE { cx: 300, cy: 48 };
/// run the closure behind the pointer in `lparam`
const WM_RUN: u32 = WM_APP + 1;

/// the message-only window that runs closures for other threads
static RUNNER: AtomicIsize = AtomicIsize::new(0);
/// draw the accepting window opaque
pub static VISIBLE: AtomicBool = AtomicBool::new(false);
/// end our own drag at the next `QueryContinueDrag`
pub static CANCEL: AtomicBool = AtomicBool::new(false);
/// the result of `DoDragDrop`, after "DoDragDrop returned"
pub static RETURNED: Mutex<String> = Mutex::new(String::new());
/// what came into the accepting window: (number of files, names, formats)
pub static ENTERED: Mutex<Option<(usize, String, String)>> = Mutex::new(None);

thread_local! {
    static WINDOWS: RefCell<Vec<HWND>> = const { RefCell::new(Vec::new()) };
    /// alive until the end, as a target may work in the background after the drop
    static DATA: RefCell<Option<IDataObject>> = const { RefCell::new(None) };
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Role {
    /// shows the card, a press in it starts the drag
    Source = 1,
    /// nearly invisible, takes every drag as a copy
    Acceptor = 2,
    /// accepts nothing
    Deaf = 3,
}

// --- the thread of the windows ---

pub fn prepare() -> Result<()> {
    // SAFETY: the main thread becomes a single-threaded apartment; the class has a valid
    // procedure; the window is only used for messages.
    unsafe {
        OleInitialize(None)?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance()?,
            lpszClassName: w!("perry-drag-probe"),
            ..Default::default()
        };
        RegisterClassW(&class);
        let runner = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("perry-drag-probe"),
            None,
            WINDOW_STYLE::default(),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(instance()?),
            None,
        )?;
        RUNNER.store(runner.0 as isize, Ordering::SeqCst);
    }
    Ok(())
}

pub fn run_messages() {
    let mut message = MSG::default();
    // SAFETY: the usual loop.
    unsafe {
        while GetMessageW(&mut message, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

fn instance() -> Result<HINSTANCE> {
    // SAFETY: this program itself.
    unsafe { GetModuleHandleW(None) }.map(Into::into)
}

/// Run something on the thread of the windows and wait for it.
pub fn on_ui<T: Send>(work: impl FnOnce() -> T + Send) -> T {
    let mut result = None;
    let mut work = Some(work);
    let mut run = || result = work.take().map(|work| work());
    let mut run: &mut dyn FnMut() = &mut run;
    // SAFETY: `SendMessageW` returns after the window procedure has called the closure, so the
    // pointer is valid, and only one thread uses it at a time.
    unsafe {
        SendMessageW(
            HWND(RUNNER.load(Ordering::SeqCst) as *mut _),
            WM_RUN,
            None,
            Some(LPARAM(&raw mut run as isize)),
        );
    }
    result.expect("the window of the probe is gone")
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: a plain query, 0 for the runner.
    let role = unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) };
    match message {
        WM_RUN if window.0 as isize == RUNNER.load(Ordering::SeqCst) => {
            // SAFETY: see `on_ui`; other programs do not know this number.
            unsafe { (*(lparam.0 as *mut &mut dyn FnMut()))() };
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_LBUTTONDOWN if role == Role::Source as isize => {
            if mark_quietly("press arrived in the window") {
                drag(window);
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut paint = PAINTSTRUCT::default();
            // SAFETY: begin and end belong together.
            unsafe {
                let dc = BeginPaint(window, &mut paint);
                if role == Role::Source as isize {
                    draw_card(dc);
                } else if role == Role::Deaf as isize {
                    draw_text(dc, "This window accepts nothing", 20, 50);
                }
                let _ = EndPaint(window, &paint);
            }
            LRESULT(0)
        }
        // SAFETY: what Windows gave us, unchanged.
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}

/// Show a window with its middle at `at`.
pub fn show(role: Role, at: POINT) -> std::result::Result<isize, String> {
    on_ui(|| create(role, at).map(|window| window.0 as isize)).map_err(|e| format!("window: {e}"))
}

fn create(role: Role, at: POINT) -> Result<HWND> {
    let size = match role {
        Role::Source => CARD,
        Role::Acceptor => SIZE { cx: 160, cy: 160 },
        Role::Deaf => SIZE { cx: 260, cy: 120 },
    };
    let visible = role != Role::Acceptor || VISIBLE.load(Ordering::SeqCst);
    // SAFETY: the class is registered, and this is the thread that runs its messages.
    unsafe {
        let window = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
            w!("perry-drag-probe"),
            w!("Perry drag probe"),
            WS_POPUP,
            at.x - size.cx / 2,
            at.y - size.cy / 2,
            size.cx,
            size.cy,
            None,
            None,
            Some(instance()?),
            None,
        )?;
        SetWindowLongPtrW(window, GWLP_USERDATA, role as isize);
        // with 0 the window would let clicks and drags through
        let alpha = if visible { 255 } else { 2 };
        SetLayeredWindowAttributes(window, COLORREF(0), alpha, LWA_ALPHA)?;
        if role == Role::Acceptor {
            let target: IDropTarget = Target.into();
            RegisterDragDrop(window, &target)?;
        }
        WINDOWS.with_borrow_mut(|windows| windows.push(window));
        SetWindowPos(
            window,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOACTIVATE
                | SWP_SHOWWINDOW
                | windows::Win32::UI::WindowsAndMessaging::SWP_NOMOVE
                | windows::Win32::UI::WindowsAndMessaging::SWP_NOSIZE,
        )?;
        Ok(window)
    }
}

pub fn hide_all() {
    on_ui(|| {
        WINDOWS.with_borrow(|windows| {
            for window in windows {
                // SAFETY: our own window.
                let _ = unsafe { ShowWindow(*window, SW_HIDE) };
            }
        });
    });
}

// --- the picture ---

fn draw_text(dc: HDC, text: &str, x: i32, y: i32) {
    let mut text: Vec<u16> = text.encode_utf16().collect();
    let mut rect = RECT {
        left: x,
        top: y,
        right: CARD.cx - 6,
        bottom: y + 18,
    };
    // SAFETY: a valid device context, text and rectangle.
    unsafe {
        SelectObject(dc, GetStockObject(DEFAULT_GUI_FONT));
        SetBkMode(dc, TRANSPARENT);
        DrawTextW(
            dc,
            &mut text,
            &mut rect,
            DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
        );
    }
}

/// Icon by type, name, and "+2 more".
fn draw_card(dc: HDC) {
    let (first, more) = data::headline();
    let rect = RECT {
        left: 0,
        top: 0,
        right: CARD.cx,
        bottom: CARD.cy,
    };
    let attributes = match first.size {
        Some(_) => FILE_ATTRIBUTE_NORMAL,
        None => FILE_ATTRIBUTE_DIRECTORY,
    };
    let mut info = SHFILEINFOW::default();
    // SAFETY: the structure has the stated size; the file need not exist with this flag; the
    // icon is ours to destroy.
    unsafe {
        FillRect(dc, &rect, HBRUSH(GetStockObject(WHITE_BRUSH).0));
        SHGetFileInfoW(
            &HSTRING::from(&first.name),
            attributes,
            Some(&mut info),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON | SHGFI_USEFILEATTRIBUTES,
        );
        if !info.hIcon.is_invalid() {
            let _ = DrawIconEx(dc, 8, 8, info.hIcon, 32, 32, 0, None, DI_NORMAL);
            let _ = DestroyIcon(info.hIcon);
        }
    }
    draw_text(dc, &first.name, 48, 6);
    if more > 0 {
        draw_text(dc, &format!("+{more} more"), 48, 25);
    }
}

/// The card as a picture for the shell: 32 bits with every pixel opaque.
fn card_bitmap() -> Result<HBITMAP> {
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: CARD.cx,
            biHeight: -CARD.cy,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = std::ptr::null_mut();
    // SAFETY: the section has `cx * cy` pixels of 4 bytes; GDI is done with them after the flush.
    unsafe {
        let bitmap = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0)?;
        let dc = CreateCompatibleDC(None);
        let before = SelectObject(dc, bitmap.into());
        draw_card(dc);
        let _ = GdiFlush();
        SelectObject(dc, before);
        let _ = DeleteDC(dc);
        let pixels =
            std::slice::from_raw_parts_mut(bits.cast::<u32>(), (CARD.cx * CARD.cy) as usize);
        // GDI leaves the alpha at 0
        pixels.iter_mut().for_each(|pixel| *pixel |= 0xFF00_0000);
        Ok(bitmap)
    }
}

// --- the drag out of our window ---

/// Returns when the drag is over; messages are handled meanwhile.
fn drag(window: HWND) {
    log("press arrived in the window");
    let data: IDataObject = Data::new().into();
    DATA.set(Some(data.clone()));
    if let Err(e) = set_image(&data) {
        log(format!("NO IMAGE for the drag: {e}"));
    }
    mark("DoDragDrop called");
    let source: IDropSource = Source.into();
    let mut effect = DROPEFFECT_NONE;
    // SAFETY: our own window and objects. From here on only the image is to be seen: with an
    // alpha of 0 the window lets the drag through.
    let result = unsafe {
        let _ = ReleaseCapture();
        let _ = SetLayeredWindowAttributes(window, COLORREF(0), 0, LWA_ALPHA);
        DoDragDrop(&data, &source, DROPEFFECT_COPY, &mut effect)
    };
    let result = match result {
        DRAGDROP_S_DROP => "dropped".into(),
        DRAGDROP_S_CANCEL => "cancelled".into(),
        other => format!("{other:?}"),
    };
    *lock(&RETURNED) = format!("{result}, effect {}", effects(effect));
    mark("DoDragDrop returned");
}

fn set_image(data: &IDataObject) -> Result<()> {
    let bitmap = card_bitmap()?;
    let image = SHDRAGIMAGE {
        sizeDragImage: CARD,
        ptOffset: POINT { x: 20, y: 20 },
        hbmpDragImage: bitmap,
        crColorKey: COLORREF(0xFFFF_FFFF),
    };
    // SAFETY: the shell owns the bitmap after success.
    unsafe {
        CoCreateInstance::<_, IDragSourceHelper>(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER)
            .and_then(|helper| helper.InitializeFromBitmap(&image, data))
            .inspect_err(|_| {
                let _ = DeleteObject(bitmap.into());
            })
    }
}

fn effects(effect: DROPEFFECT) -> String {
    let names: Vec<_> = [
        (DROPEFFECT_COPY, "copy"),
        (DROPEFFECT_MOVE, "move"),
        (DROPEFFECT_LINK, "link"),
    ]
    .iter()
    .filter(|(bit, _)| effect.0 & bit.0 != 0)
    .map(|(_, name)| *name)
    .collect();
    match names.is_empty() {
        true => "none".into(),
        false => names.join("+"),
    }
}

#[implement(IDropSource, Agile = false)]
struct Source;

impl IDropSource_Impl for Source_Impl {
    fn QueryContinueDrag(&self, escape: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
        mark("first QueryContinueDrag");
        if escape.as_bool() || CANCEL.load(Ordering::SeqCst) {
            mark("source cancels");
            DRAGDROP_S_CANCEL
        } else if !keys.contains(MK_LBUTTON) {
            mark("source sees the release");
            DRAGDROP_S_DROP
        } else {
            S_OK
        }
    }

    fn GiveFeedback(&self, effect: DROPEFFECT) -> HRESULT {
        if effect.0 & DROPEFFECT_COPY.0 != 0 {
            mark("a target accepts the files");
        }
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

// --- the window that accepts ---

#[implement(IDropTarget, Agile = false)]
struct Target;

/// Copy if the source allows it, nothing else.
///
/// # Safety
/// `effect` must be null or valid.
unsafe fn accept_copy(effect: *mut DROPEFFECT) -> DROPEFFECT {
    match effect.as_mut() {
        Some(effect) => {
            let allowed = *effect;
            *effect = DROPEFFECT(allowed.0 & DROPEFFECT_COPY.0);
            allowed
        }
        None => DROPEFFECT_NONE,
    }
}

impl IDropTarget_Impl for Target_Impl {
    fn DragEnter(
        &self,
        data: Ref<'_, IDataObject>,
        _: MODIFIERKEYS_FLAGS,
        _: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        // SAFETY: given by OLE for this call.
        let allowed = unsafe { accept_copy(effect) };
        if !mark_quietly("DragEnter") {
            return Ok(());
        }
        log(format!("DragEnter, the source allows {}", effects(allowed)));
        // our own drag coming back to the edge needs no reading
        let own = DATA.with_borrow(|own| own.is_some());
        if let (false, Ok(data)) = (own, data.ok()) {
            *lock(&ENTERED) = Some(read(data));
            mark("names read");
        }
        Ok(())
    }

    fn DragOver(&self, _: MODIFIERKEYS_FLAGS, _: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        // SAFETY: given by OLE for this call.
        unsafe { accept_copy(effect) };
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        mark("DragLeave");
        Ok(())
    }

    /// The drop is accepted and that is all: neither files nor contents are asked for.
    fn Drop(
        &self,
        _: Ref<'_, IDataObject>,
        _: MODIFIERKEYS_FLAGS,
        _: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        // SAFETY: given by OLE for this call.
        unsafe { accept_copy(effect) };
        mark("Drop");
        Ok(())
    }
}

/// Names and formats of a foreign drag. Contents are not asked for, files not touched.
fn read(data: &IDataObject) -> (usize, String, String) {
    let mut formats = Vec::new();
    // SAFETY: the list is filled by the source, one at a time.
    unsafe {
        if let Ok(list) = data.EnumFormatEtc(DATADIR_GET.0 as u32) {
            let mut one = [FORMATETC::default()];
            while formats.len() < 100 && list.Next(&mut one, None) == S_OK {
                formats.push(data::format_name(one[0].cfFormat));
            }
        }
    }
    // Descriptors first: a browser may start its download if it is asked for paths.
    let (kind, names) = match promised(data) {
        Some(names) if !names.is_empty() => ("promised", names),
        _ => ("by path", paths(data).unwrap_or_default()),
    };
    (
        names.len(),
        format!("{kind}: {}", names.join("; ")),
        formats.join(", "),
    )
}

/// The names in FILEGROUPDESCRIPTORW, folders included.
fn promised(data: &IDataObject) -> Option<Vec<String>> {
    // SAFETY: the block is locked while it is read, only within its size, and released.
    unsafe {
        let mut medium = data.GetData(&data::descriptor_format()).ok()?;
        let block = medium.u.hGlobal;
        let size = GlobalSize(block);
        let start = GlobalLock(block) as *const u8;
        let mut names = Vec::new();
        if !start.is_null() && size >= 4 {
            let room = (size - 4) / size_of::<FILEDESCRIPTORW>();
            let count = (start.cast::<u32>().read_unaligned() as usize).min(room);
            for index in 0..count {
                let item = start
                    .add(4 + index * size_of::<FILEDESCRIPTORW>())
                    .cast::<FILEDESCRIPTORW>()
                    .read_unaligned();
                let name = item.cFileName;
                let end = name.iter().position(|unit| *unit == 0).unwrap_or(260);
                let name = String::from_utf16_lossy(&name[..end]);
                let folder = item.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0;
                let kind = if folder { "folder" } else { "file" };
                names.push(format!("{kind} {name:?}"));
            }
        }
        let _ = GlobalUnlock(block);
        ReleaseStgMedium(&mut medium);
        Some(names)
    }
}

/// The last part of each path in CF_HDROP.
fn paths(data: &IDataObject) -> Option<Vec<String>> {
    // SAFETY: the handle is valid until the medium is released.
    unsafe {
        let wanted = data::format(CF_HDROP.0, -1, data::descriptor_format().tymed);
        let mut medium = data.GetData(&wanted).ok()?;
        let drop = HDROP(medium.u.hGlobal.0);
        let names = (0..DragQueryFileW(drop, u32::MAX, None))
            .map(|index| {
                let mut path = vec![0; DragQueryFileW(drop, index, None) as usize + 1];
                let length = DragQueryFileW(drop, index, Some(&mut path)) as usize;
                let path = String::from_utf16_lossy(&path[..length]);
                format!("{:?}", path.rsplit('\\').next().unwrap_or_default())
            })
            .collect();
        ReleaseStgMedium(&mut medium);
        Some(names)
    }
}

/// Take our drag back from the outside, as `QueryContinueDrag` can do it.
pub fn cancel_our_drag() {
    CANCEL.store(true, Ordering::SeqCst);
    let at = input::pointer();
    // `DoDragDrop` only asks when something happens
    let _ = input::move_to(POINT { x: at.x + 1, ..at });
}

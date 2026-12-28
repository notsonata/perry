//! Media Foundation. It is loaded when it is needed: some editions of Windows do not have it, and
//! Perry has to start there as well.

use std::{ffi::c_void, ptr::null_mut, sync::OnceLock};

use windows::Win32::{
    Foundation::HMODULE,
    Media::MediaFoundation::{
        IMFActivate, IMFAttributes, IMFMediaBuffer, IMFMediaSource, IMFMediaType, IMFSample,
        IMFSourceReader, MF_E_INVALIDMEDIATYPE, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_SIZE,
        MF_MT_MINIMUM_DISPLAY_APERTURE, MF_VERSION, MFMediaType_Video, MFT_CATEGORY_VIDEO_ENCODER,
        MFT_ENUM_FLAG, MFT_REGISTER_TYPE_INFO, MFVideoArea, MFVideoFormat_H264, MFVideoFormat_NV12,
    },
    System::{
        Com::CoTaskMemFree,
        LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
    },
};
use windows_core::{Error, GUID, HRESULT, HSTRING, Interface, PCSTR, PWSTR, Result, s};

use super::frame::Place;

type Make = unsafe extern "system" fn(*mut *mut c_void) -> HRESULT;

struct Functions {
    start: unsafe extern "system" fn(u32, u32) -> HRESULT,
    stop: unsafe extern "system" fn() -> HRESULT,
    buffer: unsafe extern "system" fn(u32, *mut *mut c_void) -> HRESULT,
    sample: Make,
    kind: Make,
}

/// a function of a library of the system
///
/// # Safety
/// `F` has to be the type of that function.
pub unsafe fn find<F: Copy>(library: &str, name: PCSTR) -> Result<F> {
    const { assert!(size_of::<F>() == size_of::<usize>()) };
    // SAFETY: Both names outlive the calls, and the library stays loaded. The rest is up to the
    // caller.
    unsafe {
        let library = HSTRING::from(library);
        let library: HMODULE = LoadLibraryExW(&library, None, LOAD_LIBRARY_SEARCH_SYSTEM32)?;
        let found = GetProcAddress(library, name).ok_or_else(Error::from_thread)?;
        Ok(std::mem::transmute_copy(&found))
    }
}

fn functions() -> Result<&'static Functions> {
    static FUNCTIONS: OnceLock<Result<Functions>> = OnceLock::new();
    let found = FUNCTIONS.get_or_init(|| {
        let library = "mfplat.dll";
        // SAFETY: these are their types
        unsafe {
            Ok(Functions {
                start: find(library, windows_core::s!("MFStartup"))?,
                stop: find(library, windows_core::s!("MFShutdown"))?,
                buffer: find(library, windows_core::s!("MFCreateMemoryBuffer"))?,
                sample: find(library, windows_core::s!("MFCreateSample"))?,
                kind: find(library, windows_core::s!("MFCreateMediaType"))?,
            })
        }
    });
    found.as_ref().map_err(Clone::clone)
}

/// as long as this is there
pub struct Started(());

impl Started {
    pub fn new() -> Result<Self> {
        // SAFETY: ended by `drop`
        unsafe { (functions()?.start)(MF_VERSION, 0) }.ok()?;
        Ok(Self(()))
    }
}

impl Drop for Started {
    fn drop(&mut self) {
        if let Ok(functions) = functions() {
            // SAFETY: was started
            let _ = unsafe { (functions.stop)() };
        }
    }
}

/// # Safety
/// `make` has to give a `T`.
unsafe fn made<T: Interface>(make: impl FnOnce(*mut *mut c_void) -> HRESULT) -> Result<T> {
    let mut made = null_mut();
    make(&mut made).ok()?;
    if made.is_null() {
        return Err(Error::empty());
    }
    // SAFETY: it belongs to us, and is a `T` according to the caller
    Ok(unsafe { T::from_raw(made) })
}

pub fn buffer(bytes: u32) -> Result<IMFMediaBuffer> {
    let make = functions()?.buffer;
    // SAFETY: that is what it makes
    unsafe { made(|made| make(bytes, made)) }
}

pub fn sample() -> Result<IMFSample> {
    let make = functions()?.sample;
    // SAFETY: that is what it makes
    unsafe { made(|made| make(made)) }
}

pub fn kind() -> Result<IMFMediaType> {
    let make = functions()?.kind;
    // SAFETY: that is what it makes
    unsafe { made(|made| make(made)) }
}

/// two values of 32 bits, as in the size of a picture
pub fn both(high: u32, low: u32) -> u64 {
    u64::from(high) << 32 | u64::from(low)
}

pub fn attributes() -> Result<IMFAttributes> {
    type Make = unsafe extern "system" fn(*mut *mut c_void, u32) -> HRESULT;
    // SAFETY: this is its type, and that is what it makes
    unsafe {
        let make: Make = find("mfplat.dll", s!("MFCreateAttributes"))?;
        made(|made| make(made, 4))
    }
}

/// what gives the pictures of a camera
pub fn reader(source: &IMFMediaSource, how: &IMFAttributes) -> Result<IMFSourceReader> {
    type Make = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> HRESULT;
    let name = s!("MFCreateSourceReaderFromMediaSource");
    // SAFETY: this is its type, and that is what it makes. Both outlive the call.
    unsafe {
        let make: Make = find("mfreadwrite.dll", name)?;
        made(|made| make(source.as_raw(), how.as_raw(), made))
    }
}

/// The devices with these attributes. It turns none of them on.
pub fn devices(like: &IMFAttributes) -> Result<Vec<IMFActivate>> {
    type List = unsafe extern "system" fn(*mut c_void, *mut *mut *mut c_void, *mut u32) -> HRESULT;
    // SAFETY: this is its type, and `like` outlives the call
    unsafe {
        let list: List = find("mf.dll", s!("MFEnumDeviceSources"))?;
        listed(|first, count| list(like.as_raw(), first, count))
    }
}

/// what makes H.264 of NV12
pub fn encoders(flags: MFT_ENUM_FLAG) -> Result<Vec<IMFActivate>> {
    type Kind = *const MFT_REGISTER_TYPE_INFO;
    type List = unsafe extern "system" fn(
        GUID,
        u32,
        Kind,
        Kind,
        *mut *mut *mut c_void,
        *mut u32,
    ) -> HRESULT;
    let [from, to] = [MFVideoFormat_NV12, MFVideoFormat_H264].map(|kind| MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: kind,
    });
    // SAFETY: this is its type, and both kinds outlive the call
    unsafe {
        let list: List = find("mfplat.dll", s!("MFTEnumEx"))?;
        let category = MFT_CATEGORY_VIDEO_ENCODER;
        listed(|first, count| list(category, flags.0 as u32, &from, &to, first, count))
    }
}

/// # Safety
/// `list` has to give a list of `IMFActivate`, which belongs to the caller, and how many.
unsafe fn listed(
    list: impl FnOnce(*mut *mut *mut c_void, *mut u32) -> HRESULT,
) -> Result<Vec<IMFActivate>> {
    let (mut first, mut count) = (null_mut(), 0);
    list(&mut first, &mut count).ok()?;
    if first.is_null() {
        return Ok(Vec::new());
    }
    // SAFETY: according to the caller. Each of them belongs to us now, and so does the list.
    unsafe {
        let all = std::slice::from_raw_parts(first, count as usize);
        let all = all.iter().filter(|one| !one.is_null());
        let all = all.map(|one| IMFActivate::from_raw(*one)).collect();
        CoTaskMemFree(Some(first.cast_const().cast()));
        Ok(all)
    }
}

pub fn text(of: &IMFActivate, what: &GUID) -> Option<String> {
    let (mut text, mut length) = (PWSTR::null(), 0);
    // SAFETY: both are writable, and the text belongs to us
    unsafe {
        of.GetAllocatedString(what, &mut text, &mut length).ok()?;
        let copy = String::from_utf16_lossy(text.as_wide());
        CoTaskMemFree(Some(text.0.cast_const().cast()));
        Some(copy)
    }
}

/// Where the picture is in the memory that holds it, which may be larger.
pub fn place(kind: &IMFMediaType) -> Result<Place> {
    let mut area = MFVideoArea::default();
    // SAFETY: a plain call
    let whole = unsafe { kind.GetUINT64(&MF_MT_FRAME_SIZE) }?;
    let (width, lines) = ((whole >> 32) as usize, whole as u32 as usize);
    // SAFETY: there is room for the area, which is plain data
    let is_part = unsafe {
        let size = size_of::<MFVideoArea>();
        let bytes = std::slice::from_raw_parts_mut((&raw mut area).cast(), size);
        let mut length = 0;
        let got = kind.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, bytes, Some(&mut length));
        got.is_ok() && length as usize == size
    };
    // SAFETY: a plain call
    let pitch = unsafe { kind.GetUINT32(&MF_MT_DEFAULT_STRIDE) };
    let mut place = Place {
        width,
        height: lines,
        left: 0,
        top: 0,
        pitch: pitch.map_or(width as isize, |pitch| pitch as i32 as isize),
        lines,
    };
    if is_part {
        let wrong = |_| Error::from(MF_E_INVALIDMEDIATYPE);
        place.width = usize::try_from(area.Area.cx).map_err(wrong)?;
        place.height = usize::try_from(area.Area.cy).map_err(wrong)?;
        place.left = usize::try_from(area.OffsetX.value).map_err(wrong)?;
        place.top = usize::try_from(area.OffsetY.value).map_err(wrong)?;
    }
    Ok(place)
}

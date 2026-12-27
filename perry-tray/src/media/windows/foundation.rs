//! Media Foundation. It is loaded when it is needed: some editions of Windows do not have it, and
//! Perry has to start there as well.

use std::{ffi::c_void, ptr::null_mut, sync::OnceLock};

use windows::Win32::{
    Foundation::HMODULE,
    Media::MediaFoundation::{IMFMediaBuffer, IMFMediaType, IMFSample, MF_VERSION},
    System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
};
use windows_core::{Error, HRESULT, HSTRING, Interface, PCSTR, Result};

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

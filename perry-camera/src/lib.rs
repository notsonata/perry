//! The virtual camera that programs on Windows can choose (Perry, ADR 0013).
//!
//! `MFCreateVirtualCamera` makes a camera of a class that is registered for the whole PC. The
//! camera services of Windows load this library and ask that class for pictures. They run under
//! accounts of their own, so the library has to be where these can read it, which is why it is
//! installed separately, in `%ProgramFiles%\Perry`, with `regsvr32`.
//!
//! It gets the pictures from Perry over a pipe (`camera_stream::local`) and only while a program
//! uses the camera. Without Perry there is a still picture.
//!
//! A panic here would end a service of Windows, which other cameras need as well: nothing may
//! panic.

mod waiting;

#[cfg(windows)]
mod activate;
#[cfg(windows)]
mod install;
#[cfg(windows)]
mod pipe;
#[cfg(windows)]
mod source;
#[cfg(windows)]
mod stream;
#[cfg(all(test, windows))]
mod tests;

#[cfg(windows)]
mod exports {
    use std::ffi::c_void;

    use windows::Win32::{
        Foundation::{CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_POINTER, S_FALSE, S_OK},
        System::Com::{IClassFactory, IClassFactory_Impl},
    };
    use windows_core::{
        BOOL, ComObjectInterface, Error, GUID, HRESULT, IUnknown, Interface, Ref, Result, implement,
    };

    use crate::{activate::Activate, install};

    pub const CLASS: GUID = GUID::from_u128(camera_stream::local::CLASS);

    #[implement(IClassFactory)]
    struct Factory;

    impl IClassFactory_Impl for Factory_Impl {
        fn CreateInstance(
            &self,
            outer: Ref<IUnknown>,
            iid: *const GUID,
            object: *mut *mut c_void,
        ) -> Result<()> {
            if iid.is_null() || object.is_null() {
                return Err(Error::from(E_POINTER));
            }
            // SAFETY: checked above
            unsafe { *object = std::ptr::null_mut() };
            if outer.is_some() {
                return Err(Error::from(CLASS_E_NOAGGREGATION));
            }
            let activate = Activate::create()?;
            // SAFETY: both pointers were checked
            unsafe { activate.query(iid, object) }.ok()
        }

        fn LockServer(&self, _: BOOL) -> Result<()> {
            Ok(())
        }
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn DllGetClassObject(
        class: *const GUID,
        iid: *const GUID,
        object: *mut *mut c_void,
    ) -> HRESULT {
        if class.is_null() || iid.is_null() || object.is_null() {
            return E_POINTER;
        }
        // SAFETY: checked above
        unsafe { *object = std::ptr::null_mut() };
        // SAFETY: checked above
        if unsafe { *class } != CLASS {
            return CLASS_E_CLASSNOTAVAILABLE;
        }
        let factory = windows_core::ComObject::new(Factory);
        let factory: windows_core::InterfaceRef<IClassFactory> = factory.as_interface_ref();
        // SAFETY: both pointers were checked
        unsafe { factory.query(iid, object) }
    }

    /// Never: a thread of a stream may be about to end.
    #[unsafe(no_mangle)]
    extern "system" fn DllCanUnloadNow() -> HRESULT {
        S_FALSE
    }

    /// called by `regsvr32`, which has to be elevated
    #[unsafe(no_mangle)]
    extern "system" fn DllRegisterServer() -> HRESULT {
        install::install().map_or_else(|e| e.code(), |()| S_OK)
    }

    #[unsafe(no_mangle)]
    extern "system" fn DllUnregisterServer() -> HRESULT {
        install::uninstall().map_or_else(|e| e.code(), |()| S_OK)
    }
}

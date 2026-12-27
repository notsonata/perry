//! What the camera services create first: it carries what they want to tell the camera, and makes
//! it.

use std::ffi::c_void;

use windows::Win32::{
    Foundation::E_POINTER,
    Media::MediaFoundation::{
        IMFActivate, IMFActivate_Impl, IMFAttributes, IMFAttributes_Impl, IMFMediaSource2,
        MF_ATTRIBUTE_TYPE, MF_ATTRIBUTES_MATCH_TYPE, MFCreateAttributes,
        MFT_TRANSFORM_CLSID_Attribute,
    },
    System::Com::StructuredStorage::PROPVARIANT,
};
use windows_core::{BOOL, Error, GUID, IUnknown, Interface, PCWSTR, PWSTR, Ref, Result, implement};

use crate::{exports::CLASS, source::Source};

#[implement(IMFActivate)]
pub struct Activate {
    attributes: IMFAttributes,
    source: IMFMediaSource2,
}

/// an empty collection
pub fn attributes() -> Result<IMFAttributes> {
    let mut attributes = None;
    // SAFETY: a plain call
    unsafe { MFCreateAttributes(&mut attributes, 8) }?;
    attributes.ok_or_else(|| Error::from(E_POINTER))
}

impl Activate {
    pub fn create() -> Result<IMFActivate> {
        let attributes = attributes()?;
        // SAFETY: both outlive the call
        unsafe { attributes.SetGUID(&MFT_TRANSFORM_CLSID_Attribute, &CLASS) }?;
        let source = Source::create()?;
        Ok(Self { attributes, source }.into())
    }
}

impl IMFActivate_Impl for Activate_Impl {
    fn ActivateObject(&self, iid: *const GUID, object: *mut *mut c_void) -> Result<()> {
        if iid.is_null() || object.is_null() {
            return Err(Error::from(E_POINTER));
        }
        // SAFETY: both were checked, and `query` sets the object in any case
        unsafe { self.source.query(iid, object) }.ok()
    }

    fn ShutdownObject(&self) -> Result<()> {
        Ok(())
    }

    fn DetachObject(&self) -> Result<()> {
        Ok(())
    }
}

/// Everything goes to the collection.
macro_rules! delegate {
    ($($name:ident($($argument:ident: $kind:ty),*) $(-> $result:ty)?;)*) => {
        #[allow(clippy::not_unsafe_ptr_arg_deref)]
        impl IMFAttributes_Impl for Activate_Impl {
            $(fn $name(&self, $($argument: $kind),*) -> Result<delegate!(@ $($result)?)> {
                // SAFETY: the arguments are those of the caller, for the same method
                unsafe { delegate!(@@ $name self, $($argument),*) }
            })*

            fn GetItem(&self, key: *const GUID, value: *mut PROPVARIANT) -> Result<()> {
                // SAFETY: as above
                unsafe { self.attributes.GetItem(key, Some(value)) }
            }

            fn Compare(
                &self,
                theirs: Ref<IMFAttributes>,
                kind: MF_ATTRIBUTES_MATCH_TYPE,
            ) -> Result<BOOL> {
                // SAFETY: as above
                unsafe { self.attributes.Compare(theirs.as_ref(), kind) }
            }

            fn GetString(
                &self,
                key: *const GUID,
                value: PWSTR,
                size: u32,
                length: *mut u32,
            ) -> Result<()> {
                let get = Interface::vtable(&self.attributes).GetString;
                // SAFETY: as above
                unsafe { get(self.attributes.as_raw(), key, value, size, length) }.ok()
            }

            fn GetBlob(
                &self,
                key: *const GUID,
                bytes: *mut u8,
                size: u32,
                length: *mut u32,
            ) -> Result<()> {
                let get = Interface::vtable(&self.attributes).GetBlob;
                // SAFETY: as above
                unsafe { get(self.attributes.as_raw(), key, bytes, size, length) }.ok()
            }

            fn GetUnknown(
                &self,
                key: *const GUID,
                iid: *const GUID,
                object: *mut *mut c_void,
            ) -> Result<()> {
                let get = Interface::vtable(&self.attributes).GetUnknown;
                // SAFETY: as above
                unsafe { get(self.attributes.as_raw(), key, iid, object) }.ok()
            }

            fn SetBlob(&self, key: *const GUID, bytes: *const u8, size: u32) -> Result<()> {
                let set = Interface::vtable(&self.attributes).SetBlob;
                // SAFETY: as above
                unsafe { set(self.attributes.as_raw(), key, bytes, size) }.ok()
            }

            fn SetString(&self, key: *const GUID, value: &PCWSTR) -> Result<()> {
                // SAFETY: as above
                unsafe { self.attributes.SetString(key, *value) }
            }

            fn SetUnknown(&self, key: *const GUID, value: Ref<IUnknown>) -> Result<()> {
                // SAFETY: as above
                unsafe { self.attributes.SetUnknown(key, value.as_ref()) }
            }

            fn GetItemByIndex(
                &self,
                index: u32,
                key: *mut GUID,
                value: *mut PROPVARIANT,
            ) -> Result<()> {
                // SAFETY: as above
                unsafe { self.attributes.GetItemByIndex(index, key, Some(value)) }
            }

            fn CopyAllItems(&self, to: Ref<IMFAttributes>) -> Result<()> {
                // SAFETY: as above
                unsafe { self.attributes.CopyAllItems(to.as_ref()) }
            }
        }
    };
    (@) => { () };
    (@ $result:ty) => { $result };
    (@@ $name:ident $self:ident, $($argument:ident),*) => {
        $self.attributes.$name($($argument),*)
    };
}

delegate! {
    GetItemType(key: *const GUID) -> MF_ATTRIBUTE_TYPE;
    CompareItem(key: *const GUID, value: *const PROPVARIANT) -> BOOL;
    GetUINT32(key: *const GUID) -> u32;
    GetUINT64(key: *const GUID) -> u64;
    GetDouble(key: *const GUID) -> f64;
    GetGUID(key: *const GUID) -> GUID;
    GetStringLength(key: *const GUID) -> u32;
    GetAllocatedString(key: *const GUID, value: *mut PWSTR, length: *mut u32);
    GetBlobSize(key: *const GUID) -> u32;
    GetAllocatedBlob(key: *const GUID, bytes: *mut *mut u8, length: *mut u32);
    SetItem(key: *const GUID, value: *const PROPVARIANT);
    DeleteItem(key: *const GUID);
    DeleteAllItems();
    SetUINT32(key: *const GUID, value: u32);
    SetUINT64(key: *const GUID, value: u64);
    SetDouble(key: *const GUID, value: f64);
    SetGUID(key: *const GUID, value: *const GUID);
    LockStore();
    UnlockStore();
    GetCount() -> u32;
}

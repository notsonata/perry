//! Which devices there are.

use perry_tray::control::VirtualMicrophone;
use windows::Win32::{
    Devices::FunctionDiscovery::PKEY_Device_FriendlyName,
    Media::Audio::{
        DEVICE_STATE_ACTIVE, EDataFlow, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
        eCapture, eConsole, eRender,
    },
    System::Com::{
        CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, STGM_READ,
        StructuredStorage::PropVariantToStringAlloc,
    },
};
use windows_core::{PWSTR, Result};

/// Used on a thread that has started COM.
pub fn devices() -> Result<IMMDeviceEnumerator> {
    // SAFETY: COM was started on this thread
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}

/// The one that is chosen in Settings. An error if there is none.
pub fn default_device(flow: EDataFlow) -> Result<(IMMDevice, String)> {
    // SAFETY: a plain call
    let device = unsafe { devices()?.GetDefaultAudioEndpoint(flow, eConsole) }?;
    let id = id(&device)?;
    Ok((device, id))
}

/// does not change, and no other device has it
pub fn id(device: &IMMDevice) -> Result<String> {
    // SAFETY: a plain call, whose text is ours
    unsafe { device.GetId().map(|text| take(text)) }
}

/// Copies a text of the system and frees it.
///
/// # Safety
/// It has to be one that the caller has to free, or null.
unsafe fn take(text: PWSTR) -> String {
    if text.is_null() {
        return String::new();
    }
    // SAFETY: see above
    unsafe {
        let copy = String::from_utf16_lossy(text.as_wide());
        CoTaskMemFree(Some(text.0.cast()));
        copy
    }
}

/// what programs call it
fn name(device: &IMMDevice) -> Result<String> {
    // SAFETY: plain calls; the value outlives the one that reads it, and the text is ours
    unsafe {
        let value = device
            .OpenPropertyStore(STGM_READ)?
            .GetValue(&PKEY_Device_FriendlyName)?;
        PropVariantToStringAlloc(&value).map(|text| take(text))
    }
}

/// those that are plugged in and turned on
fn all(flow: EDataFlow) -> Result<Vec<IMMDevice>> {
    // SAFETY: plain calls
    unsafe {
        let all = devices()?.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)?;
        (0..all.GetCount()?).map(|i| all.Item(i)).collect()
    }
}

/// which virtual microphone a device with this name belongs to, on either side
fn kind(name: &str) -> Option<VirtualMicrophone> {
    // whatever Windows puts before it
    if name.contains(usb_microphone::PRODUCT) {
        return Some(VirtualMicrophone::PerryOnWindows);
    }
    if name.contains("Steam Streaming Microphone") {
        return Some(VirtualMicrophone::Steam);
    }
    // there may be others, such as "CABLE In 16ch"
    let is_cable = name.contains("(VB-Audio Virtual Cable)")
        && (name.starts_with("CABLE Input") || name.starts_with("CABLE Output"));
    is_cable.then_some(VirtualMicrophone::Cable)
}

/// that of Perry, if programs can choose it
pub fn own_microphone() -> Option<IMMDevice> {
    let is_own = |device: &IMMDevice| {
        name(device).is_ok_and(|name| kind(&name) == Some(VirtualMicrophone::PerryOnWindows))
    };
    all(eCapture).ok()?.into_iter().find(is_own)
}

/// a virtual microphone
pub struct Virtual {
    pub kind: VirtualMicrophone,
    /// what is played on this is what programs hear
    pub speaker: IMMDevice,
    /// what programs listen to
    pub microphone: IMMDevice,
}

/// The one that programs here should choose if there is none of Perry. VB-CABLE was installed for this, while Steam
/// brings its own for something else.
pub fn virtual_microphone() -> Result<Option<Virtual>> {
    let sides = |flow| -> Result<Vec<_>> {
        let all = all(flow)?.into_iter();
        // one may be gone meanwhile
        Ok(all
            .filter_map(|device| Some((kind(&name(&device).ok()?)?, device)))
            .collect())
    };
    let (speakers, microphones) = (sides(eRender)?, sides(eCapture)?);
    let find = |all: &[(VirtualMicrophone, IMMDevice)], kind| {
        all.iter().find(|(k, _)| *k == kind).map(|(_, d)| d.clone())
    };
    let found = [VirtualMicrophone::Cable, VirtualMicrophone::Steam]
        .into_iter()
        .find_map(|kind| {
            Some(Virtual {
                kind,
                speaker: find(&speakers, kind)?,
                microphone: find(&microphones, kind)?,
            })
        });
    Ok(found)
}

/// The microphone that is chosen in Settings, or another one if that is a virtual one.
pub fn microphone() -> Result<Option<(IMMDevice, String)>> {
    let is_real = |device: &IMMDevice| name(device).is_ok_and(|name| kind(&name).is_none());
    let chosen = default_device(eCapture).ok();
    if let Some(chosen) = chosen.filter(|(device, _)| is_real(device)) {
        return Ok(Some(chosen));
    }
    let other = all(eCapture)?.into_iter().find(is_real);
    other
        .map(|device| Ok((device.clone(), id(&device)?)))
        .transpose()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::windows::Com;

    #[test]
    fn the_sides_of_a_virtual_microphone_are_known_by_name() {
        for (name, is) in [
            (
                "Speakers (Steam Streaming Microphone)",
                Some(VirtualMicrophone::Steam),
            ),
            (
                VirtualMicrophone::Steam.name(),
                Some(VirtualMicrophone::Steam),
            ),
            (
                "CABLE Input (VB-Audio Virtual Cable)",
                Some(VirtualMicrophone::Cable),
            ),
            (
                VirtualMicrophone::Cable.name(),
                Some(VirtualMicrophone::Cable),
            ),
            (
                VirtualMicrophone::PerryOnWindows.name(),
                Some(VirtualMicrophone::PerryOnWindows),
            ),
            (
                "Mikrofon (2- Perry Microphone)",
                Some(VirtualMicrophone::PerryOnWindows),
            ),
            ("CABLE In 16ch (VB-Audio Virtual Cable)", None),
            ("Speakers (Steam Streaming Speakers)", None),
            ("Microphone (USB Headset)", None),
        ] {
            assert_eq!(kind(name), is, "{name}");
        }
    }

    #[test]
    #[ignore = "shows which microphones there are"]
    fn microphones_can_be_found() {
        let _com = Com::start().unwrap();
        let real = microphone().unwrap();
        println!("real: {:?}", real.map(|(device, _)| name(&device)));
        let found = virtual_microphone().unwrap();
        println!("virtual: {:?}", found.map(|found| found.kind));
    }
}

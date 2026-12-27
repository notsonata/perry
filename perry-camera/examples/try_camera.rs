//! Tries the installed virtual camera on a PC (ADR 0013).
//!
//! ```text
//! try_camera show [seconds]    make it available to programs for a while
//! try_camera list              the cameras that programs see
//! try_camera formats <name>    what programs get that use DirectShow
//! try_camera look <name> [file.pgm]
//!                              use one whose name contains this: how many pictures per second,
//!                              and the brightness of the last one as an image
//! ```

#[cfg(not(windows))]
fn main() {
    eprintln!("only on Windows");
}

#[cfg(windows)]
fn main() -> windows_core::Result<()> {
    windows_only::main()
}

#[cfg(windows)]
mod windows_only {
    use std::{
        io::Write,
        time::{Duration, Instant},
    };

    use camera_stream::local::CLASS;
    use windows::Win32::{
        Media::{
            DirectShow::{IAMStreamConfig, IBaseFilter, ICreateDevEnum},
            MediaFoundation::*,
        },
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
                CoTaskMemFree, StructuredStorage::IPropertyBag,
            },
            Variant::VARIANT,
        },
    };
    use windows_core::{BSTR, GUID, HSTRING, Interface, PWSTR, Result, w};

    pub fn main() -> Result<()> {
        let arguments: Vec<_> = std::env::args().skip(1).collect();
        let arguments: Vec<_> = arguments.iter().map(String::as_str).collect();
        // SAFETY: plain calls
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
            MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
        }
        match arguments[..] {
            ["show"] => show(60),
            ["show", seconds] => show(seconds.parse().expect("a number")),
            ["list"] => {
                for (name, _) in cameras()? {
                    println!("{name}");
                }
                Ok(())
            }
            ["formats", name] => formats(name),
            ["look", name] => look(name, None),
            ["look", name, file] => look(name, Some(file)),
            _ => {
                eprintln!("show [seconds] | list | formats <name> | look <name> [file.pgm]");
                std::process::exit(2);
            }
        }
    }

    fn show(seconds: u64) -> Result<()> {
        let class = HSTRING::from(format!("{{{:?}}}", GUID::from_u128(CLASS)));
        // SAFETY: plain calls with values that outlive them
        unsafe {
            let camera = MFCreateVirtualCamera(
                MFVirtualCameraType_SoftwareCameraSource,
                MFVirtualCameraLifetime_Session,
                MFVirtualCameraAccess_CurrentUser,
                w!("Perry test"),
                &class,
                None,
            )?;
            println!("made");
            let start = Instant::now();
            camera.Start(None)?;
            println!("there after {:?}, for {seconds} s", start.elapsed());
            std::thread::sleep(Duration::from_secs(seconds));
            camera.Remove()?;
        }
        println!("removed");
        Ok(())
    }

    fn cameras() -> Result<Vec<(String, IMFActivate)>> {
        let mut found = Vec::new();
        // SAFETY: the list is read once and freed, and each of its items is taken
        unsafe {
            let mut wanted = None;
            MFCreateAttributes(&mut wanted, 1)?;
            let wanted = wanted.expect("attributes");
            wanted.SetGUID(
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
            )?;
            let (mut list, mut count) = (std::ptr::null_mut(), 0);
            MFEnumDeviceSources(&wanted, &mut list, &mut count)?;
            for i in 0..count as usize {
                let Some(camera) = list.add(i).read() else {
                    continue;
                };
                let (mut name, mut length) = (PWSTR::null(), 0);
                camera.GetAllocatedString(
                    &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME,
                    &mut name,
                    &mut length,
                )?;
                found.push((String::from_utf16_lossy(name.as_wide()), camera));
                CoTaskMemFree(Some(name.as_ptr().cast()));
            }
            CoTaskMemFree(Some(list.cast()));
        }
        Ok(found)
    }

    fn formats(wanted: &str) -> Result<()> {
        // SAFETY: plain calls; each format is freed after it was read
        unsafe {
            let devices: ICreateDevEnum =
                CoCreateInstance(&CLSID_SystemDeviceEnum, None, CLSCTX_INPROC_SERVER)?;
            let mut list = None;
            devices.CreateClassEnumerator(&CLSID_VideoInputDeviceCategory, &mut list, 0)?;
            let list = list.expect("no camera");
            let mut found = [None];
            while list.Next(&mut found, None).is_ok() {
                let Some(device) = found[0].take() else {
                    break;
                };
                let about: IPropertyBag = device.BindToStorage(None, None)?;
                let mut name = VARIANT::default();
                about.Read(w!("FriendlyName"), &mut name, None)?;
                let name = BSTR::try_from(&name)?.to_string();
                println!("{name}");
                if !name.contains(wanted) {
                    continue;
                }
                let filter: IBaseFilter = device.BindToObject(None, None)?;
                let pins = filter.EnumPins()?;
                let mut pin = [None];
                while pins.Next(&mut pin, None).is_ok() {
                    let Some(Ok(pin)) = pin[0].take().map(|pin| pin.cast::<IAMStreamConfig>())
                    else {
                        break;
                    };
                    let (mut count, mut size) = (0, 0);
                    pin.GetNumberOfCapabilities(&mut count, &mut size)?;
                    let mut limits = vec![0; size as usize];
                    for i in 0..count {
                        let mut kind = std::ptr::null_mut();
                        pin.GetStreamCaps(i, &mut kind, limits.as_mut_ptr())?;
                        let about = &*kind;
                        let start = about.subtype.data1.to_le_bytes();
                        let subtype = String::from_utf8_lossy(&start).into_owned();
                        if about.formattype == FORMAT_VideoInfo && !about.pbFormat.is_null() {
                            let video = &*about.pbFormat.cast::<VIDEOINFOHEADER>();
                            let (width, height) =
                                (video.bmiHeader.biWidth, video.bmiHeader.biHeight);
                            println!("  {subtype} {width} x {height}");
                        } else {
                            println!("  {subtype} {:?}", about.formattype);
                        }
                        CoTaskMemFree(Some(about.pbFormat.cast()));
                        CoTaskMemFree(Some(kind.cast()));
                    }
                }
            }
        }
        Ok(())
    }

    fn look(wanted: &str, file: Option<&str>) -> Result<()> {
        let cameras = cameras()?;
        let camera = cameras.iter().find(|(name, _)| name.contains(wanted));
        let (name, camera) = camera.expect("no camera of that name");
        // SAFETY: plain calls, and the memory is used while it is locked
        unsafe {
            let source: IMFMediaSource = camera.ActivateObject()?;
            let reader = MFCreateSourceReaderFromMediaSource(&source, None)?;
            let kind = reader.GetCurrentMediaType(0)?;
            let size = kind.GetUINT64(&MF_MT_FRAME_SIZE)?;
            let (width, height) = ((size >> 32) as usize, size as u32 as usize);
            let format = kind.GetGUID(&MF_MT_SUBTYPE)?;
            println!(
                "{name}: {width} x {height}, NV12: {}",
                format == MFVideoFormat_NV12
            );
            let (mut count, mut start, mut brightness) = (0, Instant::now(), Vec::new());
            while count < 91 {
                let (mut flags, mut sample) = (0, None);
                reader.ReadSample(0, 0, None, Some(&mut flags), None, Some(&mut sample))?;
                let Some(sample) = sample else {
                    println!("no picture, flags {flags}");
                    continue;
                };
                if count == 0 {
                    println!("the first picture after {:?}", start.elapsed());
                    start = Instant::now();
                }
                count += 1;
                let buffer = sample.ConvertToContiguousBuffer()?;
                let (mut bytes, mut length) = (std::ptr::null_mut(), 0);
                buffer.Lock(&mut bytes, None, Some(&mut length))?;
                let length = (width * height).min(length as usize);
                brightness = std::slice::from_raw_parts(bytes, length).to_vec();
                buffer.Unlock()?;
            }
            println!("{:.1} per second", 90. / start.elapsed().as_secs_f64());
            source.Shutdown()?;
            if let Some(file) = file {
                let mut file = std::fs::File::create(file)?;
                writeln!(file, "P5 {width} {height} 255")?;
                file.write_all(&brightness)?;
            }
        }
        Ok(())
    }
}

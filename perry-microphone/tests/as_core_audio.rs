//! Loads the built plug-in as Core Audio does, in this process, and asks it for everything. The
//! sound of the computer is not used.
#![cfg(target_os = "macos")]

use std::{
    ffi::c_void,
    fs, iter,
    path::PathBuf,
    ptr,
    sync::{
        LazyLock, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
    thread,
    time::Duration,
};

use objc2_core_audio::*;
use objc2_core_audio_types::*;
use objc2_core_foundation::*;

#[path = "../src/abi.rs"]
#[allow(dead_code)]
mod abi;
use abi::{Cycle, Driver, Host, Interface, Status};

const PLUG_IN: u32 = 1;
const MICROPHONE: u32 = 2;
const MICROPHONE_STREAM: u32 = 3;
const PLAYED: u32 = 4;
const PLAYED_STREAM: u32 = 5;
const OBJECTS: [u32; 5] = [
    PLUG_IN,
    MICROPHONE,
    MICROPHONE_STREAM,
    PLAYED,
    PLAYED_STREAM,
];

const GLOBAL: u32 = kAudioObjectPropertyScopeGlobal;
const INPUT: u32 = kAudioObjectPropertyScopeInput;
const OUTPUT: u32 = kAudioObjectPropertyScopeOutput;

const READ: u32 = AudioServerPlugInIOOperation::ReadInput.0;
const WRITE: u32 = AudioServerPlugInIOOperation::WriteMix.0;

/// what the plug-in has told the host
static CHANGES: AtomicUsize = AtomicUsize::new(0);
static HOST: HostTable = HostTable(Host {
    properties_changed: changed,
    copy_from_storage: ptr::null(),
    write_to_storage: ptr::null(),
    delete_from_storage: ptr::null(),
    request_device_configuration_change: ptr::null(),
});
struct HostTable(Host);
// SAFETY: it is never written to
unsafe impl Sync for HostTable {}

unsafe extern "C" fn changed(
    host: *const Host,
    object: u32,
    count: u32,
    _: *const AudioObjectPropertyAddress,
) -> Status {
    assert!(ptr::eq(host, &HOST.0) && OBJECTS.contains(&object) && count == 1);
    CHANGES.fetch_add(1, Relaxed);
    0
}

#[derive(Clone, Copy)]
struct Loaded(Driver);
// SAFETY: the plug-in can be used from every thread, as Core Audio does
unsafe impl Send for Loaded {}
// SAFETY: see above
unsafe impl Sync for Loaded {}

/// There is one plug-in for the whole process, so the tests take turns.
fn loaded() -> (Loaded, MutexGuard<'static, ()>) {
    static LOADED: LazyLock<Loaded> = LazyLock::new(load);
    static TURN: Mutex<()> = Mutex::new(());
    let turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
    (*LOADED, turn)
}

fn uuid(text: &'static str) -> CFRetained<CFUUID> {
    CFUUID::from_string(None, Some(&CFString::from_static_str(text))).unwrap()
}

fn library() -> PathBuf {
    let test = std::env::current_exe().unwrap();
    test.with_file_name("libperry_microphone.dylib")
}

/// Makes the bundle as `scripts/macos/build-app.sh` does, and goes the way of Core Audio.
fn load() -> Loaded {
    let folder = tempfile::tempdir().unwrap();
    let bundle = folder.path().join("Perry Microphone.driver");
    let contents = bundle.join("Contents");
    fs::create_dir_all(contents.join("MacOS")).unwrap();
    fs::copy(library(), contents.join("MacOS/PerryMicrophone")).unwrap();
    let info = include_str!("../Info.plist.in").replace("@VERSION@", env!("CARGO_PKG_VERSION"));
    fs::write(contents.join("Info.plist"), info).unwrap();

    let url = CFURL::from_directory_path(&bundle).unwrap();
    let plug_in = CFPlugIn::new(None, Some(&url)).expect("not a plug-in");
    let kind = uuid("443ABAB8-E7B3-491A-B985-BEB9187030DB");
    let factories =
        CFPlugIn::find_factories_for_plug_in_type_in_plug_in(Some(&kind), Some(&plug_in)).unwrap();
    assert_eq!(factories.count(), 1);
    // SAFETY: the list has a UUID, which is there as long as the list
    let factory = unsafe { &*factories.value_at_index(0).cast::<CFUUID>() };
    let unknown = CFPlugInInstance::create(None, Some(factory), Some(factory));
    assert!(unknown.is_null(), "only one type is made");
    let made = CFPlugInInstance::create(None, Some(factory), Some(&kind));
    assert!(!made.is_null(), "the library cannot be loaded");

    let driver: Driver = made.cast_const().cast();
    let mut interface = ptr::null_mut();
    let wanted = uuid("EEA5773D-CC43-49F1-8E00-8F96E7D23B17").uuid_bytes();
    let known = uuid("00000000-0000-0000-C000-000000000046").uuid_bytes();
    // SAFETY: `made` is a COM object with the interface of `abi`; all pointers are right
    unsafe {
        let functions = &**driver;
        let query = functions.query_interface;
        assert_ne!(query(made, kind.uuid_bytes(), &mut interface), 0);
        assert!(interface.is_null());
        assert_ne!(query(made, wanted, ptr::null_mut()), 0);
        assert_eq!(query(made, known, &mut interface), 0);
        assert_eq!(query(made, wanted, &mut interface), 0);
        assert_eq!(interface, made);
        assert_eq!((functions.release)(made), 2);
        assert_eq!((functions.add_ref)(made), 3);
        (functions.release)(made);
        (functions.release)(made);
        assert_eq!((functions.initialize)(driver, &HOST.0), 0);
    }
    // it has to stay loaded, as the driver is in it
    std::mem::forget(plug_in);
    Loaded(driver)
}

fn address(selector: u32, scope: u32) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: scope,
        mElement: kAudioObjectPropertyElementMain,
    }
}

const GUARD: u8 = 0xA5;

impl Loaded {
    fn functions(&self) -> &Interface {
        // SAFETY: the driver points to its functions for as long as the process runs
        unsafe { &**self.0 }
    }

    fn has(&self, object: u32, address: AudioObjectPropertyAddress) -> bool {
        // SAFETY: the address is there for the call
        unsafe { (self.functions().has_property)(self.0, object, 0, &address) != 0 }
    }

    fn size(&self, object: u32, address: AudioObjectPropertyAddress) -> Result<usize, Status> {
        let mut size = 77;
        // SAFETY: all pointers are there for the call
        let status = unsafe {
            let get = self.functions().get_property_data_size;
            get(self.0, object, 0, &address, 0, ptr::null(), &mut size)
        };
        (status == 0).then_some(size as usize).ok_or(status)
    }

    /// With exactly this much room, after which nothing may be written.
    fn data(
        &self,
        object: u32,
        address: AudioObjectPropertyAddress,
        room: usize,
    ) -> Result<Vec<u8>, Status> {
        // what `uidd` asks with
        let uid = CFString::from_static_str("io.github.notsonata.perry.microphone.in");
        let uid: *const CFString = &*uid;
        let mut data = vec![GUARD; room + 64];
        let mut size = 77;
        // SAFETY: all pointers are there for the call, and there is as much room as is said
        let status = unsafe {
            (self.functions().get_property_data)(
                self.0,
                object,
                0,
                &address,
                size_of_val(&uid) as u32,
                (&raw const uid).cast(),
                room as u32,
                &mut size,
                data.as_mut_ptr().cast(),
            )
        };
        assert!(data[room..].iter().all(|byte| *byte == GUARD));
        if status != 0 {
            assert!(data.iter().all(|byte| *byte == GUARD), "written anyway");
            return Err(status);
        }
        assert!(size as usize <= room);
        assert!(data[size as usize..].iter().all(|byte| *byte == GUARD));
        data.truncate(size as usize);
        Ok(data)
    }

    fn get(&self, object: u32, selector: u32, scope: u32) -> Vec<u8> {
        let address = address(selector, scope);
        let size = self.size(object, address).unwrap();
        self.data(object, address, size).unwrap()
    }

    fn numbers(&self, object: u32, selector: u32, scope: u32) -> Vec<u32> {
        let data = self.get(object, selector, scope);
        let (numbers, rest) = data.as_chunks();
        assert_eq!(rest, []);
        numbers.iter().map(|n| u32::from_ne_bytes(*n)).collect()
    }

    fn text(&self, object: u32, selector: u32) -> String {
        let data = self.get(object, selector, GLOBAL);
        let text = usize::from_ne_bytes(data.try_into().unwrap()) as *mut CFString;
        // SAFETY: whoever asks owns the string
        unsafe { CFRetained::from_raw(ptr::NonNull::new(text).unwrap()) }.to_string()
    }

    fn set<T>(&self, object: u32, selector: u32, value: T) -> Status {
        let address = address(selector, GLOBAL);
        let size = size_of::<T>() as u32;
        // SAFETY: the value is there for the call
        unsafe {
            (self.functions().set_property_data)(
                self.0,
                object,
                0,
                &address,
                0,
                ptr::null(),
                size,
                (&raw const value).cast(),
            )
        }
    }

    fn is_settable(&self, object: u32, address: AudioObjectPropertyAddress) -> Result<u8, Status> {
        let mut answer = 77;
        // SAFETY: all pointers are there for the call
        let status = unsafe {
            (self.functions().is_property_settable)(self.0, object, 0, &address, &mut answer)
        };
        (status == 0).then_some(answer).ok_or(status)
    }

    fn start(&self, device: u32, client: u32) -> Status {
        // SAFETY: a plain call
        unsafe { (self.functions().start_io)(self.0, device, client) }
    }

    fn stop(&self, device: u32, client: u32) -> Status {
        // SAFETY: a plain call
        unsafe { (self.functions().stop_io)(self.0, device, client) }
    }

    fn runs(&self, device: u32) -> bool {
        self.numbers(device, kAudioDevicePropertyDeviceIsRunning, GLOBAL) == [1]
    }

    fn time(&self, device: u32) -> (f64, u64, u64) {
        let mut out = (0., 0, 0);
        // SAFETY: there is room for all three
        let status = unsafe {
            let ask = self.functions().get_zero_time_stamp;
            ask(self.0, device, 1, &mut out.0, &mut out.1, &mut out.2)
        };
        assert_eq!(status, 0);
        out
    }

    /// one operation, with all calls around it
    fn io(
        &self,
        device: u32,
        stream: u32,
        client: u32,
        operation: u32,
        at: f64,
        frames: &mut [[f32; 2]],
    ) -> Status {
        // the other time is a trap
        let (input, output) = match operation {
            READ => (at, at + 5000.),
            _ => (at - 5000., at),
        };
        let stamp = |time| AudioTimeStamp {
            mSampleTime: time,
            mHostTime: 0,
            mRateScalar: 1.,
            mWordClockTime: 0,
            // SAFETY: plain numbers
            mSMPTETime: unsafe { std::mem::zeroed() },
            mFlags: AudioTimeStampFlags::SampleTimeValid,
            mReserved: 0,
        };
        let cycle = Cycle {
            counter: 1,
            nominal_frames: frames.len() as u32,
            current_time: stamp(at),
            input_time: stamp(input),
            output_time: stamp(output),
            main_host_ticks_per_frame: 500.,
            device_host_ticks_per_frame: 500.,
        };
        let count = frames.len() as u32;
        let functions = self.functions();
        // SAFETY: the cycle and the frames are there for the calls
        unsafe {
            let begin = functions.begin_io_operation;
            begin(self.0, device, client, operation, count, &cycle);
            let done = (functions.do_io_operation)(
                self.0,
                device,
                stream,
                client,
                operation,
                count,
                &cycle,
                frames.as_mut_ptr().cast(),
                ptr::null_mut(),
            );
            let end = functions.end_io_operation;
            end(self.0, device, client, operation, count, &cycle);
            done
        }
    }

    fn play(&self, at: f64, frames: &[[f32; 2]]) {
        let mut buffer = frames.to_vec();
        let status = self.io(PLAYED, PLAYED_STREAM, 7, WRITE, at, &mut buffer);
        assert_eq!(status, 0);
        assert_eq!(buffer, frames, "what is played stays as it is");
    }

    fn record(&self, client: u32, at: f64, count: usize) -> Vec<[f32; 2]> {
        // what was in the buffer before may not stay
        let mut buffer = vec![[9.; 2]; count];
        let status = self.io(MICROPHONE, MICROPHONE_STREAM, client, READ, at, &mut buffer);
        assert_eq!(status, 0);
        buffer
    }
}

/// all that Core Audio is known to ask for, and some that are not there
fn selectors() -> Vec<u32> {
    let mut all = vec![
        kAudioObjectPropertyBaseClass,
        kAudioObjectPropertyClass,
        kAudioObjectPropertyOwner,
        kAudioObjectPropertyName,
        kAudioObjectPropertyModelName,
        kAudioObjectPropertyManufacturer,
        kAudioObjectPropertyElementName,
        kAudioObjectPropertyElementCategoryName,
        kAudioObjectPropertyElementNumberName,
        kAudioObjectPropertyOwnedObjects,
        kAudioObjectPropertyIdentify,
        kAudioObjectPropertySerialNumber,
        kAudioObjectPropertyFirmwareVersion,
        kAudioObjectPropertyCustomPropertyInfoList,
        kAudioPlugInPropertyBundleID,
        kAudioPlugInPropertyDeviceList,
        kAudioPlugInPropertyTranslateUIDToDevice,
        kAudioPlugInPropertyBoxList,
        kAudioPlugInPropertyTranslateUIDToBox,
        kAudioPlugInPropertyClockDeviceList,
        kAudioPlugInPropertyTranslateUIDToClockDevice,
        kAudioPlugInPropertyResourceBundle,
        kAudioDevicePropertyConfigurationApplication,
        kAudioDevicePropertyDeviceUID,
        kAudioDevicePropertyModelUID,
        kAudioDevicePropertyTransportType,
        kAudioDevicePropertyRelatedDevices,
        kAudioDevicePropertyClockDomain,
        kAudioDevicePropertyDeviceIsAlive,
        kAudioDevicePropertyDeviceIsRunning,
        kAudioDevicePropertyDeviceCanBeDefaultDevice,
        kAudioDevicePropertyDeviceCanBeDefaultSystemDevice,
        kAudioDevicePropertyLatency,
        kAudioDevicePropertyStreams,
        kAudioObjectPropertyControlList,
        kAudioDevicePropertySafetyOffset,
        kAudioDevicePropertyNominalSampleRate,
        kAudioDevicePropertyAvailableNominalSampleRates,
        kAudioDevicePropertyIcon,
        kAudioDevicePropertyIsHidden,
        kAudioDevicePropertyPreferredChannelsForStereo,
        kAudioDevicePropertyPreferredChannelLayout,
        kAudioDevicePropertyZeroTimeStampPeriod,
        kAudioDevicePropertyClockAlgorithm,
        kAudioDevicePropertyClockIsStable,
        kAudioStreamPropertyIsActive,
        kAudioStreamPropertyDirection,
        kAudioStreamPropertyTerminalType,
        kAudioStreamPropertyStartingChannel,
        kAudioStreamPropertyVirtualFormat,
        kAudioStreamPropertyAvailableVirtualFormats,
        kAudioStreamPropertyPhysicalFormat,
        kAudioStreamPropertyAvailablePhysicalFormats,
    ];
    all.extend([0, u32::MAX, u32::from_be_bytes(*b"nope")]);
    all
}

/// the smallest size that is an answer, and whether more of the same can follow
fn text_selectors() -> [u32; 6] {
    [
        kAudioObjectPropertyName,
        kAudioObjectPropertyManufacturer,
        kAudioPlugInPropertyBundleID,
        kAudioPlugInPropertyResourceBundle,
        kAudioDevicePropertyDeviceUID,
        kAudioDevicePropertyModelUID,
    ]
}

#[test]
fn every_property_answers_consistently() {
    let (plug_in, _turn) = loaded();
    let scopes = [
        GLOBAL,
        INPUT,
        OUTPUT,
        kAudioObjectPropertyScopePlayThrough,
        0,
    ];
    let mut answered = 0;
    for object in OBJECTS {
        for (selector, scope) in selectors()
            .into_iter()
            .flat_map(|selector| scopes.map(|scope| (selector, scope)))
        {
            let asked = address(selector, scope);
            let what = format!(
                "{object} {:?} {scope:x}",
                selector.to_be_bytes().map(char::from)
            );
            if !plug_in.has(object, asked) {
                let unknown = kAudioHardwareUnknownPropertyError;
                assert_eq!(plug_in.size(object, asked), Err(unknown), "{what}");
                assert_eq!(plug_in.data(object, asked, 256), Err(unknown), "{what}");
                assert_eq!(plug_in.is_settable(object, asked), Err(unknown), "{what}");
                continue;
            }
            answered += 1;
            assert!(plug_in.is_settable(object, asked).unwrap() <= 1, "{what}");
            let size = plug_in.size(object, asked).expect(&what);
            let release = |data: &[u8]| {
                if text_selectors().contains(&selector) {
                    let text = usize::from_ne_bytes(data.try_into().unwrap()) as *mut CFString;
                    // SAFETY: whoever asks owns the string
                    drop(unsafe { CFRetained::from_raw(ptr::NonNull::new(text).unwrap()) });
                }
            };
            // the same amount, no matter how much room there is
            for room in [size, size + 40] {
                let data = plug_in.data(object, asked, room).expect(&what);
                assert_eq!(data.len(), size, "{what}");
                release(&data);
            }
            // less room: whole items of a list, or an error
            for room in 0..size {
                match plug_in.data(object, asked, room) {
                    Ok(data) => assert!(data.len() <= room && data.len() % 4 == 0, "{what}"),
                    Err(e) => assert_eq!(e, kAudioHardwareBadPropertySizeError, "{what}"),
                }
            }
        }
    }
    assert!(answered > 100, "{answered}");
}

#[test]
fn what_has_to_be_there_is_there() {
    let (plug_in, _turn) = loaded();
    let p = plug_in;
    assert_eq!(
        p.numbers(PLUG_IN, kAudioObjectPropertyClass, GLOBAL),
        [kAudioPlugInClassID]
    );
    assert_eq!(p.numbers(PLUG_IN, kAudioObjectPropertyOwner, GLOBAL), [0]);
    let devices = [MICROPHONE, PLAYED];
    assert_eq!(
        p.numbers(PLUG_IN, kAudioPlugInPropertyDeviceList, GLOBAL),
        devices
    );
    assert_eq!(
        p.numbers(PLUG_IN, kAudioObjectPropertyOwnedObjects, GLOBAL),
        devices
    );
    // with the UID that `data` asks for
    let by_uid = kAudioPlugInPropertyTranslateUIDToDevice;
    assert_eq!(p.numbers(PLUG_IN, by_uid, GLOBAL), [PLAYED]);

    assert_eq!(
        p.text(MICROPHONE, kAudioObjectPropertyName),
        "Perry Microphone"
    );
    let uid = "io.github.notsonata.perry.microphone";
    assert_eq!(p.text(MICROPHONE, kAudioDevicePropertyDeviceUID), uid);
    assert_eq!(
        p.text(PLAYED, kAudioDevicePropertyDeviceUID),
        format!("{uid}.in")
    );
    let model = format!("{uid}:{}", env!("CARGO_PKG_VERSION"));

    for (device, stream, own, other) in [
        (MICROPHONE, MICROPHONE_STREAM, INPUT, OUTPUT),
        (PLAYED, PLAYED_STREAM, OUTPUT, INPUT),
    ] {
        assert_eq!(p.text(device, kAudioDevicePropertyModelUID), model);
        let number = |selector| p.numbers(device, selector, GLOBAL);
        assert_eq!(number(kAudioObjectPropertyClass), [kAudioDeviceClassID]);
        assert_eq!(number(kAudioObjectPropertyOwner), [PLUG_IN]);
        assert_eq!(
            number(kAudioDevicePropertyTransportType),
            [kAudioDeviceTransportTypeVirtual]
        );
        assert_eq!(number(kAudioDevicePropertyRelatedDevices), [device]);
        assert_eq!(number(kAudioDevicePropertyDeviceIsAlive), [1]);
        assert_eq!(
            number(kAudioDevicePropertyIsHidden),
            [u32::from(device == PLAYED)]
        );
        assert!(number(kAudioDevicePropertyZeroTimeStampPeriod)[0] >= 10_923);
        assert_eq!(number(kAudioObjectPropertyControlList), []);
        assert_eq!(
            number(kAudioDevicePropertyClockDomain),
            p.numbers(MICROPHONE, kAudioDevicePropertyClockDomain, GLOBAL),
        );
        for selector in [
            kAudioDevicePropertyStreams,
            kAudioObjectPropertyOwnedObjects,
        ] {
            assert_eq!(p.numbers(device, selector, GLOBAL), [stream]);
            assert_eq!(p.numbers(device, selector, own), [stream]);
            assert_eq!(p.numbers(device, selector, other), []);
        }
        for scope in [INPUT, OUTPUT] {
            assert_eq!(
                p.numbers(device, kAudioDevicePropertyDeviceCanBeDefaultDevice, scope),
                [u32::from(device == MICROPHONE && scope == INPUT)]
            );
            for selector in [
                kAudioDevicePropertyDeviceCanBeDefaultSystemDevice,
                kAudioDevicePropertyLatency,
                kAudioDevicePropertySafetyOffset,
            ] {
                assert_eq!(p.numbers(device, selector, scope), [0]);
            }
        }
        let stereo = kAudioDevicePropertyPreferredChannelsForStereo;
        assert_eq!(p.numbers(device, stereo, own), [1, 2]);
        let layout = p.numbers(device, kAudioDevicePropertyPreferredChannelLayout, own);
        assert_eq!((layout[0], layout[2], layout.len()), (0, 2, 3 + 2 * 5));
        assert_eq!((layout[3], layout[8]), (1, 2), "left and right");
        let rate = 48_000_f64.to_ne_bytes();
        assert_eq!(
            p.get(device, kAudioDevicePropertyNominalSampleRate, GLOBAL),
            rate
        );
        let rates = kAudioDevicePropertyAvailableNominalSampleRates;
        assert_eq!(p.get(device, rates, GLOBAL), [rate, rate].concat());

        let number = |selector| p.numbers(stream, selector, GLOBAL);
        assert_eq!(number(kAudioObjectPropertyClass), [kAudioStreamClassID]);
        assert_eq!(number(kAudioObjectPropertyOwner), [device]);
        assert_eq!(number(kAudioStreamPropertyIsActive), [1]);
        assert_eq!(
            number(kAudioStreamPropertyDirection),
            [u32::from(own == INPUT)]
        );
        assert_eq!(number(kAudioStreamPropertyStartingChannel), [1]);
        assert_eq!(number(kAudioStreamPropertyLatency), [0]);
        let format = p.get(stream, kAudioStreamPropertyVirtualFormat, GLOBAL);
        assert_eq!(format[..8], rate);
        let rest = number(kAudioStreamPropertyVirtualFormat)[2..].to_vec();
        assert_eq!(rest, [kAudioFormatLinearPCM, 9, 8, 1, 8, 2, 32, 0]);
        assert_eq!(
            p.get(stream, kAudioStreamPropertyPhysicalFormat, GLOBAL),
            format
        );
        for formats in [
            kAudioStreamPropertyAvailableVirtualFormats,
            kAudioStreamPropertyAvailablePhysicalFormats,
        ] {
            let expected = [&format[..], &rate, &rate].concat();
            assert_eq!(p.get(stream, formats, GLOBAL), expected);
        }
    }
}

#[test]
fn only_what_there_is_can_be_set() {
    let (plug_in, _turn) = loaded();
    let rate = kAudioDevicePropertyNominalSampleRate;
    assert_eq!(plug_in.set(MICROPHONE, rate, 48_000_f64), 0);
    let refused = kAudioDeviceUnsupportedFormatError;
    assert_eq!(plug_in.set(MICROPHONE, rate, 44_100_f64), refused);
    assert_eq!(plug_in.set(MICROPHONE, rate, f64::NAN), refused);
    let size = kAudioHardwareBadPropertySizeError;
    assert_eq!(plug_in.set(MICROPHONE, rate, 48_000_f32), size);
    let format = kAudioStreamPropertyVirtualFormat;
    let ours: [u8; 40] = plug_in
        .get(PLAYED_STREAM, format, GLOBAL)
        .try_into()
        .unwrap();
    assert_eq!(plug_in.set(PLAYED_STREAM, format, ours), 0);
    assert_eq!(plug_in.set(PLAYED_STREAM, format, [0_u8; 40]), refused);
    assert_eq!(plug_in.set(PLAYED_STREAM, format, 0_u8), size);
    let fixed = kAudioHardwareUnsupportedOperationError;
    assert_eq!(
        plug_in.set(MICROPHONE, kAudioDevicePropertyIsHidden, 1_u32),
        fixed
    );
    let unknown = kAudioHardwareUnknownPropertyError;
    assert_eq!(plug_in.set(MICROPHONE, 5, 1_u32), unknown);

    let active = kAudioStreamPropertyIsActive;
    let told = CHANGES.load(Relaxed);
    assert_eq!(plug_in.set(MICROPHONE_STREAM, active, 1_u32), 0);
    assert_eq!(CHANGES.load(Relaxed), told, "nothing is different");
    for (value, changes) in [(0_u32, 1), (1, 2)] {
        assert_eq!(plug_in.set(MICROPHONE_STREAM, active, value), 0);
        assert_eq!(plug_in.numbers(MICROPHONE_STREAM, active, GLOBAL), [value]);
        assert_eq!(CHANGES.load(Relaxed), told + changes);
    }
}

#[test]
fn it_runs_until_the_last_program_has_stopped() {
    let (plug_in, _turn) = loaded();
    let devices = [MICROPHONE, PLAYED];
    assert_eq!(devices.map(|device| plug_in.runs(device)), [false; 2]);
    assert_eq!(plug_in.start(MICROPHONE, 1), 0);
    assert_eq!(plug_in.start(MICROPHONE, 2), 0);
    assert_eq!(devices.map(|device| plug_in.runs(device)), [true, false]);
    assert_eq!(plug_in.start(PLAYED, 3), 0);
    assert_eq!(plug_in.stop(MICROPHONE, 1), 0);
    assert_eq!(devices.map(|device| plug_in.runs(device)), [true, true]);
    assert_eq!(plug_in.stop(MICROPHONE, 2), 0);
    assert_eq!(devices.map(|device| plug_in.runs(device)), [false, true]);
    assert_eq!(plug_in.stop(PLAYED, 3), 0);
    assert_eq!(plug_in.stop(PLAYED, 3), kAudioHardwareNotRunningError);
    // and is not one behind afterwards
    assert_eq!(plug_in.start(PLAYED, 3), 0);
    assert!(plug_in.runs(PLAYED));
    assert_eq!(plug_in.stop(PLAYED, 3), 0);
    assert!(!plug_in.runs(PLAYED));
}

#[test]
fn both_devices_have_the_same_clock_of_48_khz() {
    let (plug_in, _turn) = loaded();
    let first = plug_in.time(MICROPHONE);
    thread::sleep(Duration::from_millis(300));
    // a period may begin between the two questions
    let same = iter::repeat_with(|| (plug_in.time(MICROPHONE), plug_in.time(PLAYED)))
        .take(3)
        .any(|(microphone, played)| microphone == played);
    assert!(same);
    let later = plug_in.time(PLAYED);
    let period = plug_in.numbers(MICROPHONE, kAudioDevicePropertyZeroTimeStampPeriod, GLOBAL)[0];
    let frames = later.0 - first.0;
    assert!(frames >= period.into() && frames % f64::from(period) == 0.);
    assert_eq!((first.2, later.2), (1, 1));
    // SAFETY: it only writes the two numbers
    let base = unsafe {
        unsafe extern "C" {
            fn mach_timebase_info(info: *mut [u32; 2]) -> i32;
        }
        let mut base = [0; 2];
        mach_timebase_info(&mut base);
        base
    };
    let nanoseconds = (later.1 - first.1) as f64 * f64::from(base[0]) / f64::from(base[1]);
    assert_eq!(nanoseconds / 1e9 * 48_000., frames);
}

#[test]
fn only_the_needed_operations_are_done() {
    let (plug_in, _turn) = loaded();
    use AudioServerPlugInIOOperation as Operation;
    for operation in [
        Operation::Thread,
        Operation::Cycle,
        Operation::ReadInput,
        Operation::ConvertInput,
        Operation::ProcessInput,
        Operation::ProcessOutput,
        Operation::MixOutput,
        Operation::ProcessMix,
        Operation::ConvertMix,
        Operation::WriteMix,
    ] {
        for (device, own) in [(MICROPHONE, READ), (PLAYED, WRITE)] {
            let (mut will_do, mut in_place) = (7, 7);
            // SAFETY: there is room for both
            let status = unsafe {
                let ask = plug_in.functions().will_do_io_operation;
                ask(
                    plug_in.0,
                    device,
                    1,
                    operation.0,
                    &mut will_do,
                    &mut in_place,
                )
            };
            assert_eq!((status, in_place), (0, 1));
            assert_eq!(will_do == 1, operation.0 == own);
        }
    }
}

/// Each frame is another one. The times are far apart in all tests, as the ring is the same.
fn tone(from: usize, count: usize) -> Vec<[f32; 2]> {
    let frame = |at: usize| [at as f32 * 0.25 + 1., -(at as f32) - 0.5];
    (from..from + count).map(frame).collect()
}

const SILENCE: [f32; 2] = [0.; 2];

#[test]
fn what_is_played_is_recorded_at_the_same_time() {
    let (plug_in, _turn) = loaded();
    const START: usize = 1_000_000;
    let tone_at = |at: f64, count| tone(at as usize - START, count);
    let (started, silent) = (START as f64, |frames: &[[f32; 2]]| {
        frames.iter().all(|frame| *frame == SILENCE)
    });
    assert!(silent(&plug_in.record(1, started, 512)), "before");

    // As Core Audio does it: what is played is a buffer ahead of now, what is recorded one behind.
    // Two programs record, with buffers of their own, and what is played has another size.
    let (played, first, second) = (480, 512, 128);
    let (mut play_at, mut first_at, mut second_at) = (started, started, started);
    let mut now = started;
    while now < started + 100_000. {
        while play_at < now + played as f64 {
            plug_in.play(play_at, &tone_at(play_at, played));
            play_at += played as f64;
        }
        while first_at + first as f64 <= now {
            let recorded = plug_in.record(1, first_at, first);
            assert_eq!(recorded, tone_at(first_at, first), "at {first_at}");
            first_at += first as f64;
        }
        while second_at + second as f64 <= now {
            let recorded = plug_in.record(2, second_at, second);
            assert_eq!(recorded, tone_at(second_at, second), "at {second_at}");
            second_at += second as f64;
        }
        now += 64.;
    }
    // nobody plays any more: the rest, then silence, also where old frames are in the ring
    let left = (play_at - first_at) as usize;
    let end = plug_in.record(1, first_at, left + 40_000);
    assert_eq!(end[..left], tone_at(first_at, left));
    assert!(silent(&end[left..]), "after");
    // begins anew in the middle of a buffer
    plug_in.play(play_at + 50_000., &tone(0, 100));
    let again = plug_in.record(1, play_at + 49_950., 200);
    assert!(silent(&again[..50]) && silent(&again[150..]));
    assert_eq!(again[50..150], tone(0, 100));
}

#[test]
fn the_largest_buffers_fit() {
    let (plug_in, _turn) = loaded();
    let start = 3_000_000.;
    plug_in.play(start, &tone(0, 4096));
    plug_in.play(start + 4096., &tone(4096, 4096));
    plug_in.play(start + 8192., &tone(8192, 4096));
    assert_eq!(plug_in.record(1, start, 4096), tone(0, 4096));
    assert_eq!(plug_in.record(1, start, 12_288), tone(0, 12_288));
}

#[test]
fn nonsense_is_an_error() {
    let (plug_in, _turn) = loaded();
    let name = address(kAudioObjectPropertyName, GLOBAL);
    let bad_object = kAudioHardwareBadObjectError;
    for object in [0, 6, 100, u32::MAX] {
        assert!(!plug_in.has(object, name));
        assert_eq!(plug_in.size(object, name), Err(bad_object));
        assert_eq!(plug_in.data(object, name, 8), Err(bad_object));
        assert_eq!(plug_in.is_settable(object, name), Err(bad_object));
        assert_eq!(plug_in.set(object, name.mSelector, 1_u32), bad_object);
    }
    let element = AudioObjectPropertyAddress {
        mElement: 3,
        ..name
    };
    assert!(!plug_in.has(MICROPHONE, element));
    // neither the plug-in nor a stream can be started
    for object in [0, PLUG_IN, PLAYED_STREAM, 6] {
        assert_eq!(plug_in.start(object, 1), bad_object);
        assert_eq!(plug_in.stop(object, 1), bad_object);
    }
    let bad_stream = kAudioHardwareBadStreamError;
    let mut frames = [[3.; 2]; 16];
    let mut io = |device, stream, operation| {
        let status = plug_in.io(device, stream, 1, operation, 5e6, &mut frames);
        assert_eq!(frames, [[3.; 2]; 16]);
        status
    };
    assert_eq!(io(MICROPHONE, PLAYED_STREAM, READ), bad_stream);
    assert_eq!(io(PLAYED, MICROPHONE_STREAM, WRITE), bad_stream);
    assert_eq!(io(PLUG_IN, MICROPHONE_STREAM, READ), bad_object);
    let not_done = kAudioHardwareUnsupportedOperationError;
    assert_eq!(io(MICROPHONE, MICROPHONE_STREAM, WRITE), not_done);
    assert_eq!(io(PLAYED, PLAYED_STREAM, READ), not_done);
    for at in [-100., f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 1e300] {
        plug_in.play(at, &tone(0, 16));
        plug_in.record(1, at, 16);
    }

    let functions = plug_in.functions();
    let null = ptr::null_mut::<c_void>();
    // SAFETY: null is what each of them has to notice
    unsafe {
        let (driver, id) = (plug_in.0, MICROPHONE);
        let none = ptr::null();
        assert_eq!((functions.has_property)(driver, id, 0, none), 0);
        let set = functions.set_property_data;
        assert_ne!(set(driver, id, 0, none, 0, none.cast(), 0, none.cast()), 0);
        let rate = address(kAudioDevicePropertyNominalSampleRate, GLOBAL);
        assert_ne!(set(driver, id, 0, &rate, 0, none.cast(), 8, none.cast()), 0);
        let settable = functions.is_property_settable;
        assert_ne!(settable(driver, id, 0, &name, ptr::null_mut()), 0);
        let size = functions.get_property_data_size;
        assert_ne!(
            size(driver, id, 0, &name, 0, none.cast(), ptr::null_mut()),
            0
        );
        let get = functions.get_property_data;
        let mut used = 0;
        let nothing = none.cast();
        assert_ne!(get(driver, id, 0, &name, 0, nothing, 8, &mut used, null), 0);
        // the question for a UID, without one
        let by_uid = address(kAudioPlugInPropertyTranslateUIDToDevice, GLOBAL);
        let mut found = 0_u32;
        let out = (&raw mut found).cast();
        assert_ne!(
            get(driver, PLUG_IN, 0, &by_uid, 0, nothing, 4, &mut used, out),
            0
        );
        let no_string: *const CFString = ptr::null();
        let uid = (&raw const no_string).cast();
        assert_eq!(
            get(driver, PLUG_IN, 0, &by_uid, 8, uid, 4, &mut used, out),
            0
        );
        assert_eq!(found, kAudioObjectUnknown);
        let time = functions.get_zero_time_stamp;
        let (no_frame, no_time) = (ptr::null_mut(), ptr::null_mut());
        assert_ne!(time(driver, id, 1, no_frame, no_time, no_time), 0);
        let io = functions.do_io_operation;
        let stream = MICROPHONE_STREAM;
        assert_ne!(
            io(driver, id, stream, 1, READ, 16, ptr::null(), null, null),
            0
        );
        assert_ne!((functions.initialize)(ptr::null(), ptr::null()), 0);
        let mut made = 0;
        assert_ne!(
            (functions.create_device)(driver, nothing, nothing, &mut made),
            0
        );
        assert_ne!((functions.destroy_device)(driver, id), 0);
        for (device, fine) in [(MICROPHONE, true), (PLAYED, true), (9, false)] {
            let is_fine = |status| (status == 0) == fine;
            assert!(is_fine((functions.add_device_client)(
                driver, device, nothing
            )));
            assert!(is_fine((functions.remove_device_client)(
                driver, device, nothing
            )));
            let perform = functions.perform_device_configuration_change;
            assert!(is_fine(perform(driver, device, 0, null)));
        }
    }
}

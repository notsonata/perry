use std::{sync::mpsc, time::SystemTime};

use file_transfer::Entry;
use windows::Win32::Foundation::DV_E_CLIPFORMAT;
use windows::Win32::System::{
    Com::IStream,
    Ole::OleGetClipboard,
    StationsAndDesktops::{
        CreateDesktopW, CreateWindowStationW, DESKTOP_CONTROL_FLAGS, GetProcessWindowStation,
        GetUserObjectInformationW, HDESK, HWINSTA, SetProcessWindowStation, SetThreadDesktop,
        UOI_NAME,
    },
};
use windows_core::w;

use super::*;
use crate::drag::{
    self,
    clip::{
        Event as Told, Watcher,
        picture::tests::{png, sample, shown},
        tests::html as formatted,
    },
    contents::Listing,
    system::Event,
};

const GENERIC_ALL: u32 = 0x1000_0000;
const ID: u64 = 7;

fn entry(name: &str, size: u64) -> Entry {
    Entry {
        name: name.to_owned(),
        parent: None,
        item: 0,
        folder: false,
        size,
        modified: SystemTime::UNIX_EPOCH,
        executable: false,
    }
}

fn later() -> Later {
    Later {
        id: ID,
        items: vec![],
        listing: Listing::new(&[entry("a.txt", 3), entry("ä.bin", 100_000)]),
    }
}

/// answers like the engine does, with as many `x` as a file is long
fn engine() -> Events {
    let (sender, mut events) = tokio::sync::mpsc::unbounded_channel();
    thread::spawn(move || {
        while let Some(event) = events.blocking_recv() {
            let drag::Event::System(Event::Open(open)) = event else {
                panic!("not expected");
            };
            assert_eq!(open.drag, ID);
            let mut left = [3, 100_000][open.entry as usize];
            (open.done)(Ok(Box::new(move |buffer| {
                let count = left.min(buffer.len()).min(30_000);
                buffer[..count].fill(b'x');
                left -= count;
                Ok(count)
            })));
        }
    });
    Events(sender)
}

/// a block of memory, which is released with this
fn bytes(medium: STGMEDIUM) -> Vec<u8> {
    let medium = super::super::data::Medium(medium);
    // SAFETY: a valid block, which is only read
    unsafe {
        let block = medium.0.u.hGlobal;
        let start = GlobalLock(block).cast::<u8>();
        let bytes = std::slice::from_raw_parts(start, GlobalSize(block)).to_vec();
        let _ = GlobalUnlock(block);
        bytes
    }
}

fn check_later(data: &IDataObject) {
    // SAFETY: valid structures and buffers
    unsafe {
        for own in Pasted::formats() {
            assert_eq!(data.QueryGetData(&own), S_OK);
        }
        // the clipboard says it in its own way
        let absent = data.QueryGetData(&format(CF_HDROP.0, -1, TYMED_HGLOBAL));
        assert!([DV_E_FORMATETC, DV_E_CLIPFORMAT].contains(&absent));
        let names = bytes(data.GetData(&names()).unwrap());
        assert!(names.starts_with(&later().listing.descriptors()));
        for mark in marks() {
            let value = data.GetData(&format(mark, -1, TYMED_HGLOBAL)).unwrap();
            assert_eq!(bytes(value)[..4], [0; 4]);
        }
        // a second time, too: it can be pasted again
        for index in [0, 1, 1] {
            let wanted = FORMATETC {
                lindex: index,
                ..contents()
            };
            let medium = super::super::data::Medium(data.GetData(&wanted).unwrap());
            let stream: IStream = (*medium.0.u.pstm).clone().unwrap();
            let mut all = vec![0; 200_000];
            let mut count = 0;
            let result = stream.Read(all.as_mut_ptr().cast(), 200_000, Some(&mut count));
            result.ok().unwrap();
            assert_eq!(count, [3, 100_000][index as usize]);
            assert!(all[..count as usize].iter().all(|byte| *byte == b'x'));
        }
        let none = FORMATETC {
            lindex: 2,
            ..contents()
        };
        assert!(data.GetData(&none).is_err());
    }
}

#[test]
fn large_files_are_read_when_they_are_pasted() {
    let _ole = Ole::new().unwrap();
    let data: IDataObject = Pasted {
        later: later(),
        events: engine(),
        in_operation: Cell::new(false),
    }
    .into();
    check_later(&data);
}

#[test]
fn everything_is_written_as_windows_has_it() {
    let content = Content {
        rtf: Some(b"{\\rtf1 a}".to_vec()),
        ..formatted("a\nä")
    };
    let written = parts(&Put::Content(content)).ok().unwrap();
    let get = |format: u16| {
        let found = written.iter().find(|(own, _)| *own == format);
        found.map(|(_, bytes)| bytes.clone())
    };
    assert_eq!(text(&get(CF_UNICODETEXT.0).unwrap()), "a\r\nä");
    assert_eq!(get(named(RTF)).unwrap(), b"{\\rtf1 a}\0");
    let html = html::from_windows(&get(named(HTML)).unwrap()).unwrap();
    assert!(html.contains("<b>a\nä</b>"), "{html}");

    let image = Content {
        png: Some(png(&sample())),
        ..Default::default()
    };
    let written = parts(&Put::Content(image)).ok().unwrap();
    assert_eq!(written[0].0, named(PNG));
    assert_eq!(written[1].0, CF_DIBV5.0);
    let back = picture::to_png(&written[1].1).unwrap();
    assert_eq!(shown(&back), sample());
    // an image that cannot be read here may still be one for the program that pastes
    let odd = Content {
        png: Some(vec![1]),
        ..Default::default()
    };
    assert_eq!(parts(&Put::Content(odd)).ok().unwrap().len(), 1);
    assert!(parts(&Put::Nothing).ok().unwrap().is_empty());
}

fn name_of(station: HWINSTA) -> String {
    let mut name = [0u16; 256];
    let size = size_of_val(&name) as u32;
    // SAFETY: it is open, and the size is that of the buffer
    unsafe {
        let name = Some(name.as_mut_ptr().cast());
        GetUserObjectInformationW(HANDLE(station.0), UOI_NAME, name, size, None)
    }
    .unwrap();
    let length = name.iter().position(|unit| *unit == 0).unwrap();
    String::from_utf16_lossy(&name[..length])
}

/// Gives this process another clipboard, with the window station that belongs to it, and this
/// thread a desktop in there. The clipboard of the user is never touched. Only administrators
/// may choose a name, so it is the station without windows that Windows has for each login,
/// which may exist already.
fn own_clipboard() -> usize {
    // SAFETY: plain calls; both stay open until the process ends
    unsafe {
        let before = GetProcessWindowStation().unwrap();
        let station = CreateWindowStationW(None, 0, GENERIC_ALL, None);
        let station = station.expect("another window station");
        for of_the_user in ["WinSta0".to_owned(), name_of(before)] {
            assert!(!name_of(station).eq_ignore_ascii_case(&of_the_user));
        }
        SetProcessWindowStation(station).unwrap();
        assert_eq!(
            name_of(GetProcessWindowStation().unwrap()),
            name_of(station)
        );
        let flags = DESKTOP_CONTROL_FLAGS(0);
        let desktop = CreateDesktopW(w!("perry-test"), None, None, flags, GENERIC_ALL, None);
        let desktop = desktop.unwrap();
        SetThreadDesktop(desktop).unwrap();
        desktop.0 as usize
    }
}

/// Changes what the whole process uses, so it has to run alone:
/// `cargo test -p perry-tray --bin perry -- --ignored --exact drag::windows::clip::tests::a_real_clipboard`
#[test]
#[ignore = "needs a process of its own"]
fn a_real_clipboard() {
    let desktop = own_clipboard();
    {
        let _opened = Opened::new().ok().unwrap();
        // SAFETY: it is open
        unsafe { EmptyClipboard() }.unwrap();
    }
    let (tell, told) = mpsc::channel();
    let events = engine();
    let watcher = Watcher::spawn(
        move || {
            // SAFETY: open until the process ends, and the thread has no windows yet
            unsafe { SetThreadDesktop(HDESK(desktop as *mut _)) }.unwrap();
            General::new(events)
        },
        move |event| {
            let _ = tell.send(event);
        },
    );
    let watcher = watcher.unwrap();
    let put = |id: u64, put: Put| {
        watcher.put(id, Some(SystemTime::now()), put);
        let told = told.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(told, Told::Put { id: other, done: true } if other == id));
    };
    let read = || match told.recv_timeout(Duration::from_secs(5)).unwrap() {
        Told::Read { found, .. } => found,
        Told::Put { .. } => panic!("nothing was put in"),
    };
    watcher.watch(true, true);
    // until it has begun
    thread::sleep(Duration::from_millis(300));

    let mut here = General::new(engine()).unwrap();
    assert_eq!(here.kind(), Ok(Kind::Empty));
    let image = || Content {
        png: Some(png(&sample())),
        ..Default::default()
    };
    // what comes from elsewhere
    for content in [formatted("a\nä"), image()] {
        let is_image = content.png.is_some();
        put(1, Put::Content(content));
        assert_eq!(here.kind(), Ok(Kind::Own));
        let Ok(Found::Content(found)) = here.read() else {
            panic!("nothing is there");
        };
        if is_image {
            assert_eq!(shown(&found.png.unwrap()), sample());
        } else {
            assert_eq!(found.text.as_deref(), Some("a\nä"));
        }
    }
    let files = vec![PathBuf::from("C:\\a ä.txt"), PathBuf::from("C:\\b")];
    put(2, Put::Files(files.clone()));
    assert!(matches!(here.read(), Ok(Found::Files(found)) if found == files));

    // what is copied here, by others
    let copy = |parts: &[(u16, &[u8])]| {
        let opened = Opened::new().ok().unwrap();
        // SAFETY: it is open
        unsafe { EmptyClipboard() }.unwrap();
        for (format, bytes) in parts {
            opened.set(*format, bytes).unwrap();
        }
    };
    copy(&[(CF_DIBV5.0, &picture::from_png(&png(&sample())).unwrap())]);
    let Found::Content(found) = read() else {
        panic!("no image");
    };
    assert_eq!(shown(&found.png.unwrap()), sample());
    copy(&[(
        CF_HDROP.0,
        &parts(&Put::Files(files.clone())).ok().unwrap()[0].1,
    )]);
    assert!(matches!(read(), Found::Files(found) if found == files));
    copy(&[(CF_UNICODETEXT.0, &[97, 0, 0, 0])]);
    assert!(matches!(read(), Found::Nothing));
    copy(&[(CF_HDROP.0, &[0; 30]), (named(EXCLUDED), &[1])]);
    assert!(matches!(read(), Found::Nothing));
    copy(&[]);
    assert!(matches!(read(), Found::Empty));

    // files that are only read when they are pasted, by another thread
    put(3, Put::Later(later()));
    assert_eq!(here.kind(), Ok(Kind::Own));
    // SAFETY: OLE runs on this thread
    let data = unsafe { OleGetClipboard() }.unwrap();
    check_later(&data);
    drop(data);
    watcher.clear(3);
    thread::sleep(Duration::from_millis(300));
    assert!(!has(names().cfFormat));
    put(4, Put::Later(later()));
    assert!(has(names().cfFormat));
    drop(watcher);
    thread::sleep(Duration::from_millis(500));
    assert_eq!(here.kind(), Ok(Kind::Empty), "nobody could deliver them");
}

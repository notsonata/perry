//! The data is asked for directly, as a target would, without a drag. The engine is played.

use std::{
    mem::{offset_of, size_of},
    thread,
    time::SystemTime,
};

use file_transfer::Entry;
use tokio::sync::mpsc::unbounded_channel;
use windows::Win32::{
    Foundation::RPC_E_CHANGED_MODE,
    Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY,
    System::{
        Com::{COINIT_MULTITHREADED, CoInitializeEx, IStream, STREAM_SEEK_END, STREAM_SEEK_SET},
        Memory::GlobalSize,
    },
    UI::Shell::{FD_FILESIZE, FD_PROGRESSUI, FD_UNICODE, FILEDESCRIPTORW},
};
use windows_core::{AgileReference, Interface};

use super::*;
use crate::drag::{
    self,
    system::{Contents, Item},
    windows::Ole,
};

const DRAG: Drag = 7;
const LARGE: u64 = 5_000_000_000;
/// numbers in the listing below
const TEXT: i32 = 4;
const BIG: i32 = 5;
const CANCELLED: i32 = 6;
const BROKEN: i32 = 7;

type Finished = Vec<std::result::Result<(), Unsaved>>;

struct Test {
    data: IDataObject,
    state: Rc<State>,
    known: Arc<Known>,
    engine: thread::JoinHandle<Finished>,
    _ole: Ole,
}

fn entry(parent: Option<u32>, name: &str, size: Option<u64>) -> Entry {
    Entry {
        name: name.to_owned(),
        parent,
        item: 0,
        folder: size.is_none(),
        size: size.unwrap_or(0),
        modified: SystemTime::UNIX_EPOCH,
        executable: false,
    }
}

fn listing() -> Listing {
    Listing::new(&[
        entry(None, "Photos", None),
        entry(Some(0), "empty", None),
        entry(Some(0), "nothing.txt", Some(0)),
        entry(Some(0), "2026", None),
        entry(Some(3), "ä.txt", Some(300_000)),
        entry(None, "big.bin", Some(LARGE)),
        entry(None, "cancelled", Some(1000)),
        entry(None, "broken", Some(1000)),
    ])
}

fn byte(at: u64) -> u8 {
    (at % 251) as u8
}

/// what the other device sends for a file
fn contents(entry: u32) -> Contents {
    let sizes = [0, 0, 0, 0, 300_000, LARGE, 1000, 1000];
    let (size, mut at) = (sizes[entry as usize], 0);
    Box::new(move |buffer| {
        // these come to an end in the middle
        if at >= 500 && entry == CANCELLED as u32 {
            return Err(Unsaved::Cancelled);
        }
        if at >= 500 && entry == BROKEN as u32 {
            return Err(Unsaved::Failed("the connection is lost".into()));
        }
        let most = if size == 1000 { 500 } else { 70_000 };
        let count = (size - at).min(most).min(buffer.len() as u64);
        for (byte_at, to) in (at..at + count).zip(buffer.iter_mut()) {
            *to = byte(byte_at);
        }
        at += count;
        Ok(count as usize)
    })
}

/// Copies that take a while, as over a network.
fn copy(place: Place) {
    (place.placed)(vec!["C:\\copies\\ä.txt".into(), "C:\\copies\\b".into()]);
    thread::spawn(move || {
        thread::sleep(COPYING);
        (place.done)(true);
    });
}

/// longer than a program has to wait before the drop
const COPYING: Duration = Duration::from_millis(900);

impl Test {
    fn new() -> Self {
        let ole = Ole::new().unwrap();
        let (sender, mut events) = unbounded_channel();
        let engine = thread::spawn(move || {
            let mut finished = Finished::new();
            // until the data and its streams are gone
            while let Some(event) = events.blocking_recv() {
                match event {
                    drag::Event::System(Event::Open(open)) => {
                        // not at once, as over a network
                        thread::sleep(Duration::from_millis(5));
                        (open.done)(Ok(contents(open.entry)));
                    }
                    drag::Event::System(Event::Finished { result, .. }) => finished.push(result),
                    drag::Event::System(Event::Place(place)) => copy(place),
                    _ => panic!("not expected"),
                }
            }
            finished
        });
        let (known, state) = (Arc::<Known>::default(), Rc::<State>::default());
        let data = Data::new(DRAG, Events(sender), known.clone(), state.clone());
        Self {
            data: data.into(),
            state,
            known,
            engine,
            _ole: ole,
        }
    }

    /// everything is known, and the target has the drop
    fn dropped() -> Self {
        let test = Self::new();
        test.known.set(Ok(listing()));
        test.state.dropped.set(true);
        test
    }

    /// what was said about the end, once nobody has the data and its streams
    fn end(self) -> Finished {
        drop(self.data);
        let until = Instant::now() + Duration::from_secs(20);
        while !self.engine.is_finished() {
            assert!(Instant::now() < until, "somebody still has it");
            handle_until(Instant::now() + Duration::from_millis(5));
        }
        assert!(self.state.gone.get());
        self.engine.join().unwrap()
    }
}

fn get(data: &IDataObject, wanted: FORMATETC) -> Result<Medium> {
    // SAFETY: a valid format; the result is ours
    unsafe { data.GetData(&wanted) }.map(Medium)
}

fn bytes(medium: &Medium) -> Vec<u8> {
    // SAFETY: read within its size, while it is locked
    unsafe {
        assert_eq!(medium.0.tymed, TYMED_HGLOBAL.0 as u32);
        let block = medium.0.u.hGlobal;
        let start = GlobalLock(block).cast::<u8>();
        let bytes = std::slice::from_raw_parts(start, GlobalSize(block)).to_vec();
        let _ = GlobalUnlock(block);
        bytes
    }
}

fn stream(data: &IDataObject, index: i32) -> Result<IStream> {
    let wanted = FORMATETC {
        lindex: index,
        ..super::contents()
    };
    let medium = get(data, wanted)?;
    assert_eq!(medium.0.tymed, TYMED_ISTREAM.0 as u32);
    // SAFETY: a stream, as it says; the medium keeps its own reference
    let stream = unsafe { (*medium.0.u.pstm).clone() };
    Ok(stream.unwrap())
}

/// as long as there is something
fn read(stream: &IStream, most: usize) -> (Vec<u8>, HRESULT) {
    let (mut all, mut buffer) = (Vec::new(), vec![0; 64 * 1024]);
    loop {
        let wanted = buffer.len().min(most - all.len());
        let mut count = 0;
        // SAFETY: the buffer has room for that many
        let result =
            unsafe { stream.Read(buffer.as_mut_ptr().cast(), wanted as u32, Some(&mut count)) };
        all.extend(&buffer[..count as usize]);
        if result.is_err() || count == 0 {
            return (all, result);
        }
    }
}

#[test]
fn everything_is_described_as_windows_has_it() {
    let test = Test::dropped();
    let bytes = bytes(&get(&test.data, names()).unwrap());
    // the block can be a little larger
    let one = size_of::<FILEDESCRIPTORW>();
    assert!(bytes.len() >= 4 + 8 * one);
    assert_eq!(bytes[..4], 8u32.to_le_bytes());
    let descriptors: Vec<_> = (0..8)
        .map(|index| {
            let bytes = &bytes[4 + index * one..][..one];
            // SAFETY: a plain structure of that size
            unsafe { bytes.as_ptr().cast::<FILEDESCRIPTORW>().read_unaligned() }
        })
        .collect();
    let said: Vec<_> = descriptors
        .iter()
        .map(|one| {
            let name = one.cFileName;
            let end = name.iter().position(|unit| *unit == 0).unwrap();
            let folder = one.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0;
            let size = u64::from(one.nFileSizeHigh) << 32 | u64::from(one.nFileSizeLow);
            let flags = one.dwFlags;
            assert_ne!(flags & FD_UNICODE.0 as u32, 0);
            assert_ne!(flags & FD_PROGRESSUI.0 as u32, 0);
            assert_eq!(flags & FD_FILESIZE.0 as u32 != 0, !folder);
            let name = String::from_utf16(&name[..end]).unwrap();
            (name, (!folder).then_some(size))
        })
        .collect();
    let expected = [
        ("Photos", None),
        ("Photos\\empty", None),
        ("Photos\\nothing.txt", Some(0)),
        ("Photos\\2026", None),
        ("Photos\\2026\\ä.txt", Some(300_000)),
        ("big.bin", Some(LARGE)),
        ("cancelled", Some(1000)),
        ("broken", Some(1000)),
    ];
    assert_eq!(said, expected.map(|(name, size)| (name.to_owned(), size)));
    assert_eq!(offset_of!(FILEDESCRIPTORW, cFileName), 72);
    test.end();
}

#[test]
fn contents_are_read_completely() {
    let test = Test::dropped();
    let (text, result) = read(&stream(&test.data, TEXT).unwrap(), usize::MAX);
    assert!(result.is_ok());
    assert_eq!(text.len(), 300_000);
    assert!(text.iter().zip(0..).all(|(have, at)| *have == byte(at)));
    let (nothing, result) = read(&stream(&test.data, 2).unwrap(), usize::MAX);
    assert!(result.is_ok() && nothing.is_empty());
    // folders, and what does not exist
    for index in [0, 3, 8, i32::MAX] {
        assert_eq!(stream(&test.data, index).unwrap_err().code(), DV_E_LINDEX);
    }
    // the names were never asked for
    assert_eq!(test.end(), [Err(Unsaved::Cancelled)]);
}

#[test]
fn a_file_over_4_gb_has_its_size() {
    let test = Test::dropped();
    let stream = stream(&test.data, BIG).unwrap();
    let (mut at, mut stat) = (0, Default::default());
    // SAFETY: valid places for the results
    unsafe {
        stream
            .Stat(&mut stat, windows::Win32::System::Com::STATFLAG_NONAME)
            .unwrap();
        stream.Seek(0, STREAM_SEEK_END, Some(&mut at)).unwrap();
        stream.Seek(0, STREAM_SEEK_SET, None).unwrap();
    }
    assert_eq!((stat.cbSize, at), (LARGE, LARGE));
    let (begin, result) = read(&stream, 200_000);
    assert!(result.is_ok());
    assert!(begin.iter().zip(0..).all(|(have, at)| *have == byte(at)));
    drop(stream);
    test.end();
}

#[test]
fn a_file_that_breaks_off_is_an_error_and_never_shorter() {
    let test = Test::dropped();
    for (index, why) in [
        (CANCELLED, Unsaved::Cancelled),
        (BROKEN, Unsaved::Failed(String::new())),
    ] {
        let stream = stream(&test.data, index).unwrap();
        for _ in 0..2 {
            let (_, result) = read(&stream, usize::MAX);
            assert_eq!(result, stream::error(&why));
        }
    }
    test.end();
}

/// small enough to be copied for a program that only takes files on the disk
fn small() -> Listing {
    Listing::new(&[entry(None, "ä.txt", Some(5)), entry(None, "b", Some(5))])
}

#[test]
fn a_program_is_told_where_the_copies_are() {
    let expected = drop_files(["C:\\copies\\ä.txt", "C:\\copies\\b"].map(|path| {
        let path: Vec<u16> = path.encode_utf16().collect();
        path
    }));
    let test = Test::new();
    // SAFETY: a valid format
    let has = |test: &Test| unsafe { test.data.QueryGetData(&files()) } == S_OK;
    assert!(!has(&test), "nothing is known yet");
    test.known.set(Ok(small()));
    // As after the drop, so that it does not matter what is under the pointer.
    test.state.dropped.set(true);
    test.state.on_explorer.set(true);
    assert!(!has(&test) && get(&test.data, files()).is_err());
    test.state.on_explorer.set(false);
    assert!(has(&test));
    assert!(test.state.may_drop(|| false), "nobody has asked for copies");
    // they are complete when it gets them after the drop
    let started = Instant::now();
    assert!(bytes(&get(&test.data, files()).unwrap()).starts_with(&expected));
    assert!(started.elapsed() >= COPYING);
    assert!(test.state.may_drop(|| false));
    test.end();

    // too much for that
    let test = Test::dropped();
    assert!(!has(&test) && get(&test.data, files()).is_err());
    test.end();
}

#[test]
fn copies_that_were_asked_for_before_the_drop_are_waited_for_when_it_comes() {
    let test = Test::new();
    test.known.set(Ok(small()));
    let started = Instant::now();
    let copies = test.state.copies.get_or_init(Arc::default);
    copy(Place {
        drag: DRAG,
        placed: Box::new({
            let copies = copies.clone();
            move |places| lock(&copies.0).places = places
        }),
        done: Box::new({
            let copies = copies.clone();
            move |ok| lock(&copies.0).done = Some(ok)
        }),
    });
    assert!(!test.state.may_drop(|| true), "it is cancelled");
    assert!(started.elapsed() < COPYING);
    assert!(test.state.may_drop(|| false));
    assert!(started.elapsed() >= COPYING);
    // they have failed
    lock(&copies.0).done = Some(false);
    assert!(!test.state.may_drop(|| false));
    test.end();
}

#[test]
fn nothing_is_given_or_waited_for_before_the_drop() {
    let test = Test::new();
    let started = Instant::now();
    assert!(get(&test.data, names()).is_err());
    test.known.set(Ok(listing()));
    assert!(get(&test.data, names()).is_ok());
    assert!(stream(&test.data, TEXT).is_err());
    assert!(started.elapsed() < Duration::from_secs(1));
    // and nothing is said about a drop that was none
    assert_eq!(test.end(), []);
}

#[test]
fn a_target_waits_for_the_names_after_the_drop() {
    let test = Test::new();
    test.state.dropped.set(true);
    let known = test.known.clone();
    // SAFETY: a plain query
    let this = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
    let later = thread::spawn(move || {
        thread::sleep(Duration::from_millis(100));
        known.set(Ok(listing()));
        use windows::Win32::{
            Foundation::{LPARAM, WPARAM},
            UI::WindowsAndMessaging::{PostThreadMessageW, WM_NULL},
        };
        // SAFETY: a message without a meaning
        unsafe { PostThreadMessageW(this, WM_NULL, WPARAM(0), LPARAM(0)) }.unwrap();
    });
    assert!(get(&test.data, names()).is_ok());
    later.join().unwrap();
    assert_eq!(test.end(), [Ok(())]);

    let test = Test::new();
    test.state.dropped.set(true);
    test.known.set(Err(Unsaved::Cancelled));
    let error = get(&test.data, names()).err().unwrap();
    assert_eq!(error.code(), stream::error(&Unsaved::Cancelled));
    test.end();
}

/// As Explorer does it: from another process or thread, while ours goes on.
#[test]
fn a_target_works_in_the_background() {
    let test = Test::dropped();
    let (names, data) = (names(), AgileReference::new(&test.data).unwrap());
    let format = names.cfFormat;
    let target = thread::spawn(move || {
        // SAFETY: the first use of COM on this thread
        let ready = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        assert_ne!(ready, RPC_E_CHANGED_MODE);
        let data = data.resolve().unwrap();
        let work: IDataObjectAsyncCapability = data.cast().unwrap();
        // SAFETY: valid arguments
        unsafe {
            assert!(work.GetAsyncMode().unwrap().as_bool());
            work.StartOperation(None).unwrap();
        }
        get(&data, super::format(format, -1, TYMED_HGLOBAL)).unwrap();
        let (text, result) = read(&stream(&data, TEXT).unwrap(), usize::MAX);
        assert!(result.is_ok());
        // SAFETY: as above
        unsafe {
            assert!(work.InOperation().unwrap().as_bool());
            work.EndOperation(S_OK, None, DROPEFFECT_COPY.0).unwrap();
        }
        text.len()
    });
    let until = Instant::now() + Duration::from_secs(20);
    while !target.is_finished() && Instant::now() < until {
        handle_until(Instant::now() + Duration::from_millis(20));
    }
    assert_eq!(target.join().unwrap(), 300_000);
    // once, although the data goes only now
    assert_eq!(test.end(), [Ok(())]);
}

#[test]
fn how_a_target_ends_is_understood() {
    let failed = outcome(E_FAIL);
    assert!(matches!(failed, Err(Unsaved::Failed(_))), "{failed:?}");
    for cancelled in [
        E_ABORT,
        COPYENGINE_E_USER_CANCELLED,
        stream::error(&Unsaved::Cancelled),
    ] {
        assert_eq!(outcome(cancelled), Err(Unsaved::Cancelled));
    }
    // S_FALSE as well
    assert_eq!(outcome(HRESULT(1)), Ok(()));
}

#[test]
fn what_the_shell_puts_in_can_be_taken_out_again() {
    let test = Test::new();
    let own = |index: u16| super::format(0xC100 + index, -1, TYMED_HGLOBAL);
    let put = |index: u16, bytes: &[u8]| {
        let medium = ManuallyDrop::new(Medium(memory(bytes).unwrap()));
        // SAFETY: the data takes it over, unless that fails
        let result = unsafe { test.data.SetData(&own(index), &medium.0, true) };
        if result.is_err() {
            drop(ManuallyDrop::into_inner(medium));
        }
        result
    };
    put(1, b"before").unwrap();
    put(1, b"after").unwrap();
    assert!(bytes(&get(&test.data, own(1)).unwrap()).starts_with(b"after"));
    // SAFETY: a valid format
    assert_eq!(unsafe { test.data.QueryGetData(&own(1)) }, S_OK);
    assert_eq!(
        get(&test.data, own(2)).err().unwrap().code(),
        DV_E_FORMATETC
    );
    let taken = (2..200).filter(|index| put(*index, b"x").is_ok()).count();
    assert_eq!(taken, STORED - 1);
    // SAFETY: null is what is tested
    unsafe {
        assert!(test.data.GetData(std::ptr::null()).is_err());
        assert!(
            test.data
                .SetData(std::ptr::null(), std::ptr::null(), true)
                .is_err()
        );
        assert_eq!(test.data.QueryGetData(std::ptr::null()), E_POINTER);
    }
    test.end();
}

/// The picture of a drag, made as for a real one, only without the drag.
#[test]
fn the_shell_takes_the_picture() {
    use super::super::picture::{Picture, size};
    use windows::Win32::{
        Foundation::{COLORREF, POINT},
        System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
        UI::Shell::{CLSID_DragDropHelper, IDragSourceHelper, SHDRAGIMAGE},
    };
    let test = Test::new();
    let items = [Item {
        name: "a.txt".into(),
        folder: false,
    }];
    let picture = Picture {
        title: "",
        items: &items,
        icon: None,
        dpi: 96,
    };
    let image = SHDRAGIMAGE {
        sizeDragImage: size(96),
        ptOffset: POINT { x: 22, y: 22 },
        hbmpDragImage: picture.bitmap().unwrap(),
        crColorKey: COLORREF(0xFFFF_FFFF),
    };
    // SAFETY: the shell owns the bitmap from now on
    unsafe {
        let helper: IDragSourceHelper =
            CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER).unwrap();
        helper.InitializeFromBitmap(&image, &test.data).unwrap();
        // what it has put in
        assert!(test.data.EnumFormatEtc(DATADIR_GET.0 as u32).is_ok());
    }
    test.end();
}

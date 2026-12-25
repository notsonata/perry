//! The contents of a file, as a stream that the target reads.
//!
//! Reading waits for the network. So these objects live in the multithreaded apartment, where
//! COM calls them on threads of its own, one for each call that is waiting. If they belonged to
//! the thread of the drag, its windows would hang meanwhile.

use std::{
    ffi::c_void,
    sync::{Mutex, OnceLock, PoisonError, mpsc},
    thread,
};

use windows::Win32::{
    Foundation::{
        E_FAIL, E_INVALIDARG, E_NOTIMPL, E_POINTER, ERROR_CANCELLED, ERROR_READ_FAULT, S_FALSE,
        S_OK,
    },
    System::Com::{
        COINIT_MULTITHREADED, CoInitializeEx, ISequentialStream_Impl, IStream, IStream_Impl,
        LOCKTYPE, STATFLAG, STATFLAG_NONAME, STATSTG, STGC, STGTY_STREAM, STREAM_SEEK,
        STREAM_SEEK_CUR, STREAM_SEEK_END, STREAM_SEEK_SET,
    },
    UI::Shell::SHStrDupW,
};
use windows_core::{AgileReference, Error, HRESULT, HSTRING, Ref, Result, implement};

use crate::drag::{
    Events,
    contents::{Cursor, Listed, Origin},
    flow::Drag,
    system::{Contents, Event, Open, Unsaved},
};

/// what `CopyTo` reads at once
const COPY: usize = 256 * 1024;

/// how a target is told why it does not get something
pub fn error(why: &Unsaved) -> HRESULT {
    HRESULT::from_win32(match why {
        Unsaved::Cancelled => ERROR_CANCELLED.0,
        // the words are in Perry's window
        Unsaved::Failed(_) => ERROR_READ_FAULT.0,
    })
}

type Answer = Result<AgileReference<IStream>>;
type Job = (Stream, mpsc::Sender<Answer>);

/// The thread that creates the streams. It never waits for anything else, and as it stays, so
/// does the apartment.
fn maker() -> Option<&'static mpsc::Sender<Job>> {
    static MAKER: OnceLock<Option<mpsc::Sender<Job>>> = OnceLock::new();
    let maker = MAKER.get_or_init(|| {
        let (sender, jobs) = mpsc::channel::<Job>();
        let run = move || {
            // SAFETY: the first use of COM on this thread
            let ready = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok();
            for (stream, answer) in jobs {
                let made = ready.clone().and_then(|()| {
                    let stream: IStream = stream.into();
                    AgileReference::new(&stream)
                });
                let _ = answer.send(made);
            }
        };
        let thread = thread::Builder::new().name("streams".into()).spawn(run);
        thread.ok().map(|_| sender)
    });
    maker.as_ref()
}

/// A stream for this file that can be given to others from the current thread.
pub fn create(drag: Drag, events: &Events, file: &Listed) -> Result<IStream> {
    let stream = Stream {
        drag,
        entry: file.entry,
        events: events.clone(),
        name: file.path.clone(),
        size: file.size.unwrap_or(0),
        cursor: Mutex::new(Cursor::new(file.size.unwrap_or(0))),
    };
    let failed = || Error::from(E_FAIL);
    let (answer, made) = mpsc::channel();
    let maker = maker().ok_or_else(failed)?;
    maker.send((stream, answer)).map_err(|_| failed())?;
    made.recv().map_err(|_| failed())??.resolve()
}

/// Not agile: otherwise it would belong to the apartment of whoever passes it on.
#[implement(IStream, Agile = false)]
struct Stream {
    drag: Drag,
    entry: u32,
    events: Events,
    /// with its folders
    name: String,
    size: u64,
    /// Nothing panics while it is locked. A second reader waits for the first one.
    cursor: Mutex<Cursor>,
}

impl Stream {
    fn read(&self, buffer: &mut [u8]) -> std::result::Result<usize, Unsaved> {
        let mut cursor = self.cursor.lock().unwrap_or_else(PoisonError::into_inner);
        cursor.read(buffer, || self.open())
    }

    fn open(&self) -> std::result::Result<Contents, Unsaved> {
        let (told, tell) = mpsc::channel();
        self.events.system(Event::Open(Open {
            drag: self.drag,
            entry: self.entry,
            done: Box::new(move |contents| {
                let _ = told.send(contents);
            }),
        }));
        // an engine that has ended drops the other side
        tell.recv().unwrap_or(Err(Unsaved::Cancelled))
    }
}

impl ISequentialStream_Impl for Stream_Impl {
    fn Read(&self, to: *mut c_void, wanted: u32, done: *mut u32) -> HRESULT {
        // SAFETY: may be null, otherwise valid for the call
        let mut done = unsafe { done.as_mut() };
        if let Some(done) = &mut done {
            **done = 0;
        }
        if wanted == 0 {
            return S_OK;
        }
        if to.is_null() {
            return E_POINTER;
        }
        // SAFETY: the caller's buffer has room for that many bytes, and is only written to
        let buffer = unsafe { std::slice::from_raw_parts_mut(to.cast::<u8>(), wanted as usize) };
        match self.read(buffer) {
            Ok(count) => {
                if let Some(done) = done {
                    *done = count as u32;
                }
                match count == buffer.len() {
                    true => S_OK,
                    false => S_FALSE,
                }
            }
            Err(why) => error(&why),
        }
    }

    fn Write(&self, _: *const c_void, _: u32, _: *mut u32) -> HRESULT {
        E_NOTIMPL
    }
}

impl IStream_Impl for Stream_Impl {
    fn Seek(&self, by: i64, from: STREAM_SEEK, now: *mut u64) -> Result<()> {
        let from = match from {
            STREAM_SEEK_SET => Origin::Start,
            STREAM_SEEK_CUR => Origin::Here,
            STREAM_SEEK_END => Origin::End,
            _ => return Err(E_INVALIDARG.into()),
        };
        let mut cursor = self.cursor.lock().unwrap_or_else(PoisonError::into_inner);
        let position = cursor.seek(from, by).ok_or(E_INVALIDARG)?;
        // SAFETY: may be null, otherwise valid for the call
        if let Some(now) = unsafe { now.as_mut() } {
            *now = position;
        }
        Ok(())
    }

    fn SetSize(&self, _: u64) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn CopyTo(
        &self,
        to: Ref<'_, IStream>,
        wanted: u64,
        read: *mut u64,
        written: *mut u64,
    ) -> Result<()> {
        let to = to.ok()?;
        let mut buffer = vec![0; COPY];
        let mut total = 0;
        while total < wanted {
            let most = (wanted - total).min(COPY as u64) as usize;
            let count = self.read(&mut buffer[..most]).map_err(|why| error(&why))?;
            if count == 0 {
                break;
            }
            let mut left = &buffer[..count];
            while !left.is_empty() {
                let mut taken = 0;
                // SAFETY: a valid buffer of that length
                let result =
                    unsafe { to.Write(left.as_ptr().cast(), left.len() as u32, Some(&mut taken)) };
                result.ok()?;
                match left.get(taken as usize..) {
                    Some(rest) if taken > 0 => left = rest,
                    _ => return Err(E_FAIL.into()),
                }
            }
            total += count as u64;
        }
        for out in [read, written] {
            // SAFETY: may be null, otherwise valid for the call
            if let Some(out) = unsafe { out.as_mut() } {
                *out = total;
            }
        }
        Ok(())
    }

    fn Commit(&self, _: &STGC) -> Result<()> {
        Ok(())
    }

    fn Revert(&self) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn LockRegion(&self, _: u64, _: u64, _: &LOCKTYPE) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn UnlockRegion(&self, _: u64, _: u64, _: u32) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn Stat(&self, out: *mut STATSTG, flag: &STATFLAG) -> Result<()> {
        if out.is_null() {
            return Err(E_POINTER.into());
        }
        let mut stat = STATSTG {
            r#type: STGTY_STREAM.0 as u32,
            cbSize: self.size,
            ..Default::default()
        };
        if flag.0 & STATFLAG_NONAME.0 == 0 {
            // SAFETY: a valid string; the caller frees the copy
            stat.pwcsName = unsafe { SHStrDupW(&HSTRING::from(&self.name)) }?;
        }
        // SAFETY: not null, and what was there before needs no care
        unsafe { out.write(stat) };
        Ok(())
    }

    fn Clone(&self) -> Result<IStream> {
        Err(E_NOTIMPL.into())
    }
}

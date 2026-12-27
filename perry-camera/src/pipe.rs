//! Gets the pictures from Perry, on the thread of the stream and without holding it up.

use std::time::{Duration, Instant};

use camera_stream::{
    Size,
    local::{HEADER_BYTES, header, request},
};
use windows::Win32::{
    Foundation::{ERROR_BROKEN_PIPE, ERROR_IO_PENDING, HANDLE, WAIT_FAILED, WAIT_OBJECT_0},
    Storage::FileSystem::{
        CreateFileW, FILE_FLAG_OVERLAPPED, FILE_GENERIC_READ, FILE_SHARE_NONE, FILE_WRITE_DATA,
        OPEN_EXISTING, ReadFile, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT, WriteFile,
    },
    System::{
        IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
        Threading::{
            CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
        },
    },
};
use windows_core::{Error, HSTRING, Owned, Result};

#[cfg(not(test))]
use camera_stream::local::PIPE;
/// that of an installed Perry is not to be used
#[cfg(test)]
pub const PIPE: &str = r"\\.\pipe\perry-camera-test";

/// how often to look whether Perry has something to show
const TRY: Duration = Duration::from_millis(500);
/// after this long without a new picture, the last one is not shown any more
const STALE: Duration = Duration::from_secs(2);
/// How long to say what is wanted. Perry has room for it, so it takes no time.
const SAY: Duration = Duration::from_millis(100);

pub struct Event(Owned<HANDLE>);

// SAFETY: a handle of an event can be used on every thread.
unsafe impl Send for Event {}
// SAFETY: as above
unsafe impl Sync for Event {}

impl Event {
    /// `once`: it is reset by the wait that it ends
    pub fn new(once: bool) -> Result<Self> {
        // SAFETY: a plain call, and the handle belongs to nobody else
        Ok(Self(unsafe {
            Owned::new(CreateEventW(None, !once, false, None)?)
        }))
    }

    pub fn set(&self) {
        // SAFETY: the handle is open; it cannot fail then
        let _ = unsafe { SetEvent(*self.0) };
    }
}

/// what ended the wait
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Woken {
    Stop,
    Wake,
    /// there is a new picture
    Picture,
    /// nothing, or something to look at again
    Time,
}

pub struct Feed {
    size: Size,
    pipe: Option<Pipe>,
    /// the header and the last whole picture, and when it came
    last: Vec<u8>,
    came: Option<Instant>,
    /// when to try to connect
    next: Instant,
}

impl Feed {
    pub fn new(size: Size) -> Self {
        Self {
            size,
            pipe: None,
            last: vec![0; HEADER_BYTES + size.nv12_bytes()],
            came: None,
            next: Instant::now(),
        }
    }

    /// the last picture, unless it is old
    pub fn picture(&self) -> Option<&[u8]> {
        let came = self.came?;
        (came.elapsed() < STALE).then(|| self.last.get(HEADER_BYTES..))?
    }

    pub fn wait(&mut self, stop: &Event, wake: &Event, time: Duration) -> Woken {
        if self.pipe.is_none() && Instant::now() >= self.next {
            self.next = Instant::now() + TRY;
            self.pipe = Pipe::connect(self.size).ok();
        }
        let mut handles = [*stop.0, *wake.0, HANDLE::default()];
        let mut count = 2;
        if let Some(pipe) = &self.pipe {
            handles[2] = *pipe.done.0;
            count = 3;
        }
        let time = u32::try_from(time.as_millis()).unwrap_or(INFINITE);
        // SAFETY: the handles are open
        let woken = unsafe { WaitForMultipleObjects(&handles[..count], false, time) };
        if woken == WAIT_FAILED {
            // cannot happen; do not go round in circles
            return Woken::Stop;
        }
        match woken.0.wrapping_sub(WAIT_OBJECT_0.0) {
            0 => Woken::Stop,
            1 => Woken::Wake,
            2 => match self.pipe.as_mut().map(|pipe| pipe.take(&mut self.last)) {
                Some(Ok(true)) => {
                    self.came = Some(Instant::now());
                    Woken::Picture
                }
                Some(Ok(false)) => Woken::Time,
                Some(Err(_)) | None => {
                    self.pipe = None;
                    self.came = None;
                    Woken::Time
                }
            },
            _ => Woken::Time,
        }
    }
}

/// connected, and always reading
struct Pipe {
    handle: Owned<HANDLE>,
    /// the reading is done
    done: Event,
    /// used by the system while it reads, like `buffer`
    overlapped: Box<OVERLAPPED>,
    /// The system does so now. Only then there is an end to wait for: what fails at once is never
    /// said to be done.
    under_way: bool,
    buffer: Vec<u8>,
    /// how much of it is there
    filled: usize,
    header: [u8; HEADER_BYTES],
}

impl Pipe {
    fn connect(size: Size) -> Result<Self> {
        let name = HSTRING::from(PIPE);
        // Whoever has the pipe can see which account this is, but not act as it.
        let flags = FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION;
        let access = FILE_GENERIC_READ.0 | FILE_WRITE_DATA.0;
        // SAFETY: the name outlives the call, and the handle belongs to nobody else
        let handle = unsafe {
            Owned::new(CreateFileW(
                &name,
                access,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                flags,
                None,
            )?)
        };
        let mut pipe = Self {
            handle,
            done: Event::new(false)?,
            overlapped: Box::default(),
            under_way: false,
            buffer: vec![0; HEADER_BYTES + size.nv12_bytes()],
            filled: 0,
            header: header(size),
        };
        let request = request(size);
        pipe.overlapped.hEvent = *pipe.done.0;
        // SAFETY: `ended` waits until the system does not use the values any more
        let written = unsafe {
            WriteFile(
                *pipe.handle,
                Some(&request),
                None,
                Some(&mut *pipe.overlapped),
            )
        };
        pipe.begun(written)?;
        // Someone else may have the pipe, and never read. Whoever stops the stream waits for this.
        // SAFETY: the handle is open
        let done = unsafe { WaitForSingleObject(*pipe.done.0, SAY.as_millis() as u32) };
        if done != WAIT_OBJECT_0 || pipe.ended()? != request.len() {
            return Err(Error::from(ERROR_BROKEN_PIPE));
        }
        pipe.read()?;
        Ok(pipe)
    }

    fn read(&mut self) -> Result<()> {
        *self.overlapped = OVERLAPPED {
            hEvent: *self.done.0,
            ..Default::default()
        };
        let rest = self.buffer.get_mut(self.filled..).unwrap_or_default();
        // SAFETY: Both are used until the event is set, or `drop` has waited for the end. The
        // buffer is only replaced or resized in between.
        let read = unsafe { ReadFile(*self.handle, Some(rest), None, Some(&mut *self.overlapped)) };
        self.begun(read)
    }

    /// It is done, or goes on, or could not begin.
    fn begun(&mut self, result: Result<()>) -> Result<()> {
        let result = match result {
            Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => Ok(()),
            result => result,
        };
        self.under_way = result.is_ok();
        result
    }

    /// waits for what was begun
    fn ended(&mut self) -> Result<usize> {
        let mut count = 0;
        // SAFETY: the handle is open, and it is the one of this operation
        let result =
            unsafe { GetOverlappedResult(*self.handle, &*self.overlapped, &mut count, true) };
        self.under_way = false;
        result?;
        Ok(count as usize)
    }

    /// Something was read. True if there is a whole picture now, which is in `last`.
    fn take(&mut self, last: &mut Vec<u8>) -> Result<bool> {
        let count = self.ended()?;
        self.filled += count;
        let is_ours = self.filled < HEADER_BYTES || self.buffer.starts_with(&self.header);
        if count == 0 || !is_ours {
            return Err(Error::from(ERROR_BROKEN_PIPE));
        }
        let is_whole = self.filled >= self.buffer.len();
        if is_whole {
            std::mem::swap(&mut self.buffer, last);
            self.filled = 0;
        }
        self.read()?;
        Ok(is_whole)
    }
}

impl Drop for Pipe {
    fn drop(&mut self) {
        if self.under_way {
            // SAFETY: the handle is open. After the wait the system does not use the buffer.
            let _ = unsafe { CancelIoEx(*self.handle, None) };
            let _ = self.ended();
        }
    }
}

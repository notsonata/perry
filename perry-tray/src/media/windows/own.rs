//! Perry's own virtual microphone. It is a USB microphone made of software, which this process
//! serves to the driver of usbip-win2 for as long as [`Own`] is there. Windows then treats it
//! as any other USB microphone.
//!
//! Nobody else gets at it: the port is open only until the driver has connected, to this
//! computer only, and who connects is turned away unless it is the kernel, and asks for a name
//! that was just made up.

use std::{
    ffi::c_void,
    fs, io,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener},
    path::PathBuf,
    ptr,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use perry_tray::{control::Driver, paths};
use usb_microphone::{Microphone, PRODUCT_ID, VENDOR_ID};
use windows_sys::Win32::{
    NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCP_STATE_ESTAB, MIB_TCPROW_OWNER_PID,
        TCP_TABLE_OWNER_PID_CONNECTIONS,
    },
    Networking::WinSock::AF_INET,
    System::WindowsProgramming::QueryInterruptTimePrecise,
};

use super::play::Urgent;
use crate::windows::{
    usb_driver,
    usbip::{Device, Location, Usbip},
};

/// how long the driver may take to connect
const CONNECT: Duration = Duration::from_secs(10);
/// the pauses after it did not work
const PAUSE: (Duration, Duration) = (Duration::from_secs(3), Duration::from_secs(60));
/// how the names of all of them begin
const NAME: &str = "perry-";
/// the process that is the kernel
const KERNEL: u32 = 4;

/// The one that programs can choose right now, for whoever has something to say.
static SHOWN: Mutex<Option<Arc<Microphone>>> = Mutex::new(None);

pub fn shown() -> Option<Arc<Microphone>> {
    SHOWN.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

fn show(microphone: Option<Arc<Microphone>>) {
    *SHOWN.lock().unwrap_or_else(PoisonError::into_inner) = microphone;
}

/// Keeps it plugged in while the driver is there.
pub struct Keeper {
    own: Option<Own>,
    /// not before that
    next: Instant,
    pause: Duration,
    /// why it did not work, to say it only once
    problem: Option<String>,
}

impl Keeper {
    pub fn new() -> Self {
        Self {
            own: None,
            next: Instant::now(),
            pause: PAUSE.0,
            problem: None,
        }
    }

    /// Look whether something is to be done, which may take a moment.
    pub fn look(&mut self) {
        if self.own.as_ref().is_some_and(Own::has_ended) {
            log::warn!("the virtual microphone was unplugged");
            self.end();
            self.next = Instant::now() + self.pause;
        }
        let is_time = self.own.is_none() && Instant::now() >= self.next;
        if !is_time || usb_driver::state() != Driver::Installed {
            return;
        }
        match Own::plug_in() {
            Ok(own) => {
                log::info!("the virtual microphone is plugged in");
                self.own = Some(own);
                self.pause = PAUSE.0;
                self.problem = None;
            }
            Err(e) => {
                if self.problem.as_ref() != Some(&e) {
                    log::warn!("cannot plug in the virtual microphone: {e}");
                }
                self.problem = Some(e);
                self.next = Instant::now() + self.pause;
                self.pause = (self.pause * 2).min(PAUSE.1);
            }
        }
    }

    /// Windows needs a moment until programs can choose it. `is_there`: whether they can
    pub fn show(&self, is_there: bool) -> Option<&Microphone> {
        let own = self.own.as_ref().filter(|_| is_there);
        show(own.map(|own| own.microphone.clone()));
        own.map(|own| &*own.microphone)
    }

    /// it was just plugged in, so programs will be able to choose it soon
    pub fn is_new(&self) -> bool {
        let is_new = |own: &Own| own.since.elapsed() < Duration::from_secs(5);
        self.own.as_ref().is_some_and(is_new)
    }

    fn end(&mut self) {
        show(None);
        self.own = None;
    }
}

impl Drop for Keeper {
    fn drop(&mut self) {
        self.end();
    }
}

/// It is plugged in until this is dropped.
struct Own {
    microphone: Arc<Microphone>,
    location: Location,
    since: Instant,
    stop: Arc<AtomicBool>,
    serving: Option<JoinHandle<()>>,
}

impl Own {
    fn plug_in() -> Result<Self, String> {
        let driver = Usbip::open().map_err(|e| format!("the driver does not run: {e}"))?;
        forget_leftovers(&driver);
        let what = "the driver does not answer";
        let devices = driver.devices().map_err(|e| format!("{what}: {e}"))?;
        if devices.iter().any(is_own) {
            // Its process is there, or the driver would have removed it. Windows takes two of
            // them for the same.
            return Err("somebody else on this PC uses Perry's microphone".into());
        }
        let what = "cannot wait for the driver";
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0));
        let listener = listener.map_err(|e| format!("{what}: {e}"))?;
        let address = listener.local_addr().map_err(|e| format!("{what}: {e}"))?;
        let location = Location {
            bus_id: new_name().map_err(|e| format!("{what}: {e}"))?,
            port: address.port(),
            host: Ipv4Addr::LOCALHOST.to_string(),
        };
        // from here on, `drop` cleans up
        let mut own = Self {
            microphone: Arc::default(),
            location,
            since: Instant::now(),
            stop: Arc::default(),
            serving: None,
        };
        own.serve(listener, address)
            .map_err(|e| format!("{what}: {e}"))?;
        let plugged_in = driver.plug_in(&own.location);
        plugged_in.map_err(|e| format!("the driver does not take it: {e}"))?;
        // Only now, as others can read it. After a crash from here on, it is known what has to go.
        remember(&own.location);
        own.since = Instant::now();
        Ok(own)
    }

    fn serve(&mut self, listener: TcpListener, address: SocketAddr) -> io::Result<()> {
        let (stop, microphone) = (self.stop.clone(), self.microphone.clone());
        let name = self.location.bus_id.clone();
        let serving = thread::Builder::new().name("virtual microphone".into());
        self.serving = Some(serving.spawn(move || {
            let limit = Instant::now() + CONNECT;
            let waits_no_more = || stop.load(Relaxed) || Instant::now() > limit;
            let is_driver = |client| is_the_kernel(client, address);
            let served = usb_microphone::accept(listener, &name, &is_driver, &waits_no_more)
                .and_then(|stream| {
                    let Some(stream) = stream else { return Ok(()) };
                    let _urgent = Urgent::new();
                    let is_over = || stop.load(Relaxed);
                    usb_microphone::serve(&stream, &microphone, &usb_time, &is_over)
                });
            if let Err(e) = served.or_else(|e| if stop.load(Relaxed) { Ok(()) } else { Err(e) }) {
                log::warn!("the virtual microphone has lost the driver: {e}");
            }
        })?);
        Ok(())
    }

    fn has_ended(&self) -> bool {
        self.serving.as_ref().is_none_or(JoinHandle::is_finished)
    }
}

impl Drop for Own {
    fn drop(&mut self) {
        // This before the connection ends, or the driver would try to get it back. It tries as
        // well if it was the first to end it.
        let is_gone = Usbip::open().and_then(|driver| {
            driver
                .plug_out(&self.location)
                .and(driver.stop_attempts(&self.location))
        });
        self.stop.store(true, Relaxed);
        if let Some(serving) = self.serving.take() {
            let _ = serving.join();
        }
        match is_gone {
            Ok(()) => forget(),
            Err(e) => log::warn!("cannot unplug the virtual microphone: {e}"),
        }
    }
}

/// Whether it is one that Perry has plugged in.
pub fn is_own(device: &Device) -> bool {
    let is_ours = |location: &Location| {
        location.host == Ipv4Addr::LOCALHOST.to_string() && location.bus_id.starts_with(NAME)
    };
    (device.vendor, device.product) == (VENDOR_ID, PRODUCT_ID)
        && device.location.as_ref().is_some_and(is_ours)
}

/// It cannot be guessed, so whoever asks for it was sent by this process.
fn new_name() -> io::Result<String> {
    let random = windows_core::GUID::new()?.to_u128();
    // the driver has room for 31 characters
    Ok(format!("{NAME}{:024x}", random & (u128::MAX >> 32)))
}

/// The clock of Windows that the driver uses for USB. That one is read less exactly and may be
/// behind by a tick, and nothing may seem to have been recorded later than now.
fn usb_time() -> Duration {
    const TICK: Duration = Duration::from_millis(16);
    let mut now = 0;
    // SAFETY: there is room for the time
    unsafe { QueryInterruptTimePrecise(&mut now) };
    // in units of 100 ns
    Duration::from_micros(now / 10).saturating_sub(TICK)
}

/// Whether the other end of a connection to `server` belongs to the kernel, where the driver
/// is. No program can pretend that.
fn is_the_kernel(client: SocketAddr, server: SocketAddr) -> bool {
    let (SocketAddr::V4(client), SocketAddr::V4(server)) = (client, server) else {
        return false;
    };
    // it may take a moment until Windows lists it
    let owner = (0..3).find_map(|i| {
        thread::sleep(Duration::from_millis(5 * i));
        owner(client, server)
    });
    if owner != Some(KERNEL) {
        log::warn!("process {owner:?} is not the driver of the virtual microphone");
    }
    owner == Some(KERNEL)
}

/// the process that has the end `here` of a connection
fn owner(here: SocketAddrV4, there: SocketAddrV4) -> Option<u32> {
    let end = |address: SocketAddrV4| {
        // both as they are sent
        let port = u32::from(address.port().to_be());
        (u32::from_ne_bytes(address.ip().octets()), port)
    };
    let is_it = |row: &MIB_TCPROW_OWNER_PID| {
        // the upper half of a port means nothing
        (row.dwLocalAddr, row.dwLocalPort & 0xffff) == end(here)
            && (row.dwRemoteAddr, row.dwRemotePort & 0xffff) == end(there)
            && row.dwState == MIB_TCP_STATE_ESTAB as u32
    };
    connections()?
        .iter()
        .find(|row| is_it(row))
        .map(|row| row.dwOwningPid)
}

fn connections() -> Option<Vec<MIB_TCPROW_OWNER_PID>> {
    // as numbers, so that it is aligned as the rows are
    let mut table = Vec::<u32>::new();
    let mut size = 0;
    // it may have grown meanwhile
    for _ in 0..5 {
        // SAFETY: there is room for `size` bytes
        let status = unsafe {
            GetExtendedTcpTable(
                match table.is_empty() {
                    true => ptr::null_mut::<c_void>(),
                    false => table.as_mut_ptr().cast(),
                },
                &mut size,
                0,
                AF_INET.into(),
                TCP_TABLE_OWNER_PID_CONNECTIONS,
                0,
            )
        };
        if status == 0 && !table.is_empty() {
            const ROW: usize = size_of::<MIB_TCPROW_OWNER_PID>() / size_of::<u32>();
            let (count, rows) = table.split_first()?;
            let rows = rows.as_chunks::<ROW>().0.iter().take(*count as usize);
            // SAFETY: a row is made of nothing but numbers, and each part is as long as one
            let row =
                |row: &[u32; ROW]| unsafe { row.as_ptr().cast::<MIB_TCPROW_OWNER_PID>().read() };
            return Some(rows.map(row).collect());
        }
        size += 4096;
        table.resize(size.div_ceil(4) as usize, 0);
    }
    None
}

/// where it is written down what is plugged in
fn note() -> Option<PathBuf> {
    paths::plugged_in(|key| std::env::var(key).ok())
}

fn remember(location: &Location) {
    let Some(note) = note() else { return };
    let text = format!("{} {}\n", location.port, location.bus_id);
    let folder = note.parent().map_or(Ok(()), fs::create_dir_all);
    if let Err(e) = folder.and_then(|()| fs::write(&note, text)) {
        log::warn!("cannot remember the virtual microphone: {e}");
    }
}

fn forget() {
    if let Some(note) = note() {
        let _ = fs::remove_file(note);
    }
}

/// `None` if it was not written by [`remember`]
fn read_note(text: &str) -> Option<Location> {
    let (port, bus_id) = text.trim_end().split_once(' ')?;
    let digits = bus_id.strip_prefix(NAME)?;
    let is_name = digits.len() == 24 && digits.bytes().all(|b| b.is_ascii_hexdigit());
    is_name.then_some(Location {
        bus_id: bus_id.to_owned(),
        port: port.parse().ok()?,
        host: Ipv4Addr::LOCALHOST.to_string(),
    })
}

/// If the last process has crashed, the driver has removed its microphone, but still tries to
/// get it back.
fn forget_leftovers(driver: &Usbip) {
    let note = note().and_then(|note| fs::read_to_string(note).ok());
    let Some(location) = note.as_deref().and_then(read_note) else {
        return;
    };
    let is_plugged_in = |device: &Device| device.location.as_ref() == Some(&location);
    if driver
        .devices()
        .is_ok_and(|all| all.iter().any(is_plugged_in))
    {
        // that process still runs, and cleans up itself
        return;
    }
    match driver.stop_attempts(&location) {
        Ok(()) => forget(),
        Err(e) => log::warn!("cannot forget the last virtual microphone: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use std::net::TcpStream;

    use super::*;

    #[test]
    fn another_program_is_not_the_kernel() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let server = listener.local_addr().unwrap();
        let stream = TcpStream::connect(server).unwrap();
        let (_other_end, client) = listener.accept().unwrap();
        let (SocketAddr::V4(c), SocketAddr::V4(s)) = (client, server) else {
            panic!();
        };
        assert_eq!(owner(c, s), Some(std::process::id()));
        assert!(!is_the_kernel(client, server));
        // nor is a connection that does not exist
        drop(stream);
        let nobody = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 1);
        assert_eq!(owner(nobody, s), None);
    }

    #[test]
    fn a_program_that_connects_gets_nothing() {
        use std::io::{Read, Write};
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let name = new_name().unwrap();
        let mut own = Own {
            microphone: Arc::default(),
            location: Location {
                bus_id: name.clone(),
                port: address.port(),
                host: Ipv4Addr::LOCALHOST.to_string(),
            },
            since: Instant::now(),
            stop: Arc::default(),
            serving: None,
        };
        own.serve(listener, address).unwrap();
        // it even knows the name
        let mut stream = TcpStream::connect(address).unwrap();
        let mut hello = vec![0x01, 0x11, 0x80, 0x03, 0, 0, 0, 0];
        hello.extend(name.as_bytes());
        hello.resize(40, 0);
        let _ = stream.write_all(&hello);
        let mut answer = Vec::new();
        let _ = stream.read_to_end(&mut answer);
        assert!(answer.is_empty());
        assert!(!own.has_ended(), "it still waits for the driver");
        own.stop.store(true, Relaxed);
        own.serving.take().unwrap().join().unwrap();
        // there is nothing to unplug
        std::mem::forget(own);
    }

    #[test]
    fn names_cannot_be_guessed_and_fit() {
        let names = [new_name().unwrap(), new_name().unwrap()];
        assert_ne!(names[0], names[1]);
        assert!(names[0].len() < usb_microphone::BUS_ID);
        let location = read_note(&format!("50123 {}\n", names[0])).unwrap();
        assert_eq!((location.port, &location.bus_id), (50_123, &names[0]));
        for other in [
            "",
            "1",
            "50123 1-1",
            "x perry-00",
            "50123 perry-\0",
            "70000 perry-0",
        ] {
            assert_eq!(read_note(other), None);
        }
    }

    #[test]
    fn only_what_perry_has_plugged_in_is_its_own() {
        let own = Device {
            port: 1,
            location: Some(Location {
                bus_id: new_name().unwrap(),
                port: 50_123,
                host: "127.0.0.1".into(),
            }),
            vendor: VENDOR_ID,
            product: PRODUCT_ID,
        };
        assert!(is_own(&own));
        let change = |change: fn(&mut Device)| {
            let mut device = own.clone();
            change(&mut device);
            device
        };
        for other in [
            change(|d| d.vendor = 0x046d),
            change(|d| d.location = None),
            change(|d| d.location.as_mut().unwrap().host = "10.0.0.2".into()),
            change(|d| d.location.as_mut().unwrap().bus_id = "1-1".into()),
        ] {
            assert!(!is_own(&other), "{other:?}");
        }
    }

    #[test]
    fn the_time_of_usb_goes_on() {
        let (time, now) = (usb_time(), Instant::now());
        thread::sleep(Duration::from_millis(30));
        let passed = (usb_time() - time).abs_diff(now.elapsed());
        assert!(passed < Duration::from_millis(3), "{passed:?}");
    }
}

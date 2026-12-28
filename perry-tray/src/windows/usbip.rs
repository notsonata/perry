//! What usbip-win2 is asked. Every program may ask it. The requests are those of
//! `include/usbip/vhci.h` in version 0.9.8.1; the driver refuses those of another size.

use std::{
    ffi::c_void,
    fs::{File, OpenOptions},
    io,
    os::windows::io::AsRawHandle,
    ptr,
};

use windows_sys::{
    Win32::{
        Devices::DeviceAndDriverInstallation::{
            CM_GET_DEVICE_INTERFACE_LIST_PRESENT, CM_Get_Device_Interface_List_SizeW,
            CM_Get_Device_Interface_ListW, CR_SUCCESS,
        },
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_INSUFFICIENT_BUFFER},
        System::IO::DeviceIoControl,
    },
    core::GUID,
};

/// how programs find it
const INTERFACE: GUID = GUID::from_u128(0xb4030c06_dc5f_4fcc_87eb_e5515a0935c0);

/// `FILE_DEVICE_UNKNOWN`, `METHOD_BUFFERED`, to be read and written
const fn code(function: u32) -> u32 {
    0x22 << 16 | 3 << 14 | function << 2
}
const PLUG_OUT: u32 = code(0x801);
const LIST: u32 = code(0x802);
const LIST_PERMANENT: u32 = code(0x804);
const STOP_ATTEMPTS: u32 = code(0x805);
/// not again if it does not work at once
const PLUG_IN_ONCE: u32 = code(0x806);

const BUS_ID: usize = 32;
const SERVICE: usize = 32;
const HOST: usize = 1025;

/// Who has a device, which is one of its own there. All three are always set: without them the
/// driver would take a request as one for all devices, also those that are none of ours.
#[derive(Clone, Debug, PartialEq)]
pub struct Location {
    /// its name
    pub bus_id: String,
    pub port: u16,
    pub host: String,
}

impl Location {
    /// as it is in all requests: name, port, host
    fn write(&self, request: &mut [u8]) {
        let port = self.port.to_string();
        let mut at = 0;
        for (text, size) in [(&self.bus_id, BUS_ID), (&port, SERVICE), (&self.host, HOST)] {
            // the last byte stays zero
            let length = text.len().min(size - 1);
            request[at..at + length].copy_from_slice(&text.as_bytes()[..length]);
            at += size;
        }
    }

    /// `None` if it is not one that [`Self::write`] could have made
    fn read(request: &[u8]) -> Option<Self> {
        let text = |at: usize, size: usize| {
            let text = request[at..at + size].split(|byte| *byte == 0).next()?;
            String::from_utf8(text.to_vec()).ok()
        };
        Some(Self {
            bus_id: text(0, BUS_ID)?,
            port: text(BUS_ID, SERVICE)?.parse().ok()?,
            host: text(BUS_ID + SERVICE, HOST)?,
        })
    }
}

/// a device that is plugged in
#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    /// where, which is never 0
    pub port: i32,
    /// `None`: it is certainly not one of ours
    pub location: Option<Location>,
    pub vendor: u16,
    pub product: u16,
}

const ROW: usize = 1132;
/// more than the driver has ports for
const ROWS: usize = 256;

impl Device {
    fn read(row: &[u8]) -> Self {
        let number = |at: usize| u16::from_le_bytes([row[at], row[at + 1]]);
        Self {
            port: i32::from_le_bytes([row[0], row[1], row[2], row[3]]),
            location: Location::read(&row[8..]),
            vendor: number(1108),
            product: number(1110),
        }
    }
}

fn plug_in(location: &Location) -> Vec<u8> {
    let mut request = sized(1124);
    location.write(&mut request[12..]);
    request
}

fn stop_attempts(location: &Location) -> Vec<u8> {
    let mut request = sized(1108);
    location.write(&mut request[12..]);
    request
}

/// They all begin with their size. The rest is zero, which stands for what is usual.
fn sized(size: u32) -> Vec<u8> {
    let mut request = vec![0; size as usize];
    request[..4].copy_from_slice(&size.to_le_bytes());
    request
}

/// the connection to the driver
pub struct Usbip(File);

impl Usbip {
    /// `NotFound`: it is not there, or does not run
    pub fn open() -> io::Result<Self> {
        let path = path().ok_or(io::ErrorKind::NotFound)?;
        OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .map(Self)
    }

    /// Returns where the device is now. Before that, the driver connects to the location, so
    /// somebody has to answer there meanwhile.
    pub fn plug_in(&self, location: &Location) -> io::Result<i32> {
        let mut answer = [0; 8];
        let length = self.ask(PLUG_IN_ONCE, &plug_in(location), &mut answer)?;
        let port = i32::from_le_bytes([answer[4], answer[5], answer[6], answer[7]]);
        match length == answer.len() && port > 0 {
            true => Ok(port),
            false => Err(io::ErrorKind::InvalidData.into()),
        }
    }

    /// Unplug what this location has, and nothing else, even if something else is there by now.
    pub fn plug_out(&self, location: &Location) -> io::Result<()> {
        let is_it = |device: &Device| device.location.as_ref() == Some(location);
        for device in self.devices()?.into_iter().filter(is_it) {
            let mut request = sized(8);
            request[4..].copy_from_slice(&device.port.to_le_bytes());
            self.ask(PLUG_OUT, &request, &mut [])?;
        }
        Ok(())
    }

    /// When a connection ends, the driver tries to get the device back, again and again. No
    /// more, for this location.
    pub fn stop_attempts(&self, location: &Location) -> io::Result<()> {
        let request = stop_attempts(location);
        let mut answer = vec![0; request.len()];
        self.ask(STOP_ATTEMPTS, &request, &mut answer).map(drop)
    }

    pub fn devices(&self) -> io::Result<Vec<Device>> {
        const SIZE: usize = 4 + ROW;
        let mut answer = vec![0; 4 + ROW * ROWS];
        let request = (SIZE as u32).to_le_bytes();
        let length = self.ask(LIST, &request, &mut answer)?;
        let rows = answer.get(4..length).ok_or(io::ErrorKind::InvalidData)?;
        if rows.len() % ROW != 0 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        // one without a port would stand for all of them
        let devices = rows.chunks(ROW).map(Device::read);
        Ok(devices.filter(|device| device.port > 0).collect())
    }

    /// whether the user has devices that are plugged in whenever the computer starts
    pub fn has_permanent(&self) -> io::Result<bool> {
        let mut answer = vec![0; 64 * 1024];
        match self.ask(LIST_PERMANENT, &[], &mut answer) {
            Ok(length) => Ok(answer.iter().take(length).any(|byte| *byte != 0)),
            Err(e) if e.raw_os_error() == Some(ERROR_FILE_NOT_FOUND as i32) => Ok(false),
            // there are many
            Err(e) if e.raw_os_error() == Some(ERROR_INSUFFICIENT_BUFFER as i32) => Ok(true),
            Err(e) => Err(e),
        }
    }

    /// returns how much of `answer` is filled
    fn ask(&self, code: u32, request: &[u8], answer: &mut [u8]) -> io::Result<usize> {
        let mut length = 0;
        // SAFETY: the driver reads and writes no more than the lengths say, and only until this
        // returns, as the file was not opened for overlapped calls
        let done = unsafe {
            DeviceIoControl(
                self.0.as_raw_handle(),
                code,
                request.as_ptr().cast::<c_void>(),
                request.len() as u32,
                answer.as_mut_ptr().cast(),
                answer.len() as u32,
                &mut length,
                ptr::null_mut(),
            )
        };
        match done {
            0 => Err(io::Error::last_os_error()),
            _ => Ok((length as usize).min(answer.len())),
        }
    }
}

/// The path under which the driver can be opened, if it runs.
fn path() -> Option<String> {
    let mut length = 0;
    // SAFETY: there is room for the length
    let asked = unsafe {
        CM_Get_Device_Interface_List_SizeW(
            &mut length,
            &INTERFACE,
            ptr::null(),
            CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
        )
    };
    if asked != CR_SUCCESS {
        return None;
    }
    let mut paths = vec![0_u16; length as usize];
    // SAFETY: there is room for as much as is said
    let asked = unsafe {
        CM_Get_Device_Interface_ListW(
            &INTERFACE,
            ptr::null(),
            paths.as_mut_ptr(),
            length,
            CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
        )
    };
    // one after the other, each with a zero at its end
    let first = paths.split(|c| *c == 0).next()?;
    (asked == CR_SUCCESS && !first.is_empty()).then(|| String::from_utf16_lossy(first))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn location() -> Location {
        Location {
            bus_id: "perry-0123".into(),
            port: 50_123,
            host: "127.0.0.1".into(),
        }
    }

    /// `ctl_code` in `vhci.h`, as `CTL_CODE` of Windows makes them
    #[test]
    fn the_codes_are_those_of_the_driver() {
        assert_eq!(PLUG_OUT, 0x0022_E004);
        assert_eq!(LIST, 0x0022_E008);
        assert_eq!(LIST_PERMANENT, 0x0022_E010);
        assert_eq!(STOP_ATTEMPTS, 0x0022_E014);
        assert_eq!(PLUG_IN_ONCE, 0x0022_E018);
    }

    #[test]
    fn requests_have_everything_in_its_place() {
        let request = plug_in(&location());
        assert_eq!(request.len(), 1124);
        assert_eq!(request[..4], 1124_u32.to_le_bytes());
        assert_eq!(request[4..12], [0; 8]);
        assert!(request[12..].starts_with(b"perry-0123\0"));
        assert!(request[44..].starts_with(b"50123\0"));
        assert!(request[76..].starts_with(b"127.0.0.1\0"));
        assert!(request[1101..].iter().all(|byte| *byte == 0), "no serial");

        let request = stop_attempts(&location());
        assert_eq!(request.len(), 1108);
        assert_eq!(request[..4], 1108_u32.to_le_bytes());
        assert_eq!(request[12..1101], plug_in(&location())[12..1101]);
        // never one that would stand for all devices
        for at in [12, 44, 76] {
            assert_ne!(request[at], 0);
        }
    }

    #[test]
    fn a_text_that_is_too_long_stays_in_its_place() {
        let long = Location {
            bus_id: "1".repeat(40),
            ..location()
        };
        let request = plug_in(&long);
        assert_eq!(request[43], 0);
        assert!(request[44..].starts_with(b"50123\0"));
    }

    #[test]
    fn devices_are_read_from_their_rows() {
        let mut row = vec![0; ROW];
        row[0] = 3;
        location().write(&mut row[8..]);
        row[1108..1112].copy_from_slice(&[0x09, 0x12, 0x45, 0x50]);
        let device = Device::read(&row);
        assert_eq!((device.port, device.location), (3, Some(location())));
        assert_eq!((device.vendor, device.product), (0x1209, 0x5045));
        // that of somebody else, whatever it is
        assert_eq!(Device::read(&[0xff; ROW]).location, None);
        assert_eq!(Device::read(&[0; ROW]).location, None);
    }
}

//! The UDP socket, and how important the system takes what is sent on it.

use socket2::{Domain, Protocol, Socket, Type};
use std::{
    io,
    net::{SocketAddr, UdpSocket},
};

/// How urgent the packets are. Wi-Fi has queues for four classes, and sends the urgent ones
/// first.
///
/// - macOS: `SO_NET_SERVICE_TYPE`, for the Wi-Fi queue. `IP_TOS` is no use as `quinn` sets
///   that field in every packet, for congestion marks.
/// - Windows: a qWAVE flow for each connection, which needs no administrator rights. `IP_TOS`
///   is ignored there since Windows 2000 unless the registry allows it, and choosing a DSCP
///   value (`QOSSetFlow`) needs an administrator. Only the traffic type is chosen, and
///   Windows decides what that means on the network.
/// - Others: nothing is marked.
///
/// None of it is guaranteed, and failures are only logged.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Traffic {
    /// after everything else
    Background,
    #[default]
    Normal,
    Video,
    Voice,
}

/// Larger than the default, so that nothing is lost while the program is not scheduled.
const BUFFER: usize = 2 * 1024 * 1024;

pub(crate) fn bind(listen: SocketAddr, traffic: Traffic) -> io::Result<UdpSocket> {
    let socket = Socket::new(
        Domain::for_address(listen),
        Type::DGRAM,
        Some(Protocol::UDP),
    )?;
    if listen.is_ipv6() && listen.ip().is_unspecified() {
        // also accept IPv4; the default differs between systems
        socket.set_only_v6(false)?;
    }
    for result in [
        socket.set_recv_buffer_size(BUFFER),
        socket.set_send_buffer_size(BUFFER),
        mark(&socket, traffic),
    ] {
        if let Err(e) = result {
            log::debug!("could not set a socket option: {e}");
        }
    }
    socket.bind(&listen.into())?;
    socket.set_nonblocking(true)?;
    Ok(socket.into())
}

#[cfg(target_os = "macos")]
fn mark(socket: &Socket, traffic: Traffic) -> io::Result<()> {
    use std::os::fd::AsRawFd;

    // sys/socket.h; not in the libc crate
    const SO_NET_SERVICE_TYPE: libc::c_int = 0x1116;
    let service: libc::c_int = match traffic {
        Traffic::Normal => return Ok(()),
        Traffic::Background => 1, // NET_SERVICE_TYPE_BK
        Traffic::Video => 3,      // NET_SERVICE_TYPE_VI
        Traffic::Voice => 4,      // NET_SERVICE_TYPE_VO
    };
    // SAFETY: the option takes an int, whose address and size are given
    let result = unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            SO_NET_SERVICE_TYPE,
            (&raw const service).cast(),
            size_of_val(&service) as libc::socklen_t,
        )
    };
    match result {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

#[cfg(not(target_os = "macos"))]
fn mark(_: &Socket, _: Traffic) -> io::Result<()> {
    Ok(())
}

/// Marks what is sent to one address, where that cannot be done for the whole socket.
pub(crate) struct Marker {
    #[cfg(windows)]
    qos: Option<qwave::Qos>,
}

impl Marker {
    pub(crate) fn new(socket: &UdpSocket, traffic: Traffic) -> Self {
        #[cfg(not(windows))]
        let _ = (socket, traffic);
        Self {
            #[cfg(windows)]
            qos: match traffic {
                Traffic::Normal => None,
                _ => qwave::Qos::new(socket, traffic)
                    .inspect_err(|e| log::debug!("no priorities: {e}"))
                    .ok(),
            },
        }
    }

    pub(crate) fn connected(&self, _peer: SocketAddr) {
        #[cfg(windows)]
        if let Some(Err(e)) = self.qos.as_ref().map(|qos| qos.add(_peer)) {
            log::debug!("no priority for a connection: {e}");
        }
    }
}

#[cfg(windows)]
mod qwave {
    use super::Traffic;
    use std::{
        collections::HashSet,
        ffi::c_void,
        io,
        net::{SocketAddr, UdpSocket},
        os::windows::io::AsRawSocket,
        sync::Mutex,
    };
    use windows_sys::{
        Win32::{
            Foundation::{FreeLibrary, HANDLE, HMODULE},
            NetworkManagement::QoS::{
                QOS_NON_ADAPTIVE_FLOW, QOS_TRAFFIC_TYPE, QOS_VERSION, QOSTrafficTypeAudioVideo,
                QOSTrafficTypeBackground, QOSTrafficTypeVoice,
            },
            Networking::WinSock::{SOCKADDR, SOCKET},
            System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
        },
        core::{BOOL, s, w},
    };

    type Create = unsafe extern "system" fn(*const QOS_VERSION, *mut HANDLE) -> BOOL;
    type Close = unsafe extern "system" fn(HANDLE) -> BOOL;
    type Add = unsafe extern "system" fn(
        HANDLE,
        SOCKET,
        *const SOCKADDR,
        QOS_TRAFFIC_TYPE,
        u32,
        *mut u32,
    ) -> BOOL;

    /// Loaded when needed, because Windows Server does not have `qwave.dll` by default and
    /// the program would not even start there.
    pub(super) struct Qos {
        library: HMODULE,
        handle: HANDLE,
        add: Add,
        close: Close,
        /// keeps the socket open as long as its number is used
        socket: UdpSocket,
        traffic: QOS_TRAFFIC_TYPE,
        /// Flows last as long as the socket, so each address needs only one.
        marked: Mutex<HashSet<SocketAddr>>,
    }

    // SAFETY: the handles may be used from any thread, and are only closed on drop
    unsafe impl Send for Qos {}
    unsafe impl Sync for Qos {}

    impl Qos {
        pub(super) fn new(socket: &UdpSocket, traffic: Traffic) -> io::Result<Self> {
            let socket = socket.try_clone()?;
            // SAFETY: the types are those of qos2.h, the library stays loaded until drop,
            // and the pointers are valid during the calls
            unsafe {
                let library = LoadLibraryExW(
                    w!("qwave.dll"),
                    std::ptr::null_mut(),
                    LOAD_LIBRARY_SEARCH_SYSTEM32,
                );
                if library.is_null() {
                    return Err(io::Error::last_os_error());
                }
                let functions = (
                    GetProcAddress(library, s!("QOSCreateHandle")),
                    GetProcAddress(library, s!("QOSAddSocketToFlow")),
                    GetProcAddress(library, s!("QOSCloseHandle")),
                );
                let (Some(create), Some(add), Some(close)) = functions else {
                    let error = io::Error::last_os_error();
                    FreeLibrary(library);
                    return Err(error);
                };
                let create: Create = std::mem::transmute(create);
                let add: Add = std::mem::transmute(add);
                let close: Close = std::mem::transmute(close);

                let version = QOS_VERSION {
                    MajorVersion: 1,
                    MinorVersion: 0,
                };
                let mut handle: HANDLE = std::ptr::null_mut();
                if create(&version, &mut handle) == 0 {
                    let error = io::Error::last_os_error();
                    FreeLibrary(library);
                    return Err(error);
                }
                Ok(Self {
                    library,
                    handle,
                    add,
                    close,
                    socket,
                    traffic: match traffic {
                        Traffic::Background => QOSTrafficTypeBackground,
                        Traffic::Voice => QOSTrafficTypeVoice,
                        Traffic::Video | Traffic::Normal => QOSTrafficTypeAudioVideo,
                    },
                    marked: Mutex::default(),
                })
            }
        }

        pub(super) fn add(&self, peer: SocketAddr) -> io::Result<()> {
            let mut marked = self.marked.lock().unwrap_or_else(|e| e.into_inner());
            if marked.contains(&peer) {
                return Ok(());
            }
            let address = socket2::SockAddr::from(peer);
            let mut flow = 0;
            // SAFETY: the address lives during the call, everything else as in `new`
            let result = unsafe {
                (self.add)(
                    self.handle,
                    self.socket.as_raw_socket() as SOCKET,
                    address.as_ptr().cast::<c_void>().cast(),
                    self.traffic,
                    QOS_NON_ADAPTIVE_FLOW,
                    &mut flow,
                )
            };
            match result {
                0 => Err(io::Error::last_os_error()),
                _ => {
                    marked.insert(peer);
                    Ok(())
                }
            }
        }
    }

    impl Drop for Qos {
        fn drop(&mut self) {
            // SAFETY: both are valid, and not used any more
            unsafe {
                (self.close)(self.handle);
                FreeLibrary(self.library);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sockets_of_every_class_can_be_bound() {
        for traffic in [
            Traffic::Background,
            Traffic::Normal,
            Traffic::Video,
            Traffic::Voice,
        ] {
            let socket = bind("127.0.0.1:0".parse().unwrap(), traffic).unwrap();
            assert_ne!(socket.local_addr().unwrap().port(), 0);
            Marker::new(&socket, traffic).connected("127.0.0.1:9".parse().unwrap());
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_accepts_the_service_type() {
        let socket = Socket::new(Domain::IPV4, Type::DGRAM, None).unwrap();
        for traffic in [Traffic::Background, Traffic::Video, Traffic::Voice] {
            mark(&socket, traffic).unwrap();
        }
    }
}

//! Finds a device whose address has changed, by asking the local networks for it (ADR 0009).
//!
//! # Wire format
//!
//! One datagram each way, in the clear. The question goes to the broadcast address of every
//! network, at the port the device listens on for connections, so that no other port has to
//! be open. The answer comes back from there.
//!
//! ```text
//! question "PERRY?", version u8, nonce [u8; 16], proof [u8; 32]
//! answer   "PERRY!", version u8, proof [u8; 32]
//! ```
//!
//! A proof is the SHA-256 of these six letters, the version, the nonce and the fingerprint of
//! the wanted device. So others in the network do not learn who is looked for, unless they
//! know the fingerprint, and only the device itself answers.
//!
//! An answer proves nothing: it only says where to try. Who is there has to show the
//! certificate in the handshake, as everywhere else.

use crate::{crypto, listen::LOCAL_IP};
use async_trait::async_trait;
use sha2::{Digest, Sha256};
use std::{
    any::Any,
    hash::{BuildHasher, Hasher, RandomState},
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{net::UdpSocket, time::timeout};
use webrtc_dtls::{config::Config, listener::DTLSListener};
use webrtc_util::{
    Conn, Error,
    conn::{Listener, conn_udp_listener::ListenConfig},
};

const QUESTION: &[u8; 6] = b"PERRY?";
const ANSWER: &[u8; 6] = b"PERRY!";
const VERSION: u8 = 1;
const NONCE_SIZE: usize = 16;

/// How long to wait for an answer to each question. Broadcasts are not repeated by the
/// network, and Wi-Fi keeps them back for devices that save power.
const PAUSES: [Duration; 4] = [
    Duration::from_millis(300),
    Duration::from_millis(500),
    Duration::from_millis(700),
    Duration::from_millis(1000),
];

/// how long the one who asked is listened to, in case the answer gets lost
const ANSWERING: Duration = Duration::from_secs(5);

fn proof(letters: &[u8; 6], nonce: &[u8], fingerprint: &str) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(letters);
    hash.update([VERSION]);
    hash.update(nonce);
    hash.update(fingerprint);
    hash.finalize().into()
}

fn nonce() -> [u8; NONCE_SIZE] {
    // every `RandomState` is seeded by the system
    let random = || RandomState::new().build_hasher().finish();
    let mut nonce = [0; NONCE_SIZE];
    nonce[..8].copy_from_slice(&random().to_be_bytes());
    nonce[8..].copy_from_slice(&random().to_be_bytes());
    nonce
}

fn question(nonce: &[u8; NONCE_SIZE], fingerprint: &str) -> Vec<u8> {
    let proof = proof(QUESTION, nonce, fingerprint);
    [&QUESTION[..], &[VERSION], nonce, &proof].concat()
}

/// what the device with this fingerprint answers to `datagram`, if that asks for it
fn answer(datagram: &[u8], fingerprint: &str) -> Option<Vec<u8>> {
    let (version, rest) = datagram.strip_prefix(QUESTION)?.split_first()?;
    let (nonce, wanted) = rest.split_at_checked(NONCE_SIZE)?;
    if *version != VERSION || wanted != proof(QUESTION, nonce, fingerprint) {
        return None;
    }
    let proof = proof(ANSWER, nonce, fingerprint);
    Some([&ANSWER[..], &[VERSION], &proof].concat())
}

/// The address of the device with this fingerprint that listens on `port`, if it is in one of
/// the networks of this computer. Takes some seconds if it is not.
pub(crate) async fn find(fingerprint: &str, port: u16) -> io::Result<Option<IpAddr>> {
    let networks = tokio::task::spawn_blocking(networks).await??;
    let socket = UdpSocket::bind((LOCAL_IP, 0)).await?;
    socket.set_broadcast(true)?;
    let question = question(&nonce(), fingerprint);
    let expected = answer(&question, fingerprint).expect("asks for it");
    for pause in PAUSES {
        for &network in &networks {
            // such as a virtual network that is not in use
            if let Err(e) = socket.send_to(&question, (network, port)).await {
                log::debug!("cannot search in {network}: {e}");
            }
        }
        if let Ok(ip) = timeout(pause, answered(&socket, &expected)).await {
            return Ok(Some(ip));
        }
    }
    Ok(None)
}

async fn answered(socket: &UdpSocket, expected: &[u8]) -> IpAddr {
    let mut buf = [0; 64];
    loop {
        match socket.recv_from(&mut buf).await {
            Ok((len, from)) if buf[..len] == *expected => return from.ip(),
            Ok(_) => {}
            // Windows: the datagram is longer, or nobody listened where a question went
            Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
        }
    }
}

/// The broadcast addresses of the networks this computer is in. Not those of tunnels, which
/// have none.
fn networks() -> io::Result<Vec<Ipv4Addr>> {
    if cfg!(test) {
        return Ok(vec![Ipv4Addr::LOCALHOST]);
    }
    let interfaces = if_addrs::get_if_addrs()?;
    let mut networks: Vec<_> = interfaces
        .into_iter()
        .filter_map(|interface| match interface.addr {
            if_addrs::IfAddr::V4(addr) => broadcast(addr.ip, addr.netmask),
            if_addrs::IfAddr::V6(_) => None,
        })
        .collect();
    networks.sort();
    networks.dedup();
    Ok(networks)
}

fn broadcast(ip: Ipv4Addr, mask: Ipv4Addr) -> Option<Ipv4Addr> {
    let hosts = !mask.to_bits();
    // the two addresses of a /31 are both devices
    (!ip.is_loopback() && hosts > 1).then(|| Ipv4Addr::from_bits(ip.to_bits() | hosts))
}

/// Like [`webrtc_dtls::listener::listen`], and answers who looks for the device that has the
/// certificate of `config`.
pub(crate) async fn listen(
    addr: SocketAddr,
    config: Config,
) -> Result<DTLSListener, webrtc_dtls::Error> {
    let certificate = config.certificates.first();
    let certificate = certificate.ok_or(webrtc_dtls::Error::ErrNoCertificates)?;
    let own = crypto::certificate_fingerprint(certificate);
    listen_as(addr, config, own.into()).await
}

/// `own`: the fingerprint of the device to answer for
pub(crate) async fn listen_as(
    addr: SocketAddr,
    config: Config,
    own: Arc<str>,
) -> Result<DTLSListener, webrtc_dtls::Error> {
    let accepted = own.clone();
    let mut listen_config = ListenConfig {
        // Nothing is kept for other datagrams, such as questions for other devices.
        accept_filter: Some(Box::new(move |datagram| {
            let accept = is_handshake(datagram) || answer(datagram, &accepted).is_some();
            Box::pin(async move { accept })
        })),
        ..Default::default()
    };
    let parent = Box::new(listen_config.listen(addr).await?);
    DTLSListener::new(Arc::new(Front { parent, own }), config)
}

/// whether this is a DTLS record of the type that begins a connection
fn is_handshake(datagram: &[u8]) -> bool {
    const HANDSHAKE: u8 = 22;
    const HEADER: usize = 13;
    // of all versions
    const MAJOR: u8 = 254;
    match datagram {
        [HANDSHAKE, MAJOR, ..] if datagram.len() > HEADER => {
            let len = u16::from_be_bytes([datagram[11], datagram[12]]);
            datagram.len() >= HEADER + usize::from(len)
        }
        _ => false,
    }
}

/// answers the questions and passes on the connections
struct Front {
    parent: Box<dyn Listener + Send + Sync>,
    own: Arc<str>,
}

type ArcConn = Arc<dyn Conn + Send + Sync>;

#[async_trait]
impl Listener for Front {
    async fn accept(&self) -> Result<(ArcConn, SocketAddr), Error> {
        loop {
            let (conn, addr) = self.parent.accept().await?;
            // what it was accepted for
            let mut first = vec![0; 8192];
            let len = conn.recv(&mut first).await?;
            first.truncate(len);
            if answer(&first, &self.own).is_none() {
                let first = Mutex::new(Some(first));
                return Ok((Arc::new(Opened { first, conn }), addr));
            }
            log::debug!("{addr} looks for this device");
            tokio::spawn(timeout(ANSWERING, reply(conn, first, self.own.clone())));
        }
    }

    async fn close(&self) -> Result<(), Error> {
        self.parent.close().await
    }

    async fn addr(&self) -> Result<SocketAddr, Error> {
        self.parent.addr().await
    }
}

async fn reply(conn: ArcConn, mut datagram: Vec<u8>, own: Arc<str>) {
    loop {
        if let Some(answer) = answer(&datagram, &own) {
            let _ = conn.send(&answer).await;
        }
        datagram.resize(8192, 0);
        match conn.recv(&mut datagram).await {
            Ok(len) => datagram.truncate(len),
            Err(_) => return,
        }
    }
}

/// a connection whose first datagram was already received
struct Opened {
    first: Mutex<Option<Vec<u8>>>,
    conn: ArcConn,
}

impl Opened {
    fn first(&self, buf: &mut [u8]) -> Option<usize> {
        let first = self.first.lock().expect("lock").take()?;
        let len = first.len().min(buf.len());
        buf[..len].copy_from_slice(&first[..len]);
        Some(len)
    }
}

#[async_trait]
impl Conn for Opened {
    async fn connect(&self, addr: SocketAddr) -> Result<(), Error> {
        self.conn.connect(addr).await
    }

    async fn recv(&self, buf: &mut [u8]) -> Result<usize, Error> {
        match self.first(buf) {
            Some(len) => Ok(len),
            None => self.conn.recv(buf).await,
        }
    }

    async fn recv_from(&self, buf: &mut [u8]) -> Result<(usize, SocketAddr), Error> {
        match (self.first(buf), self.conn.remote_addr()) {
            (Some(len), Some(addr)) => Ok((len, addr)),
            _ => self.conn.recv_from(buf).await,
        }
    }

    async fn send(&self, buf: &[u8]) -> Result<usize, Error> {
        self.conn.send(buf).await
    }

    async fn send_to(&self, buf: &[u8], target: SocketAddr) -> Result<usize, Error> {
        self.conn.send_to(buf, target).await
    }

    fn local_addr(&self) -> Result<SocketAddr, Error> {
        self.conn.local_addr()
    }

    fn remote_addr(&self) -> Option<SocketAddr> {
        self.conn.remote_addr()
    }

    async fn close(&self) -> Result<(), Error> {
        self.conn.close().await
    }

    fn as_any(&self) -> &(dyn Any + Send + Sync) {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connect::tests::{certificate, keys, local};
    use crate::listen::server_config;

    const OWN: &str = "aa:bb";

    #[test]
    fn only_the_wanted_device_answers() {
        let asked = question(&nonce(), OWN);
        assert!(answer(&asked, "aa:bc").is_none());
        let answered = answer(&asked, OWN).unwrap();
        // it cannot be used to flood someone else
        assert!(answered.len() < asked.len());
        // nothing answers to an answer
        assert!(answer(&answered, OWN).is_none());
        assert_ne!(asked, question(&nonce(), OWN));
    }

    #[test]
    fn the_format_stays_the_same() {
        let asked = question(&[7; NONCE_SIZE], OWN);
        assert_eq!(
            &asked[..23],
            b"PERRY?\x01\x07\x07\x07\x07\x07\x07\x07\x07\x07\x07\x07\x07\x07\x07\x07\x07"
        );
        assert_eq!(asked.len(), 55);
        let answered = answer(&asked, OWN).unwrap();
        assert_eq!(&answered[..7], b"PERRY!\x01");
        assert_eq!(answered.len(), 39);
    }

    #[test]
    fn broken_questions_are_not_answered() {
        let asked = question(&nonce(), OWN);
        for len in 0..asked.len() {
            assert!(answer(&asked[..len], OWN).is_none());
        }
        assert!(answer(&[&asked[..], b"x"].concat(), OWN).is_none());
        let mut newer = asked;
        newer[6] = VERSION + 1;
        assert!(answer(&newer, OWN).is_none());
    }

    #[test]
    fn a_question_is_not_a_handshake() {
        assert!(!is_handshake(&question(&nonce(), OWN)));
        assert!(!is_handshake(&[]));
        let record = |kind: u8, len: u8| {
            [
                &[kind, 254, 253, 0, 0, 0, 0, 0, 0, 0, 0, 0, len],
                &[1; 4][..],
            ]
            .concat()
        };
        assert!(is_handshake(&record(22, 4)));
        // cut off, and application data
        assert!(!is_handshake(&record(22, 5)));
        assert!(!is_handshake(&record(23, 4)));
    }

    #[test]
    fn networks_have_a_broadcast_address() {
        let broadcast = |ip: &str, mask: &str| {
            broadcast(ip.parse().unwrap(), mask.parse().unwrap()).map(|ip| ip.to_string())
        };
        let home = broadcast("192.168.18.42", "255.255.255.0");
        assert_eq!(home.as_deref(), Some("192.168.18.255"));
        let large = broadcast("10.1.2.3", "255.255.0.0");
        assert_eq!(large.as_deref(), Some("10.1.255.255"));
        assert_eq!(broadcast("100.64.0.1", "255.255.255.255"), None);
        assert_eq!(broadcast("10.0.0.1", "255.255.255.254"), None);
        assert_eq!(broadcast("127.0.0.1", "255.0.0.0"), None);
    }

    #[tokio::test]
    async fn a_listening_device_is_found() {
        local(async {
            let cert = certificate();
            let own = crypto::certificate_fingerprint(&cert);
            let config = server_config(cert, keys([]), |_| {});
            let addr = SocketAddr::new(LOCAL_IP, 0);
            let listener = Arc::new(listen(addr, config).await.unwrap());
            let port = listener.addr().await.unwrap().port();
            let accepting = listener.clone();
            let accepting = tokio::spawn(async move { accepting.accept().await.map(|_| ()) });

            assert_eq!(find(&own, port).await.unwrap(), Some(LOCAL_IP));
            assert_eq!(find(OWN, port).await.unwrap(), None);
            // questions are no connections
            assert!(!accepting.is_finished());
            accepting.abort();
        })
        .await;
    }
}

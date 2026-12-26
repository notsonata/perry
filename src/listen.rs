use futures::{Stream, StreamExt};
use input_stream::{Message, RECEIVE_BUFFER_SIZE};
use lan_mouse_proto::{MAX_EVENT_SIZE, ProtoEvent, ProtocolError};
use local_channel::mpsc::{Receiver, Sender, channel};
use std::{
    collections::VecDeque,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    rc::Rc,
    sync::{Arc, Mutex},
    time::Duration,
};
use thiserror::Error;
use tokio::{
    sync::Mutex as AsyncMutex,
    task::{JoinHandle, spawn_local},
};
use tokio_util::sync::CancellationToken;
use webrtc_dtls::{
    config::{ClientAuthType::RequireAnyClientCert, Config, ExtendedMasterSecretType},
    conn::DTLSConn,
    crypto::Certificate,
};
use webrtc_util::{Conn, Error, conn::Listener};

use crate::clipboard::{Clipboard, ClipboardConnection};
use crate::crypto::{self, AuthorizedKeys};
use crate::search::listen;
use crate::settings_sync::{self, SettingsConnection, SettingsSync};

#[derive(Error, Debug)]
pub enum ListenerCreationError {
    #[error(transparent)]
    WebrtcUtil(#[from] webrtc_util::Error),
    #[error(transparent)]
    WebrtcDtls(#[from] webrtc_dtls::Error),
}

type ArcConn = Arc<dyn Conn + Send + Sync>;

/// What sockets are bound to: every network. Tests stay on this computer, or the Windows
/// firewall asks the user about the test program.
pub(crate) const LOCAL_IP: IpAddr = IpAddr::V4(if cfg!(test) {
    Ipv4Addr::LOCALHOST
} else {
    Ipv4Addr::UNSPECIFIED
});

/// an accepted connection
#[derive(Clone)]
struct Accepted {
    conn: ArcConn,
    /// ends [`read_loop`]
    closed: CancellationToken,
}

impl Accepted {
    /// Ends [`read_loop`], which lets go of what it holds for the connection. Without a
    /// network, [`Conn::close`] can return before the loop has been told, and `recv` then
    /// never returns.
    async fn close(&self) {
        self.closed.cancel();
        let _ = self.conn.close().await;
    }
}

type Conns = Rc<AsyncMutex<Vec<(SocketAddr, Accepted)>>>;

pub(crate) enum ListenEvent {
    Msg {
        event: ProtoEvent,
        addr: SocketAddr,
    },
    /// frame of an input stream
    Frame {
        frame: Vec<u8>,
        addr: SocketAddr,
    },
    Accept {
        addr: SocketAddr,
        fingerprint: String,
    },
    Rejected {
        fingerprint: String,
    },
    /// the connection is gone
    Closed {
        addr: SocketAddr,
    },
}

pub(crate) struct LanMouseListener {
    listen_rx: Receiver<ListenEvent>,
    listen_tx: Sender<ListenEvent>,
    listen_task: JoinHandle<()>,
    conns: Conns,
    request_port_change: Sender<u16>,
    port_changed: Receiver<Result<u16, ListenerCreationError>>,
    authorized_keys: AuthorizedKeys,
    clipboard: Clipboard,
}

/// DTLS configuration for incoming connections: clients must present an authorized certificate
pub(crate) fn server_config(
    cert: Certificate,
    authorized_keys: AuthorizedKeys,
    on_rejected: impl Fn(String) + Send + Sync + 'static,
) -> Config {
    Config {
        certificates: vec![cert],
        extended_master_secret: ExtendedMasterSecretType::Require,
        client_auth: RequireAnyClientCert,
        verify_peer_certificate: Some(crypto::peer_verifier(authorized_keys, on_rejected)),
        ..Default::default()
    }
}

impl LanMouseListener {
    pub(crate) async fn new(
        port: u16,
        cert: Certificate,
        authorized_keys: AuthorizedKeys,
        clipboard: Clipboard,
        settings: SettingsSync,
    ) -> Result<Self, ListenerCreationError> {
        let (listen_tx, listen_rx) = channel();
        let (request_port_change, mut request_port_change_rx) = channel();
        let (port_changed_tx, port_changed) = channel();
        let connection_attempts: Arc<Mutex<VecDeque<String>>> = Default::default();

        let cfg = {
            let connection_attempts = connection_attempts.clone();
            server_config(cert, authorized_keys.clone(), move |fingerprint| {
                connection_attempts
                    .lock()
                    .expect("lock")
                    .push_back(fingerprint);
            })
        };

        let listen_addr = SocketAddr::new(LOCAL_IP, port);
        let mut listener = listen(listen_addr, cfg.clone()).await?;

        let conns: Conns = Rc::new(AsyncMutex::new(Vec::new()));

        let conns_clone = conns.clone();
        let listen_task: JoinHandle<()> = {
            let listen_tx = listen_tx.clone();
            let connection_attempts = connection_attempts.clone();
            let clipboard = clipboard.clone();
            spawn_local(async move {
                loop {
                    let sleep = tokio::time::sleep(Duration::from_secs(2));
                    tokio::select! {
                        /* workaround for https://github.com/webrtc-rs/webrtc/issues/614 */
                        _ = sleep => continue,
                        c = listener.accept() => match c {
                            Ok((conn, addr)) => {
                                log::info!("dtls client connected, ip: {addr}");
                                let accepted = Accepted { conn: conn.clone(), closed: CancellationToken::new() };
                                let mut conns = conns_clone.lock().await;
                                conns.push((addr, accepted.clone()));
                                let dtls_conn: &DTLSConn = conn.as_any().downcast_ref().expect("dtls conn");
                                let certs = dtls_conn.connection_state().await.peer_certificates;
                                let cert = certs.first().expect("cert");
                                let fingerprint = crypto::generate_fingerprint(cert);
                                let clipboard_conn = clipboard.opened(conn.clone(), fingerprint.clone());
                                let settings_conn = settings.opened(conn.clone(), addr, None, fingerprint.clone());
                                listen_tx.send(ListenEvent::Accept { addr, fingerprint }).expect("channel closed");
                                spawn_local(read_loop(conns_clone.clone(), addr, accepted, listen_tx.clone(), clipboard_conn, settings_conn));
                            },
                            Err(e) => {
                                if let Error::Std(ref e) = e {
                                    if let Some(e) = e.0.downcast_ref::<webrtc_dtls::Error>() {
                                        match e {
                                            webrtc_dtls::Error::ErrVerifyDataMismatch => {
                                                if let Some(fingerprint) = connection_attempts.lock().expect("lock").pop_front() {
                                                    listen_tx.send(ListenEvent::Rejected { fingerprint }).expect("channel closed");
                                                }
                                            }
                                            _ => log::warn!("accept: {e}"),
                                        }
                                    } else {
                                        log::warn!("accept: {e:?}");
                                    }
                                } else {
                                    log::warn!("accept: {e:?}");
                                }
                            }
                        },
                        port = request_port_change_rx.recv() => {
                            let port = port.expect("channel closed");
                            let listen_addr = SocketAddr::new(LOCAL_IP, port);
                            match listen(listen_addr, cfg.clone()).await {
                                Ok(new_listener) => {
                                    let _ = listener.close().await;
                                    listener = new_listener;
                                    port_changed_tx.send(Ok(port)).expect("channel closed");
                                }
                                Err(e) => {
                                    log::warn!("unable to change port: {e}");
                                    port_changed_tx.send(Err(e.into())).expect("channel closed");
                                }
                            };
                        },
                    };
                }
            })
        };

        Ok(Self {
            conns,
            listen_rx,
            listen_tx,
            listen_task,
            port_changed,
            request_port_change,
            authorized_keys,
            clipboard,
        })
    }

    /// whether the approval a connection was accepted with still stands
    pub(crate) fn is_authorized(&self, fingerprint: &str) -> bool {
        crypto::is_authorized(&self.authorized_keys, fingerprint)
    }

    pub(crate) async fn close(&self, addr: SocketAddr) {
        let closed = {
            let mut conns = self.conns.lock().await;
            let (closed, open) = conns.drain(..).partition(|(a, _)| *a == addr);
            *conns = open;
            closed
        };
        let closed: Vec<(SocketAddr, Accepted)> = closed;
        for (_, accepted) in closed {
            accepted.close().await;
        }
    }

    pub(crate) fn request_port_change(&mut self, port: u16) {
        self.request_port_change.send(port).expect("channel closed");
    }

    pub(crate) async fn port_changed(&mut self) -> Result<u16, ListenerCreationError> {
        self.port_changed.recv().await.expect("channel closed")
    }

    pub(crate) async fn terminate(&mut self) {
        self.listen_task.abort();
        let conns = self.conns.lock().await;
        for (_, accepted) in conns.iter() {
            accepted.close().await;
        }
        self.listen_tx.close();
    }

    pub(crate) async fn reply(&self, addr: SocketAddr, event: ProtoEvent) {
        log::trace!("reply {event} >=>=>=>=>=> {addr}");
        let (buf, len): ([u8; MAX_EVENT_SIZE], usize) = event.into();
        self.reply_raw(addr, &buf[..len]).await
    }

    /// tell the peer whether clipboard texts are welcome
    pub(crate) async fn announce_clipboard(&self, addr: SocketAddr) {
        if let Some(announcement) = self.clipboard.announcement() {
            self.reply_raw(addr, &announcement).await;
        }
    }

    /// tell the peer that it may send settings
    pub(crate) async fn announce_settings(&self, addr: SocketAddr) {
        self.reply_raw(addr, &settings_sync::ANNOUNCEMENT).await;
    }

    /// send a datagram that is not a [`ProtoEvent`]
    pub(crate) async fn reply_raw(&self, addr: SocketAddr, datagram: &[u8]) {
        let conns = self.conns.lock().await;
        for (a, accepted) in conns.iter() {
            if *a == addr {
                let _ = accepted.conn.send(datagram).await;
            }
        }
    }

    pub(crate) async fn get_certificate_fingerprint(&self, addr: SocketAddr) -> Option<String> {
        if let Some(conn) = self
            .conns
            .lock()
            .await
            .iter()
            .find(|(a, _)| *a == addr)
            .map(|(_, c)| c.conn.clone())
        {
            let conn: &DTLSConn = conn.as_any().downcast_ref().expect("dtls conn");
            let certs = conn.connection_state().await.peer_certificates;
            let cert = certs.first()?;
            let fingerprint = crypto::generate_fingerprint(cert);
            Some(fingerprint)
        } else {
            None
        }
    }
}

impl Stream for LanMouseListener {
    type Item = ListenEvent;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        self.listen_rx.poll_next_unpin(cx)
    }
}

/// decode a datagram that is not part of an input stream
pub(crate) fn decode_event(datagram: &[u8]) -> Result<ProtoEvent, ProtocolError> {
    let mut buf = [0u8; MAX_EVENT_SIZE];
    let len = datagram.len().min(MAX_EVENT_SIZE);
    buf[..len].copy_from_slice(&datagram[..len]);
    buf.try_into()
}

async fn read_loop(
    conns: Conns,
    addr: SocketAddr,
    accepted: Accepted,
    dtls_tx: Sender<ListenEvent>,
    clipboard: ClipboardConnection,
    settings: SettingsConnection,
) -> Result<(), Error> {
    let conn = &accepted.conn;
    let mut b = [0u8; RECEIVE_BUFFER_SIZE];

    loop {
        let received = tokio::select! {
            received = conn.recv(&mut b) => received,
            _ = accepted.closed.cancelled() => break,
        };
        let Ok(len) = received else { break };
        if clipboard.received(&b[..len]) || settings.received(&b[..len]) {
            continue;
        }
        match Message::decode(&b[..len]) {
            Some(Message::Frame(frame)) => {
                let frame = frame.to_vec();
                dtls_tx
                    .send(ListenEvent::Frame { frame, addr })
                    .expect("channel closed");
                continue;
            }
            // only of interest to the side that sends input
            Some(_) => continue,
            None => {}
        }
        match decode_event(&b[..len]) {
            Ok(event) => dtls_tx
                .send(ListenEvent::Msg { event, addr })
                .expect("channel closed"),
            Err(e) => {
                // Skip the malformed/unknown datagram and keep
                // listening. Each DTLS recv returns one full
                // datagram, so a parse error here can't desync a
                // stream; the next call gets a fresh, framed
                // message. This makes the protocol forward-
                // compatible: a peer running a newer Lan Mouse
                // version can introduce additional event types
                // and old peers will simply ignore them rather
                // than dropping the connection.
                log::debug!("ignoring undecodable event from {addr}: {e}");
            }
        }
    }
    log::info!("dtls client disconnected {addr:?}");
    conns
        .lock()
        .await
        .retain(|(_, c)| !Arc::ptr_eq(&c.conn, conn));
    // the receiver is only gone during shutdown
    let _ = dtls_tx.send(ListenEvent::Closed { addr });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clipboard::Clipboard;
    use crate::connect::tests::local;
    use tokio::time::timeout;

    /// A connection that is closed but whose `recv` does not return, as one that cannot send
    /// the alert is.
    #[tokio::test]
    async fn closing_a_connection_ends_what_is_kept_for_it() {
        local(async {
            let keys = AuthorizedKeys::default();
            let (settings, _) = SettingsSync::new(keys);
            let clipboard = Clipboard::unsupported();
            let socket = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let addr = socket.local_addr().unwrap();
            let conn: ArcConn = Arc::new(socket);
            let accepted = Accepted {
                conn: conn.clone(),
                closed: CancellationToken::new(),
            };
            let conns: Conns = Rc::new(AsyncMutex::new(vec![(addr, accepted.clone())]));
            let fingerprint = "aa".to_owned();
            let clipboard_conn = clipboard.opened(conn.clone(), fingerprint.clone());
            let settings_conn = settings.opened(conn, addr, None, fingerprint);
            let (tx, mut events) = channel();
            let read = spawn_local(read_loop(
                conns.clone(),
                addr,
                accepted.clone(),
                tx,
                clipboard_conn,
                settings_conn,
            ));
            tokio::task::yield_now().await;
            assert!(!read.is_finished());
            assert_eq!(settings.connection_count(), 1);

            accepted.close().await;
            timeout(Duration::from_secs(1), read)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert_eq!(settings.connection_count(), 0);
            assert!(conns.lock().await.is_empty());
            assert!(matches!(
                events.recv().await,
                Some(ListenEvent::Closed { .. })
            ));
        })
        .await
    }
}

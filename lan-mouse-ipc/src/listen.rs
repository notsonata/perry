use futures::{
    Stream, StreamExt,
    stream::{BoxStream, SelectAll, unfold},
};
#[cfg(unix)]
use std::path::PathBuf;
use std::{
    collections::VecDeque,
    io::ErrorKind,
    pin::Pin,
    task::{Context, Poll},
};

use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWriteExt, BufReader, WriteHalf};

/// longest a frontend may take to accept one event before it is disconnected
const FRONTEND_SEND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(1);

#[cfg(unix)]
use tokio::net::UnixListener;
#[cfg(unix)]
use tokio::net::UnixStream;

#[cfg(windows)]
use tokio::net::TcpListener;
#[cfg(windows)]
use tokio::net::TcpStream;

use crate::{FrontendEvent, FrontendRequest, IpcError, IpcListenerCreationError};

pub struct AsyncFrontendListener {
    #[cfg(windows)]
    listener: TcpListener,
    #[cfg(unix)]
    listener: UnixListener,
    #[cfg(unix)]
    socket_path: PathBuf,
    /// lines received per connection, `None` once it is closed or failed
    line_streams: SelectAll<BoxStream<'static, (FrontendId, Option<String>)>>,
    #[cfg(unix)]
    tx_streams: Vec<(FrontendId, WriteHalf<UnixStream>)>,
    #[cfg(windows)]
    tx_streams: Vec<(FrontendId, WriteHalf<TcpStream>)>,
    next_id: FrontendId,
    helpers: Helpers,
}

/// numbers the connections
type FrontendId = u64;

/// which frontends are the helpers of the app that are ready
#[derive(Default)]
struct Helpers {
    files: Option<FrontendId>,
    media: Option<FrontendId>,
    /// that some are gone, which is still to be reported
    gone: VecDeque<FrontendRequest>,
}

impl Helpers {
    /// Returns whether the request of this frontend counts. That a helper is gone does not if
    /// another one has replaced it, or if it was none.
    fn requested(&mut self, id: FrontendId, request: &FrontendRequest) -> bool {
        let (helper, port) = match request {
            FrontendRequest::FilesReady(port) => (&mut self.files, port),
            FrontendRequest::MediaReady(port) => (&mut self.media, port),
            _ => return true,
        };
        match port {
            Some(_) => *helper = Some(id),
            None => return helper.take_if(|helper| *helper == id).is_some(),
        }
        true
    }

    /// this frontend is gone, or does not get any events any more
    fn lost(&mut self, id: FrontendId) {
        for gone in [
            FrontendRequest::FilesReady(None),
            FrontendRequest::MediaReady(None),
        ] {
            if self.requested(id, &gone) {
                self.gone.push_back(gone);
            }
        }
    }
}

/// the lines a frontend sends, then `None` once
fn lines(
    id: FrontendId,
    rx: impl AsyncRead + Send + Unpin + 'static,
) -> BoxStream<'static, (FrontendId, Option<String>)> {
    let lines = BufReader::new(rx).lines();
    unfold(Some(lines), move |lines| async move {
        let mut lines = lines?;
        match lines.next_line().await {
            Ok(Some(line)) => Some(((id, Some(line)), Some(lines))),
            Ok(None) | Err(_) => Some(((id, None), None)),
        }
    })
    .boxed()
}

impl AsyncFrontendListener {
    pub async fn new() -> Result<Self, IpcListenerCreationError> {
        #[cfg(unix)]
        let (socket_path, listener) = {
            let socket_path = crate::default_socket_path()?;

            log::debug!("remove socket: {socket_path:?}");
            if socket_path.exists() {
                // try to connect to see if some other instance
                // of lan-mouse is already running
                match UnixStream::connect(&socket_path).await {
                    // connected -> lan-mouse is already running
                    Ok(_) => return Err(IpcListenerCreationError::AlreadyRunning),
                    // lan-mouse is not running but a socket was left behind
                    Err(e) => {
                        log::debug!("{socket_path:?}: {e} - removing left behind socket");
                        let _ = std::fs::remove_file(&socket_path);
                    }
                }
            }
            let listener = match UnixListener::bind(&socket_path) {
                Ok(ls) => ls,
                // some other lan-mouse instance has bound the socket in the meantime
                Err(e) if e.kind() == ErrorKind::AddrInUse => {
                    return Err(IpcListenerCreationError::AlreadyRunning);
                }
                Err(e) => return Err(IpcListenerCreationError::Bind(e)),
            };
            (socket_path, listener)
        };

        #[cfg(windows)]
        let listener = match TcpListener::bind("127.0.0.1:5252").await {
            Ok(ls) => ls,
            // some other lan-mouse instance has bound the socket in the meantime
            Err(e) if e.kind() == ErrorKind::AddrInUse => {
                return Err(IpcListenerCreationError::AlreadyRunning);
            }
            Err(e) => return Err(IpcListenerCreationError::Bind(e)),
        };

        let adapter = Self {
            listener,
            #[cfg(unix)]
            socket_path,
            line_streams: SelectAll::new(),
            tx_streams: vec![],
            next_id: 0,
            helpers: Helpers::default(),
        };

        Ok(adapter)
    }

    pub async fn broadcast(&mut self, notify: FrontendEvent) {
        // encode event
        let mut json = serde_json::to_string(&notify).unwrap();
        json.push('\n');

        let mut keep = vec![];
        // TODO do simultaneously
        for (id, tx) in self.tx_streams.iter_mut() {
            // Write the whole line: a short `write` would truncate the event
            // and corrupt the next one on the frontend's line reader. Bound
            // the wait, so a frontend that stops reading is dropped instead
            // of stalling the service loop.
            let sent =
                tokio::time::timeout(FRONTEND_SEND_TIMEOUT, tx.write_all(json.as_bytes())).await;
            if !matches!(sent, Ok(Ok(()))) {
                keep.push(false);
                // It would not notice otherwise, as the other half keeps the connection.
                let _ = tokio::time::timeout(FRONTEND_SEND_TIMEOUT, tx.shutdown()).await;
                self.helpers.lost(*id);
                continue;
            }
            keep.push(true);
        }

        // could not find a better solution because async
        let mut keep = keep.into_iter();
        self.tx_streams.retain(|_| keep.next().unwrap());
    }
}

#[cfg(unix)]
impl Drop for AsyncFrontendListener {
    fn drop(&mut self) {
        log::debug!("remove socket: {:?}", self.socket_path);
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

impl Stream for AsyncFrontendListener {
    type Item = Result<FrontendRequest, IpcError>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        // Has to be polled until it is pending (or empty), otherwise we are not
        // woken up for further requests.
        loop {
            if let Some(gone) = self.helpers.gone.pop_front() {
                return Poll::Ready(Some(Ok(gone)));
            }
            let Poll::Ready(Some((id, line))) = self.line_streams.poll_next_unpin(cx) else {
                break;
            };
            let Some(line) = line else {
                // drops the connection, which tells the frontend that we read everything
                self.tx_streams.retain(|(tx_id, _)| *tx_id != id);
                self.helpers.lost(id);
                continue;
            };
            let request = serde_json::from_str(line.as_str());
            if let Ok(request) = &request {
                if !self.helpers.requested(id, request) {
                    continue;
                }
            }
            return Poll::Ready(Some(request.map_err(|e| e.into())));
        }
        let mut sync = false;
        while let Poll::Ready(Ok((stream, _))) = self.listener.poll_accept(cx) {
            let (rx, tx) = tokio::io::split(stream);
            let id = self.next_id;
            self.next_id += 1;
            self.line_streams.push(lines(id, rx));
            self.tx_streams.push((id, tx));
            sync = true;
        }
        if sync {
            Poll::Ready(Some(Ok(FrontendRequest::Sync)))
        } else {
            Poll::Pending
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// a listener at an address of its own, never that of the real service
    fn listener(name: &str) -> AsyncFrontendListener {
        let name = format!("perry-ipc-{}-{name}.sock", std::process::id());
        let socket_path = std::env::temp_dir().join(name);
        let _ = std::fs::remove_file(&socket_path);
        AsyncFrontendListener {
            listener: UnixListener::bind(&socket_path).expect("bind"),
            socket_path,
            line_streams: SelectAll::new(),
            tx_streams: vec![],
            next_id: 0,
            helpers: Helpers::default(),
        }
    }

    async fn connect(listener: &mut AsyncFrontendListener) -> UnixStream {
        let stream = UnixStream::connect(&listener.socket_path).await;
        assert_eq!(next(listener).await, FrontendRequest::Sync);
        stream.expect("connect")
    }

    async fn next(listener: &mut AsyncFrontendListener) -> FrontendRequest {
        let limit = std::time::Duration::from_secs(5);
        let next = tokio::time::timeout(limit, listener.next()).await;
        next.expect("no request").expect("closed").expect("invalid")
    }

    async fn send(stream: &mut UnixStream, request: &FrontendRequest) {
        let line = serde_json::to_string(request).unwrap() + "\n";
        stream.write_all(line.as_bytes()).await.unwrap();
    }

    const READY: FrontendRequest = FrontendRequest::FilesReady(Some(7));
    const GONE: FrontendRequest = FrontendRequest::FilesReady(None);

    #[tokio::test]
    async fn the_file_helper_is_gone_when_its_connection_is() {
        let mut listener = listener("gone");
        let mut window = connect(&mut listener).await;
        let mut helper = connect(&mut listener).await;
        send(&mut helper, &READY).await;
        assert_eq!(next(&mut listener).await, READY);
        // others come and go
        send(&mut window, &FrontendRequest::Create).await;
        assert_eq!(next(&mut listener).await, FrontendRequest::Create);
        drop(window);
        drop(helper);
        assert_eq!(next(&mut listener).await, GONE);
        // only once
        let mut window = connect(&mut listener).await;
        send(&mut window, &FrontendRequest::Create).await;
        assert_eq!(next(&mut listener).await, FrontendRequest::Create);
    }

    #[tokio::test]
    async fn a_file_helper_that_was_replaced_does_not_take_the_new_one_along() {
        let mut listener = listener("replaced");
        let mut old = connect(&mut listener).await;
        send(&mut old, &READY).await;
        assert_eq!(next(&mut listener).await, READY);
        let mut new = connect(&mut listener).await;
        send(&mut new, &READY).await;
        assert_eq!(next(&mut listener).await, READY);
        send(&mut old, &GONE).await;
        drop(old);
        send(&mut new, &FrontendRequest::Create).await;
        assert_eq!(next(&mut listener).await, FrontendRequest::Create);
        send(&mut new, &GONE).await;
        assert_eq!(next(&mut listener).await, GONE);
    }

    #[tokio::test]
    async fn each_helper_counts_for_itself() {
        let mut listener = listener("kinds");
        let media = FrontendRequest::MediaReady(Some(8));
        let mut files = connect(&mut listener).await;
        send(&mut files, &READY).await;
        assert_eq!(next(&mut listener).await, READY);
        let mut helper = connect(&mut listener).await;
        send(&mut helper, &media).await;
        assert_eq!(next(&mut listener).await, media);
        drop(files);
        assert_eq!(next(&mut listener).await, GONE);
        drop(helper);
        let gone = FrontendRequest::MediaReady(None);
        assert_eq!(next(&mut listener).await, gone);
    }

    #[tokio::test]
    async fn a_frontend_that_is_cut_off_notices_it() {
        use tokio::io::AsyncReadExt;
        let mut listener = listener("cut-off");
        let mut helper = connect(&mut listener).await;
        send(&mut helper, &READY).await;
        assert_eq!(next(&mut listener).await, READY);
        // more than fits while nothing is read
        let long = FrontendEvent::PublicKeyFingerprint("x".repeat(4 << 20));
        listener.broadcast(long).await;
        assert_eq!(next(&mut listener).await, GONE);
        let limit = std::time::Duration::from_secs(5);
        let end = tokio::time::timeout(limit, helper.read_to_end(&mut vec![])).await;
        assert!(end.is_ok(), "it still waits for events");
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use crate::connect_async::{finish, split};
    use futures::future;
    use std::time::Duration;
    use tokio::{io::AsyncReadExt, time::timeout};

    async fn listener() -> (AsyncFrontendListener, std::net::SocketAddr) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let listener = AsyncFrontendListener {
            listener,
            line_streams: SelectAll::new(),
            tx_streams: vec![],
            next_id: 0,
            helpers: Helpers::default(),
        };
        (listener, addr)
    }

    async fn next(listener: &mut AsyncFrontendListener) -> FrontendRequest {
        timeout(Duration::from_secs(2), listener.next())
            .await
            .expect("request not received")
            .unwrap()
            .unwrap()
    }

    #[tokio::test]
    async fn reset_connection_does_not_block_others() {
        let (mut listener, addr) = listener().await;
        let mut gui = TcpStream::connect(addr).await.unwrap();
        assert_eq!(next(&mut listener).await, FrontendRequest::Sync);

        // closing a connection with unread data resets it
        for _ in 0..2 {
            let mut other = TcpStream::connect(addr).await.unwrap();
            assert_eq!(next(&mut listener).await, FrontendRequest::Sync);
            listener.broadcast(FrontendEvent::Deleted(0)).await;
            other.read_exact(&mut [0; 1]).await.unwrap();
            other.write_all(b"\"SaveConfiguration\"\n").await.unwrap();
            drop(other);
            // this request may or may not be received
            let _ = timeout(Duration::from_millis(100), listener.next()).await;
        }

        // a separate task, so that only the requests themselves wake up the listener
        tokio::spawn(async move {
            for _ in 0..3 {
                tokio::time::sleep(Duration::from_millis(100)).await;
                gui.write_all(b"\"Create\"\n").await.unwrap();
            }
            future::pending::<()>().await;
        });
        for _ in 0..3 {
            assert_eq!(next(&mut listener).await, FrontendRequest::Create);
        }
        assert_eq!(listener.tx_streams.len(), 1);
    }

    #[tokio::test]
    async fn finished_requests_are_received() {
        let (mut listener, addr) = listener().await;
        for _ in 0..20 {
            let request = async {
                let (rx, mut tx) = split(TcpStream::connect(addr).await.unwrap());
                tx.request(FrontendRequest::Create).await.unwrap();
                finish(rx, tx).await.unwrap();
            };
            let receive = async {
                assert_eq!(next(&mut listener).await, FrontendRequest::Sync);
                listener.broadcast(FrontendEvent::Deleted(0)).await;
                assert_eq!(next(&mut listener).await, FrontendRequest::Create);
                // process the end of the connection
                let _ = timeout(Duration::from_millis(50), listener.next()).await;
            };
            tokio::join!(request, receive);
        }
        assert!(listener.tx_streams.is_empty());
    }
}

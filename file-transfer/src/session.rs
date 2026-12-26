use crate::{
    lock,
    offer::{End, Error},
    receiver::{self, IncomingOffer},
    sender::{OfferOptions, Outgoing, OutgoingOffer},
    wire::{self, ReadError, read_array, varint},
};
use peer_link::{
    Connection,
    quinn::{RecvStream, SendStream},
};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime},
};
use tokio::{
    sync::{Semaphore, mpsc},
    time::timeout,
};
use tokio_util::sync::{CancellationToken, DropGuard};

/// offers of the peer that are open at the same time
const MAX_INCOMING: usize = 8;
/// in bytes
pub const MAX_MESSAGE: usize = 128 * 1024 * 1024;
/// Messages that are received at the same time. More of them wait.
const MESSAGES: usize = 2;
/// messages that nobody has taken yet
const UNREAD: usize = 4;
/// until a new stream has said what it is
const GREETING: Duration = Duration::from_secs(10);

pub(crate) struct Shared {
    pub(crate) connection: Connection,
    pub(crate) token: CancellationToken,
    pub(crate) outgoing: Mutex<HashMap<u64, Arc<Outgoing>>>,
    next_id: AtomicU64,
}

/// Something short of the peer, which this crate does not look into. Without `Debug`, as it
/// may be what somebody has copied.
pub struct Message {
    pub bytes: Vec<u8>,
    /// when the first of it arrived
    pub begun: SystemTime,
}

/// what a stream is for
enum Kind {
    Offer { id: u64, age: Option<Duration> },
    Pull { id: u64, entry: u32 },
    Message,
}

/// The offers of both sides over one connection. It has to be the only user of the streams
/// of the connection. Dropping it cancels all offers, and leaves the connection open.
pub struct Session {
    shared: Arc<Shared>,
    incoming: tokio::sync::Mutex<mpsc::Receiver<IncomingOffer>>,
    messages: tokio::sync::Mutex<mpsc::Receiver<Message>>,
    _cancel: DropGuard,
}

impl Session {
    /// has to be called within a Tokio runtime
    pub fn new(connection: Connection) -> Self {
        let token = CancellationToken::new();
        let shared = Arc::new(Shared {
            connection,
            token: token.clone(),
            outgoing: Mutex::default(),
            next_id: AtomicU64::new(1),
        });
        let (sender, incoming) = mpsc::channel(MAX_INCOMING);
        let (tell, messages) = mpsc::channel(UNREAD);
        let inbox = Inbox {
            offers: sender,
            open_offers: Arc::new(Semaphore::new(MAX_INCOMING)),
            messages: tell,
            open_messages: Arc::new(Semaphore::new(MESSAGES)),
        };
        tokio::spawn(accept(shared.clone(), inbox));
        Self {
            shared,
            incoming: incoming.into(),
            messages: messages.into(),
            _cancel: token.drop_guard(),
        }
    }

    pub fn connection(&self) -> &Connection {
        &self.shared.connection
    }

    /// Offers files and folders. Returns as soon as it is known which of them exist; the
    /// contents of folders are listed afterwards.
    pub async fn offer(
        &self,
        paths: Vec<PathBuf>,
        options: OfferOptions,
    ) -> Result<OutgoingOffer, Error> {
        let id = self.shared.next_id.fetch_add(1, Ordering::Relaxed);
        self.offer_as(id, paths, options).await
    }

    /// The same with an id that both sides know from elsewhere ([`IncomingOffer::id`]). It
    /// must not be the one of another offer that is still open.
    pub async fn offer_as(
        &self,
        id: u64,
        paths: Vec<PathBuf>,
        options: OfferOptions,
    ) -> Result<OutgoingOffer, Error> {
        OutgoingOffer::new(self.shared.clone(), id, paths, options).await
    }

    /// The next offer of the peer. `None` once the connection has ended.
    pub async fn next_offer(&self) -> Option<IncomingOffer> {
        self.incoming.lock().await.recv().await
    }

    /// Sends a message of at most [`MAX_MESSAGE`] bytes, and waits until it has arrived. Two
    /// that are sent at once may arrive in either order. If the future is dropped before the
    /// end, nothing arrives. Versions of the peer that know no messages refuse it.
    pub async fn send(&self, message: &[u8]) -> Result<(), Error> {
        let lost = || Error::Ended(End::Failed);
        if message.len() > MAX_MESSAGE {
            return Err(lost());
        }
        let sending = async {
            let opened = self.shared.connection.quic().open_bi().await;
            let (send, _recv) = opened.map_err(End::from)?;
            let mut stream = Unfinished(send);
            let send = &mut stream.0;
            send.write_all(&[wire::MESSAGE]).await.map_err(End::from)?;
            send.write_all(message).await.map_err(End::from)?;
            send.finish().map_err(|_| lost())?;
            match send.stopped().await {
                Ok(None) => Ok(()),
                Ok(Some(_)) | Err(_) => Err(lost()),
            }
        };
        tokio::select! {
            result = sending => result,
            () = self.shared.token.cancelled() => Err(lost()),
        }
    }

    /// The next message of the peer. `None` once the connection has ended.
    pub async fn next_message(&self) -> Option<Message> {
        self.messages.lock().await.recv().await
    }
}

/// A message on its way. A stream that is just dropped counts as finished, and the peer would
/// take the part that it has got for all of it. If all of it is there, this changes nothing.
struct Unfinished(SendStream);

impl Drop for Unfinished {
    fn drop(&mut self) {
        let _ = self.0.reset(varint(wire::code::CANCELLED));
    }
}

/// where everything goes that the peer begins
#[derive(Clone)]
struct Inbox {
    offers: mpsc::Sender<IncomingOffer>,
    open_offers: Arc<Semaphore>,
    messages: mpsc::Sender<Message>,
    open_messages: Arc<Semaphore>,
}

async fn accept(shared: Arc<Shared>, inbox: Inbox) {
    loop {
        let (send, recv) = tokio::select! {
            stream = shared.connection.quic().accept_bi() => match stream {
                Ok(stream) => stream,
                Err(e) => {
                    log::debug!("no more files: {e}");
                    return;
                }
            },
            () = shared.token.cancelled() => return,
        };
        tokio::spawn(handle(shared.clone(), inbox.clone(), send, recv));
    }
}

async fn handle(shared: Arc<Shared>, inbox: Inbox, mut send: SendStream, mut recv: RecvStream) {
    let greeting = async {
        let [kind] = read_array(&mut recv).await?;
        if kind == wire::MESSAGE {
            return Ok(Kind::Message);
        }
        let id = u64::from_be_bytes(read_array(&mut recv).await?);
        match kind {
            wire::OFFER => Ok(Kind::Offer { id, age: None }),
            wire::COPIED => {
                let age = u64::from_be_bytes(read_array(&mut recv).await?);
                let age = Some(Duration::from_millis(age));
                Ok(Kind::Offer { id, age })
            }
            wire::PULL => {
                let entry = u32::from_be_bytes(read_array(&mut recv).await?);
                Ok(Kind::Pull { id, entry })
            }
            _ => Err(ReadError::Malformed),
        }
    };
    match timeout(GREETING, greeting).await {
        Ok(Ok(Kind::Pull { id, entry })) => {
            let offer = lock(&shared.outgoing).get(&id).cloned();
            match offer {
                Some(offer) => offer.serve(entry, send, recv).await,
                None => {
                    let _ = send.reset(varint(wire::code::CANCELLED));
                }
            }
        }
        Ok(Ok(Kind::Offer { id, age })) => {
            let Ok(_permit) = inbox.open_offers.try_acquire_owned() else {
                let _ = send.reset(varint(wire::code::BUSY));
                let _ = recv.stop(varint(wire::code::BUSY));
                return;
            };
            let age = age.map(|age| (age, SystemTime::now()));
            receiver::run(shared, (id, age), inbox.offers, send, recv).await;
        }
        Ok(Ok(Kind::Message)) => {
            let begun = SystemTime::now();
            // the peer waits meanwhile, as nothing is read
            let Ok(_permit) = inbox.open_messages.acquire_owned().await else {
                return;
            };
            let reading = recv.read_to_end(MAX_MESSAGE);
            let read = tokio::select! {
                read = reading => read,
                () = shared.token.cancelled() => return,
            };
            match read {
                Ok(bytes) => {
                    let _ = inbox.messages.send(Message { bytes, begun }).await;
                }
                Err(e) => {
                    log::debug!("a message did not arrive: {e}");
                    let _ = recv.stop(varint(End::Protocol.code()));
                }
            }
        }
        Ok(Err(_)) | Err(_) => {
            let code = varint(End::Protocol.code());
            let _ = send.reset(code);
            let _ = recv.stop(code);
        }
    }
}

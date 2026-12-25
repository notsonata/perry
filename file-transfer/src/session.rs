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
    time::Duration,
};
use tokio::{
    sync::{Semaphore, mpsc},
    time::timeout,
};
use tokio_util::sync::{CancellationToken, DropGuard};

/// offers of the peer that are open at the same time
const MAX_INCOMING: usize = 8;
/// until a new stream has said what it is
const GREETING: Duration = Duration::from_secs(10);

pub(crate) struct Shared {
    pub(crate) connection: Connection,
    pub(crate) token: CancellationToken,
    pub(crate) outgoing: Mutex<HashMap<u64, Arc<Outgoing>>>,
    next_id: AtomicU64,
}

/// The offers of both sides over one connection. It has to be the only user of the streams
/// of the connection. Dropping it cancels all offers, and leaves the connection open.
pub struct Session {
    shared: Arc<Shared>,
    incoming: tokio::sync::Mutex<mpsc::Receiver<IncomingOffer>>,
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
        tokio::spawn(accept(shared.clone(), sender));
        Self {
            shared,
            incoming: incoming.into(),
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
}

async fn accept(shared: Arc<Shared>, offers: mpsc::Sender<IncomingOffer>) {
    let open_offers = Arc::new(Semaphore::new(MAX_INCOMING));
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
        let (shared, offers) = (shared.clone(), offers.clone());
        let open_offers = open_offers.clone();
        tokio::spawn(async move {
            handle(shared, offers, open_offers, send, recv).await;
        });
    }
}

async fn handle(
    shared: Arc<Shared>,
    offers: mpsc::Sender<IncomingOffer>,
    open_offers: Arc<Semaphore>,
    mut send: SendStream,
    mut recv: RecvStream,
) {
    let greeting = async {
        let [kind] = read_array(&mut recv).await?;
        let id = u64::from_be_bytes(read_array(&mut recv).await?);
        match kind {
            wire::OFFER => Ok((id, None)),
            wire::PULL => Ok((id, Some(u32::from_be_bytes(read_array(&mut recv).await?)))),
            _ => Err(ReadError::Malformed),
        }
    };
    match timeout(GREETING, greeting).await {
        Ok(Ok((id, Some(entry)))) => {
            let offer = lock(&shared.outgoing).get(&id).cloned();
            match offer {
                Some(offer) => offer.serve(entry, send, recv).await,
                None => {
                    let _ = send.reset(varint(wire::code::CANCELLED));
                }
            }
        }
        Ok(Ok((id, None))) => {
            let Ok(_permit) = open_offers.try_acquire_owned() else {
                let _ = send.reset(varint(wire::code::BUSY));
                let _ = recv.stop(varint(wire::code::BUSY));
                return;
            };
            receiver::run(shared, id, offers, send, recv).await;
        }
        Ok(Err(_)) | Err(_) => {
            let code = varint(End::Protocol.code());
            let _ = send.reset(code);
            let _ = recv.stop(code);
        }
    }
}

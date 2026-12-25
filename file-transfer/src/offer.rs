//! What both sides of an offer have in common.

use crate::{
    lock,
    wire::{ReadError, code},
};
use peer_link::quinn;
use std::{future::Future, io, sync::Mutex};
use thiserror::Error;
use tokio_util::sync::CancellationToken;

/// how an offer ended
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum End {
    #[error("done")]
    Done,
    #[error("cancelled here")]
    Cancelled,
    #[error("cancelled on the other computer")]
    CancelledByPeer,
    #[error("refused")]
    Refused,
    #[error("the other computer has too many offers")]
    Busy,
    #[error("nothing happened for too long")]
    Expired,
    #[error("connection lost: {0}")]
    ConnectionLost(String),
    #[error("the other computer does not follow the protocol")]
    Protocol,
    #[error("too many files")]
    TooMany,
    /// what was received could not be written
    #[error("it failed here")]
    Failed,
    #[error("it failed on the other computer")]
    PeerFailed,
}

impl End {
    /// to tell the peer
    pub(crate) fn code(&self) -> u32 {
        match self {
            Self::Refused => code::REFUSED,
            Self::Busy => code::BUSY,
            Self::Expired => code::EXPIRED,
            Self::Protocol => code::PROTOCOL,
            Self::TooMany | Self::Failed | Self::PeerFailed => code::FAILED,
            Self::Done | Self::Cancelled | Self::CancelledByPeer | Self::ConnectionLost(_) => {
                code::CANCELLED
            }
        }
    }

    /// what the peer told
    fn from_code(code: u32) -> Self {
        match code {
            code::REFUSED => Self::Refused,
            code::BUSY => Self::Busy,
            code::EXPIRED => Self::Expired,
            code::PROTOCOL => Self::Protocol,
            code::FAILED => Self::PeerFailed,
            _ => Self::CancelledByPeer,
        }
    }
}

impl From<ReadError> for End {
    fn from(e: ReadError) -> Self {
        match e {
            ReadError::Reset(code) => Self::from_code(code),
            ReadError::Malformed => Self::Protocol,
            ReadError::ConnectionLost(e) => e.into(),
        }
    }
}

impl From<quinn::ConnectionError> for End {
    fn from(e: quinn::ConnectionError) -> Self {
        Self::ConnectionLost(e.to_string())
    }
}

impl From<quinn::WriteError> for End {
    fn from(e: quinn::WriteError) -> Self {
        match e {
            quinn::WriteError::Stopped(code) => {
                Self::from_code(u32::try_from(code.into_inner()).unwrap_or(code::CANCELLED))
            }
            quinn::WriteError::ConnectionLost(e) => e.into(),
            _ => Self::Protocol,
        }
    }
}

#[derive(Debug, Error)]
pub enum Error {
    #[error("the offer is over: {0}")]
    Ended(End),
    #[error("there is nothing that could be sent")]
    Nothing,
    #[error("another offer has the same id")]
    SameId,
    #[error("the offer has no such file")]
    NoSuchFile,
    #[error("the files were not dropped yet")]
    NotDropped,
    #[error("the file was already sent")]
    AlreadySent,
    #[error("the file changed while it was sent")]
    Changed,
    #[error("the file cannot be read on the other computer")]
    Unreadable,
    #[error("not enough space: {needed} bytes are needed, {free} are free")]
    NoSpace { needed: u64, free: u64 },
    /// on this computer
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl Error {
    /// only this file is concerned, so the others can go on
    pub(crate) fn is_about_source(&self) -> bool {
        matches!(
            self,
            Self::Changed | Self::Unreadable | Self::AlreadySent | Self::NoSuchFile
        )
    }
}

impl From<End> for Error {
    fn from(end: End) -> Self {
        Self::Ended(end)
    }
}

/// whether an offer is still open
pub(crate) struct State {
    end: Mutex<Option<End>>,
    token: CancellationToken,
}

impl State {
    /// ends with `parent` at the latest
    pub(crate) fn new(parent: &CancellationToken) -> Self {
        Self {
            end: Mutex::new(None),
            token: parent.child_token(),
        }
    }

    /// Only the first reason counts. Returns the one that does.
    pub(crate) fn end(&self, end: impl Into<End>) -> End {
        let mut first = lock(&self.end);
        if first.is_none() && !self.token.is_cancelled() {
            *first = Some(end.into());
            self.token.cancel();
        }
        first.clone().unwrap_or(End::Cancelled)
    }

    /// The reason, once it is over. There is none if the session was dropped.
    pub(crate) fn reason(&self) -> End {
        lock(&self.end).clone().unwrap_or(End::Cancelled)
    }

    pub(crate) fn token(&self) -> &CancellationToken {
        &self.token
    }

    pub(crate) async fn ended(&self) -> End {
        self.token.cancelled().await;
        self.reason()
    }

    /// `future`, unless the offer ends before
    pub(crate) async fn run<T>(&self, future: impl Future<Output = T>) -> Result<T, Error> {
        tokio::select! {
            // what is already there is still taken
            biased;
            result = future => Ok(result),
            end = self.ended() => Err(end.into()),
        }
    }
}

//! The connection to the service, on the same threads as the app's and the window's.

use std::io;

use lan_mouse_ipc::{FrontendEvent, FrontendRequest};

use crate::ipc;

pub enum Event {
    /// `session` counts up from 1
    Connected {
        session: u64,
        requests: Requests,
    },
    Said {
        session: u64,
        event: Box<FrontendEvent>,
    },
    Lost {
        session: u64,
    },
}

/// Never waits. Returns whether the service takes requests.
pub type Requests = Box<dyn Fn(FrontendRequest) -> bool + Send>;

/// Connect, and connect again whenever the connection is lost. `report` is called from other
/// threads, and returns `false` once nobody listens any more.
pub fn connect(
    report: impl Fn(Event) -> bool + Clone + Send + 'static,
) -> io::Result<ipc::Reconnect> {
    ipc::spawn(move |message| {
        let event = match message {
            ipc::Message::Connected {
                session,
                mut writer,
            } => {
                let failed = report.clone();
                let writer = ipc::Writer::spawn(
                    move |request| writer.request(request),
                    move |e| {
                        log::warn!("cannot reach the service: {e}");
                        failed(Event::Lost { session });
                    },
                );
                match writer {
                    Ok(writer) => Event::Connected {
                        session,
                        requests: Box::new(move |request| writer.try_send(request).is_ok()),
                    },
                    Err(e) => {
                        log::error!("cannot start the IPC writer: {e}");
                        Event::Lost { session }
                    }
                }
            }
            ipc::Message::Event { session, event } => Event::Said { session, event },
            ipc::Message::Disconnected { session } | ipc::Message::WriteFailed { session, .. } => {
                Event::Lost { session }
            }
            ipc::Message::Unreachable => return true,
        };
        report(event)
    })
}

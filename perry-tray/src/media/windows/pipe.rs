//! Gives pictures to the virtual camera, which is loaded by services of Windows. What is said is
//! described in `camera_stream::local`.

use std::{
    collections::HashMap,
    ffi::c_void,
    io,
    sync::Arc,
    time::{Duration, Instant},
};

use camera_stream::{
    Size,
    local::{REQUEST_BYTES, header, parse_request},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::windows::named_pipe::{NamedPipeServer, ServerOptions},
    runtime::Handle,
    sync::{
        mpsc::{UnboundedSender, unbounded_channel},
        watch,
    },
    task::{JoinHandle, JoinSet},
    time::{sleep, sleep_until, timeout},
};
use windows::Win32::{
    Foundation::{HLOCAL, LocalFree},
    Security::{
        Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1},
        PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
    },
};
use windows_core::w;

/// connections at the same time; Windows has one or two for a camera
const MOST: usize = 4;
/// how long the virtual camera may take to say what it wants
const BEGIN: Duration = Duration::from_secs(2);
/// After a program has stopped, it is only told after this time: when a program chooses another
/// size, it stops and starts again.
const STAY: Duration = Duration::from_millis(700);

pub type Viewed = Arc<dyn Fn(Option<Size>) + Send + Sync>;

struct Frame {
    size: Size,
    /// with what comes before the picture
    bytes: Vec<u8>,
}

/// The pipe is there as long as this is.
pub struct Server {
    frames: watch::Sender<Option<Arc<Frame>>>,
    task: JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Server {
    /// `viewed` is told, after each change, which size is wanted, which is the largest.
    pub fn start(name: &'static str, runtime: &Handle, viewed: Viewed) -> io::Result<Self> {
        let _runtime = runtime.enter();
        let first = create(name, true)?;
        let frames = watch::Sender::new(None);
        let task = runtime.spawn(serve(name, first, frames.clone(), viewed));
        Ok(Self { frames, task })
    }

    /// what a picture has to begin with
    pub fn header(size: Size) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(header(size).len() + size.nv12_bytes());
        bytes.extend(header(size));
        bytes
    }

    /// The header and the picture. Those who are still busy with the last one do not get it.
    pub fn show(&self, size: Size, bytes: Vec<u8>) {
        self.frames
            .send_replace(Some(Arc::new(Frame { size, bytes })));
    }
}

/// Only for the services of Windows that run cameras, and for the user, who owns it. The former
/// may read, and say what they want.
fn create(name: &str, first: bool) -> io::Result<NamedPipeServer> {
    let allowed = w!("D:P(A;;GA;;;OW)(A;;0x12008b;;;SY)(A;;0x12008b;;;LS)");
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: the texts and the descriptor outlive the calls, and it is freed once
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            allowed,
            SDDL_REVISION_1,
            &mut descriptor,
            None,
        )?;
        let mut attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: false.into(),
        };
        let pipe = ServerOptions::new()
            // nobody else may have it already
            .first_pipe_instance(first)
            .reject_remote_clients(true)
            .max_instances(MOST + 1)
            .in_buffer_size(256)
            .out_buffer_size(256 * 1024)
            .create_with_security_attributes_raw(name, (&raw mut attributes).cast::<c_void>());
        LocalFree(Some(HLOCAL(descriptor.0)));
        pipe
    }
}

/// What was told last. When the pipe ends, nobody uses it any more.
struct Last {
    size: Option<Size>,
    viewed: Viewed,
}

impl Last {
    fn set(&mut self, size: Option<Size>) {
        if std::mem::replace(&mut self.size, size) != size {
            (self.viewed)(size);
        }
    }
}

impl Drop for Last {
    fn drop(&mut self) {
        self.set(None);
    }
}

async fn serve(
    name: &'static str,
    mut pipe: NamedPipeServer,
    frames: watch::Sender<Option<Arc<Frame>>>,
    viewed: Viewed,
) {
    let mut viewers = JoinSet::new();
    let (say, mut said) = unbounded_channel();
    let mut wanted = HashMap::new();
    let mut last = Last { size: None, viewed };
    let mut stop: Option<Instant> = None;
    for id in 0_u64.. {
        // until the next one connects
        loop {
            tokio::select! {
                connected = pipe.connect(), if viewers.len() < MOST => {
                    if let Err(e) = connected {
                        // it was gone at once
                        log::debug!("the virtual camera did not connect: {e}");
                    }
                    break;
                }
                Some(_) = viewers.join_next() => {}
                Some((id, size)) = said.recv() => {
                    match size {
                        Some(size) => wanted.insert(id, size),
                        None => wanted.remove(&id),
                    };
                    let most = wanted.values().copied().max_by_key(|size: &Size| size.height);
                    stop = most.is_none().then(|| Instant::now() + STAY);
                    if most.is_some() {
                        last.set(most);
                    }
                }
                () = sleep_until(stop.unwrap_or_else(Instant::now).into()), if stop.is_some() => {
                    stop = None;
                    last.set(None);
                }
            }
        }
        let next = loop {
            match create(name, false) {
                Ok(next) => break next,
                Err(e) => {
                    log::error!("the virtual camera cannot be served: {e}");
                    sleep(Duration::from_secs(1)).await;
                }
            }
        };
        let connected = std::mem::replace(&mut pipe, next);
        viewers.spawn(serve_one(connected, id, frames.subscribe(), say.clone()));
    }
}

/// says that it wants none any more
struct Wants(u64, UnboundedSender<(u64, Option<Size>)>);

impl Drop for Wants {
    fn drop(&mut self) {
        let _ = self.1.send((self.0, None));
    }
}

async fn serve_one(
    mut pipe: NamedPipeServer,
    id: u64,
    mut frames: watch::Receiver<Option<Arc<Frame>>>,
    say: UnboundedSender<(u64, Option<Size>)>,
) -> Option<()> {
    let mut request = [0; REQUEST_BYTES];
    timeout(BEGIN, pipe.read_exact(&mut request))
        .await
        .ok()?
        .ok()?;
    let Some(size) = parse_request(&request) else {
        log::warn!("the virtual camera is of another version");
        return None;
    };
    say.send((id, Some(size))).ok()?;
    let _wants = Wants(id, say);
    let mut more = [0];
    loop {
        tokio::select! {
            changed = frames.changed() => changed.ok()?,
            // it says nothing more, so it is gone
            _ = pipe.read(&mut more) => return None,
        }
        let frame = frames.borrow_and_update().clone();
        if let Some(frame) = frame.filter(|frame| frame.size == size) {
            pipe.write_all(&frame.bytes).await.ok()?;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{Receiver, channel};

    use camera_stream::local::{HEADER_BYTES, request};
    use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient};

    use super::*;

    const LONG: Duration = Duration::from_secs(5);

    fn server(name: &'static str) -> (Server, Receiver<Option<Size>>) {
        let (say, viewed) = channel();
        let viewed_by = Arc::new(move |size| {
            let _ = say.send(size);
        });
        (
            Server::start(name, &Handle::current(), viewed_by).unwrap(),
            viewed,
        )
    }

    async fn view(name: &str, size: Size) -> NamedPipeClient {
        let mut client = ClientOptions::new().open(name).unwrap();
        client.write_all(&request(size)).await.unwrap();
        client
    }

    fn picture(size: Size, value: u8) -> Vec<u8> {
        let mut bytes = Server::header(size);
        bytes.resize(HEADER_BYTES + size.nv12_bytes(), value);
        bytes
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn those_who_ask_get_pictures_of_their_size() {
        const NAME: &str = r"\\.\pipe\perry-test-pictures";
        let (server, viewed) = server(NAME);
        assert!(create(NAME, true).is_err(), "nobody else can have it");
        let [small, large] = Size::ALL;
        let mut client = view(NAME, small).await;
        assert_eq!(viewed.recv_timeout(LONG), Ok(Some(small)));
        let mut other = view(NAME, large).await;
        assert_eq!(viewed.recv_timeout(LONG), Ok(Some(large)));
        for (client, size, value) in [(&mut client, small, 5), (&mut other, large, 6)] {
            let sent = picture(size, value);
            server.show(size, sent.clone());
            let mut got = vec![0; sent.len()];
            timeout(LONG, client.read_exact(&mut got))
                .await
                .unwrap()
                .unwrap();
            assert!(got == sent);
        }
        drop(other);
        assert_eq!(viewed.recv_timeout(LONG), Ok(Some(small)));
        // one that begins anew at once is not noticed
        drop(client);
        let client = view(NAME, small).await;
        assert!(viewed.recv_timeout(STAY * 2).is_err());
        drop(client);
        assert_eq!(viewed.recv_timeout(LONG), Ok(None));
        drop(server);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn others_get_nothing() {
        const NAME: &str = r"\\.\pipe\perry-test-others";
        let (server, viewed) = server(NAME);
        let mut client = ClientOptions::new().open(NAME).unwrap();
        client.write_all(&[7; REQUEST_BYTES]).await.unwrap();
        let ended = timeout(LONG, client.read(&mut [0])).await.unwrap();
        assert!(matches!(ended, Ok(0) | Err(_)));
        // too many, of which the later ones wait
        let mut clients = Vec::new();
        for _ in 0..MOST {
            clients.push(view(NAME, Size::ALL[0]).await);
            sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(viewed.recv_timeout(LONG), Ok(Some(Size::ALL[0])));
        clients.clear();
        assert_eq!(viewed.recv_timeout(LONG), Ok(None));
        let _client = view(NAME, Size::ALL[0]).await;
        assert_eq!(viewed.recv_timeout(LONG), Ok(Some(Size::ALL[0])));
        drop(server);
        assert_eq!(viewed.recv_timeout(LONG), Ok(None));
    }
}

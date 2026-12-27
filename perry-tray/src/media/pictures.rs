//! Receives the pictures of the camera of another device, and passes them on in order.

use std::{
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc::SyncSender,
    },
    time::{Duration, Instant},
};

use camera_stream::{HEADER, MOST_BYTES, Order, Picture};
use peer_link::Connection;
use tokio::{task::JoinSet, time::interval};

/// more than the other side has under way
const AT_ONCE: usize = 8;
/// how often to look whether one is missing
const LOOK: Duration = Duration::from_millis(100);

/// the virtual camera
#[derive(Clone)]
pub struct Target {
    pub pictures: SyncSender<Picture>,
    /// It cannot show what it got, and needs a whole picture.
    pub broken: Arc<AtomicBool>,
}

/// where the pictures of a device go
#[derive(Default)]
pub struct Route(Mutex<Option<Target>>);

impl Route {
    fn target(&self) -> MutexGuard<'_, Option<Target>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `None`: they are not needed
    pub fn set(&self, target: Option<Target>) {
        let mut now = self.target();
        if let (None, Some(target)) = (&*now, &target) {
            target.broken.store(true, Relaxed);
        }
        *now = target;
    }

    fn is_open(&self) -> bool {
        self.target().is_some()
    }

    /// once each time
    fn is_broken(&self) -> bool {
        let target = self.target();
        (target.as_ref()).is_some_and(|target| target.broken.swap(false, Relaxed))
    }

    fn pass_on(&self, picture: Picture) {
        if let Some(target) = &*self.target() {
            if target.pictures.try_send(picture).is_err() {
                // it does not keep up, or is gone
                target.broken.store(true, Relaxed);
            }
        }
    }
}

/// Until the connection ends. `ask` asks the other device for a whole picture.
pub async fn receive(connection: Connection, route: Arc<Route>, ask: impl Fn()) {
    let mut order = Order::default();
    let mut arriving = JoinSet::new();
    let mut look = interval(LOOK);
    loop {
        tokio::select! {
            stream = connection.quic().accept_uni(), if arriving.len() < AT_ONCE => {
                let Ok(mut stream) = stream else {
                    return;
                };
                arriving.spawn(async move {
                    let bytes = stream.read_to_end(HEADER + MOST_BYTES).await.ok()?;
                    Picture::decode(bytes)
                });
            }
            Some(arrived) = arriving.join_next() => {
                // `None`: of a newer version, perhaps
                if let Ok(Some(picture)) = arrived {
                    if route.is_broken() {
                        order.broken();
                    }
                    for picture in order.push(picture, Instant::now()) {
                        route.pass_on(picture);
                    }
                }
            }
            _ = look.tick() => {
                if route.is_broken() {
                    order.broken();
                }
                if route.is_open() && order.asks(Instant::now()) {
                    ask();
                }
            }
        }
    }
}

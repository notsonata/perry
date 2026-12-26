//! The connections to the helpers of the other devices: made as soon as both are ready, and kept.

use std::{
    collections::{HashMap, HashSet},
    net::SocketAddr,
    sync::Arc,
};

use lan_mouse_ipc::HelperPeer;
use peer_link::{Config, Connection, Endpoint, Error, Fingerprint};
use tokio::task::JoinHandle;

type Connected = Arc<dyn Fn(Connection) + Send + Sync>;

pub struct Connector {
    endpoint: Arc<Endpoint>,
    /// what is exchanged, for the log
    what: &'static str,
    connected: Connected,
    dialling: HashMap<Fingerprint, Dialling>,
    accepting: JoinHandle<()>,
}

struct Dialling {
    to: SocketAddr,
    task: JoinHandle<()>,
}

impl Connector {
    /// `connected` is called for every connection, whichever side opened it, and may be called
    /// twice for one. Has to be called within a Tokio runtime.
    pub fn start(
        config: Config,
        what: &'static str,
        connected: impl Fn(Connection) + Send + Sync + 'static,
    ) -> Result<Self, Error> {
        let endpoint = Arc::new(Endpoint::new(config)?);
        let connected: Connected = Arc::new(connected);
        let accepting = tokio::spawn({
            let (endpoint, connected) = (endpoint.clone(), connected.clone());
            async move {
                while let Some(connection) = endpoint.accept().await {
                    connected(connection);
                }
            }
        });
        Ok(Self {
            endpoint,
            what,
            connected,
            dialling: HashMap::new(),
            accepting,
        })
    }

    pub fn endpoint(&self) -> Arc<Endpoint> {
        self.endpoint.clone()
    }

    pub fn fingerprint(&self) -> Fingerprint {
        self.endpoint.fingerprint()
    }

    /// where it listens
    pub fn port(&self) -> u16 {
        self.endpoint.local_addr().map_or(0, |addr| addr.port())
    }

    /// Connections to others end at once.
    pub fn set_allowed(&self, allowed: HashSet<Fingerprint>) {
        self.endpoint.set_allowed(allowed);
    }

    /// Connect to these devices and stay connected. Connections to others remain while they
    /// last. Returns the devices with another helper than before: the one they were connected
    /// to is gone.
    pub fn set_peers(&mut self, peers: &[HelperPeer]) -> Vec<Fingerprint> {
        let mut wanted: HashMap<_, _> = peers
            .iter()
            // the others connect by themselves
            .filter(|peer| peer.port != 0)
            .filter_map(|peer| {
                let device: Fingerprint = peer.fingerprint.parse().ok()?;
                Some((device, SocketAddr::new(peer.addr.to_canonical(), peer.port)))
            })
            .collect();
        wanted.remove(&self.endpoint.fingerprint());
        let mut replaced = Vec::new();
        self.dialling.retain(|device, dialling| {
            let to = wanted.get(device);
            if to == Some(&dialling.to) {
                return true;
            }
            dialling.task.abort();
            if to.is_some_and(|to| to.port() != dialling.to.port()) {
                replaced.push(*device);
            }
            false
        });
        for (device, to) in wanted {
            self.dialling.entry(device).or_insert_with(|| {
                let (endpoint, connected) = (self.endpoint.clone(), self.connected.clone());
                let what = self.what;
                let task = tokio::spawn(async move {
                    super::stay_connected(endpoint, device, to, what, &*connected).await;
                });
                Dialling { to, task }
            });
        }
        replaced
    }
}

impl Drop for Connector {
    fn drop(&mut self) {
        self.accepting.abort();
        self.dialling.values().for_each(|d| d.task.abort());
    }
}

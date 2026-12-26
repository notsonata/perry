//! What the helpers of the app have in common, `perry --files` and `perry --media` (ADR 0007):
//! the connections to the service, to the app and to the helpers of other devices.

mod connector;
pub mod service;

pub use connector::Connector;

use std::{
    fs,
    io::{self, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket},
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant},
};

use peer_link::{Connection, Endpoint, Fingerprint, Identity};
use perry_tray::{backoff::Backoff, paths};
use serde::Serialize;
use tokio::time::sleep;

/// the pauses before a device is dialled again
const PAUSE: (Duration, Duration) = (Duration::from_secs(1), Duration::from_secs(30));
/// a connection that lasted this long was no failed attempt
const STABLE: Duration = Duration::from_secs(30);

/// Never waits.
pub type Tell<M> = Box<dyn Fn(M) + Send>;

/// what the app is told, on a thread of its own, so that nothing waits for the app
pub fn tell_app<M: Serialize + Send + 'static>() -> io::Result<Tell<M>> {
    let (messages, queue) = mpsc::channel::<M>();
    thread::Builder::new()
        .name("stdout".into())
        .spawn(move || {
            for message in queue {
                let written = serde_json::to_string(&message).map_err(io::Error::from);
                let mut stdout = io::stdout();
                let written = written
                    .and_then(|line| writeln!(stdout, "{line}"))
                    .and_then(|()| stdout.flush());
                // if the app is gone, stdin ends as well
                if let Err(e) = written {
                    log::warn!("cannot reach the app: {e}");
                }
            }
        })?;
    Ok(Box::new(move |message| {
        let _ = messages.send(message);
    }))
}

/// Any port, over IPv6 and IPv4, or only the latter if there is no IPv6 here.
pub fn any_address() -> SocketAddr {
    let any = |ip: IpAddr| SocketAddr::new(ip, 0);
    let both = any(Ipv6Addr::UNSPECIFIED.into());
    match UdpSocket::bind(both) {
        Ok(_) => both,
        Err(_) => any(Ipv4Addr::UNSPECIFIED.into()),
    }
}

/// Connect to the device, and again whenever that ends, until this is dropped. `what` is
/// exchanged with it, for the log.
async fn stay_connected(
    endpoint: Arc<Endpoint>,
    device: Fingerprint,
    to: SocketAddr,
    what: &str,
    connected: &(dyn Fn(Connection) + Send + Sync),
) {
    let mut backoff = Backoff::new(PAUSE.0, PAUSE.1);
    // not again and again for a device that is asleep
    let mut complained = false;
    loop {
        let started = Instant::now();
        match endpoint.dial(to, device).await {
            Ok(connection) => {
                complained = false;
                connected(connection.clone());
                connection.closed().await;
            }
            Err(e) if !std::mem::replace(&mut complained, true) => {
                log::warn!("cannot exchange {what} with {}: {e}", device.short());
            }
            Err(e) => log::debug!("cannot exchange {what} with {}: {e}", device.short()),
        }
        sleep(backoff.delay_after_run(started.elapsed(), STABLE)).await;
    }
}

/// The one the service uses, which creates it when it is started for the first time.
pub fn certificate() -> io::Result<Identity> {
    let config = paths::config_file(cfg!(windows), |key| std::env::var(key).ok())
        .ok_or_else(|| io::Error::other("it cannot be located"))?;
    let text = fs::read_to_string(&config).unwrap_or_default();
    Identity::load(&certificate_path(&config, &text)).map_err(io::Error::other)
}

/// `cert_path` in the config file, or `lan-mouse.pem` next to it
fn certificate_path(config: &Path, text: &str) -> PathBuf {
    #[derive(serde::Deserialize)]
    struct Config {
        cert_path: Option<PathBuf>,
    }
    let configured = toml::from_str::<Config>(text).ok();
    configured
        .and_then(|config| config.cert_path)
        .unwrap_or_else(|| config.with_file_name(CERTIFICATE))
}

/// `CERT_FILE_NAME` in the service's `src/config.rs`
const CERTIFICATE: &str = "lan-mouse.pem";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_certificate_is_where_the_service_has_it() {
        let config = Path::new("/home/me/.config/lan-mouse/config.toml");
        let default = Path::new("/home/me/.config/lan-mouse/lan-mouse.pem");
        for text in ["", "port = 4242\n[incoming.default]\n", "not toml"] {
            assert_eq!(certificate_path(config, text), default);
        }
        let text = "cert_path = \"/elsewhere/own.pem\"\nport = 1\n[[clients]]\n";
        assert_eq!(
            certificate_path(config, text),
            Path::new("/elsewhere/own.pem")
        );
    }
}

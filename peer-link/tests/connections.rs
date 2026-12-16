use peer_link::{Config, Connection, Endpoint, Error, Fingerprint, Identity, Traffic, code, quinn};
use std::{collections::HashSet, net::SocketAddr, time::Duration};
use tokio::time::timeout;
use webrtc_dtls::crypto::Certificate;

/// like the file the service writes
fn identity() -> Identity {
    let certificate = Certificate::generate_self_signed(["ignored".to_owned()]).unwrap();
    Identity::from_pem(&certificate.serialize_pem()).unwrap()
}

fn endpoint(identity: Identity, allowed: &[Fingerprint]) -> Endpoint {
    Endpoint::new(Config {
        listen: "127.0.0.1:0".parse().unwrap(),
        identity,
        allowed: allowed.iter().copied().collect(),
        traffic: Traffic::Background,
    })
    .unwrap()
}

fn address(endpoint: &Endpoint) -> SocketAddr {
    endpoint.local_addr().unwrap()
}

/// two that allow each other; the first one decides
fn pair() -> (Endpoint, Endpoint) {
    let (a, b) = (identity(), identity());
    let (a, b) = if a.fingerprint() < b.fingerprint() {
        (a, b)
    } else {
        (b, a)
    };
    let (fa, fb) = (a.fingerprint(), b.fingerprint());
    (endpoint(a, &[fb]), endpoint(b, &[fa]))
}

async fn soon<T>(future: impl std::future::Future<Output = T>) -> T {
    timeout(Duration::from_secs(8), future)
        .await
        .expect("in time")
}

fn closed_with(reason: quinn::ConnectionError, code: u32) -> bool {
    matches!(reason, quinn::ConnectionError::ApplicationClosed(c) if c.error_code == code.into())
}

async fn assert_connected(a: &Connection, b: &Connection) {
    let (mut send, _recv) = a.quic().open_bi().await.unwrap();
    send.write_all(b"hello").await.unwrap();
    send.finish().unwrap();
    let (_send, mut recv) = soon(b.quic().accept_bi()).await.unwrap();
    assert_eq!(soon(recv.read_to_end(10)).await.unwrap(), b"hello");
}

#[tokio::test]
async fn either_side_can_dial() {
    for swapped in [false, true] {
        let (a, b) = pair();
        let (a, b) = if swapped { (b, a) } else { (a, b) };
        let dialled = soon(a.dial(address(&b), b.fingerprint())).await.unwrap();
        let accepted = soon(b.accept()).await.unwrap();
        assert_eq!(dialled.fingerprint(), b.fingerprint());
        assert_eq!(accepted.fingerprint(), a.fingerprint());
        assert_eq!(accepted.remote_address(), address(&a));
        assert_connected(&dialled, &accepted).await;
        assert_connected(&accepted, &dialled).await;

        // further dials, from either side, find the same connection
        let again = soon(a.dial(address(&b), b.fingerprint())).await.unwrap();
        assert_eq!(again.id(), dialled.id());
        let back = soon(b.dial(address(&a), a.fingerprint())).await.unwrap();
        assert_eq!(back.id(), accepted.id());
    }
}

#[tokio::test]
async fn unknown_devices_are_refused_by_either_side() {
    let (known, unknown) = (identity(), identity());
    let known_fingerprint = known.fingerprint();
    let unknown_fingerprint = unknown.fingerprint();
    let server = endpoint(known, &[]);
    let client = endpoint(unknown, &[known_fingerprint]);
    let result = soon(client.dial(address(&server), known_fingerprint)).await;
    assert!(matches!(result, Err(Error::Refused)), "{result:?}");
    // the one that does not allow the other cannot dial it either
    let result = soon(server.dial(address(&client), unknown_fingerprint)).await;
    assert!(matches!(result, Err(Error::NotAllowed)), "{result:?}");
    assert!(
        timeout(Duration::from_millis(200), server.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn only_the_expected_device_is_accepted() {
    let (a, b, c) = (identity(), identity(), identity());
    let (fa, fb, fc) = (a.fingerprint(), b.fingerprint(), c.fingerprint());
    let a = endpoint(a, &[fb, fc]);
    let b = endpoint(b, &[fa]);
    // b is allowed, but c was asked for
    let result = soon(a.dial(address(&b), fc)).await;
    assert!(matches!(result, Err(Error::Refused)), "{result:?}");
    assert!(matches!(a.dial(address(&b), fa).await, Err(Error::Self_)));
}

/// A certificate is public, and no use without its key.
#[tokio::test]
async fn a_copied_certificate_is_refused() {
    let server = identity();
    let server_fingerprint = server.fingerprint();
    let server = endpoint(server, &[]);

    let real = Certificate::generate_self_signed(["ignored".to_owned()]).unwrap();
    let other = Certificate::generate_self_signed(["ignored".to_owned()]).unwrap();
    let key = other.serialize_pem();
    let key = key.split("-----BEGIN CERTIFICATE").next().unwrap();
    let certificate = real.serialize_pem();
    let start = certificate.find("-----BEGIN CERTIFICATE").unwrap();
    let forged = format!("{key}{}", &certificate[start..]);
    let forged = Identity::from_pem(&forged).unwrap();
    server.set_allowed(HashSet::from([forged.fingerprint()]));

    // rustls itself refuses the pair, so the client is built by hand
    let result = Endpoint::new(Config {
        listen: "127.0.0.1:0".parse().unwrap(),
        identity: forged,
        allowed: HashSet::from([server_fingerprint]),
        traffic: Traffic::Normal,
    });
    assert!(matches!(result, Err(Error::Certificate(_))));
    let result = forged_client::dial(address(&server), &real, &other).await;
    assert!(result, "the server accepted a certificate without its key");
    assert!(
        timeout(Duration::from_millis(200), server.accept())
            .await
            .is_err()
    );
}

mod forged_client {
    use super::*;
    use rustls::{
        DigitallySignedStruct, SignatureScheme,
        client::ResolvesClientCert,
        client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
        crypto::ring,
        pki_types::{CertificateDer, PrivatePkcs8KeyDer, ServerName, UnixTime},
        sign::CertifiedKey,
    };
    use std::sync::Arc;

    #[derive(Debug)]
    struct Forged(Arc<CertifiedKey>);

    impl ResolvesClientCert for Forged {
        fn resolve(&self, _: &[&[u8]], _: &[SignatureScheme]) -> Option<Arc<CertifiedKey>> {
            Some(self.0.clone())
        }
        fn has_certs(&self) -> bool {
            true
        }
    }

    #[derive(Debug)]
    struct Anyone;

    impl ServerCertVerifier for Anyone {
        fn verify_server_cert(
            &self,
            _: &CertificateDer<'_>,
            _: &[CertificateDer<'_>],
            _: &ServerName<'_>,
            _: &[u8],
            _: UnixTime,
        ) -> Result<ServerCertVerified, rustls::Error> {
            Ok(ServerCertVerified::assertion())
        }
        fn verify_tls12_signature(
            &self,
            _: &[u8],
            _: &CertificateDer<'_>,
            _: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            Ok(HandshakeSignatureValid::assertion())
        }
        fn verify_tls13_signature(
            &self,
            _: &[u8],
            _: &CertificateDer<'_>,
            _: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            Ok(HandshakeSignatureValid::assertion())
        }
        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            ring::default_provider()
                .signature_verification_algorithms
                .supported_schemes()
        }
    }

    /// whether the server ended the connection because of the signature
    pub async fn dial(server: SocketAddr, certificate: &Certificate, key: &Certificate) -> bool {
        let provider = ring::default_provider();
        let key = PrivatePkcs8KeyDer::from(key.private_key.serialized_der.clone());
        let key = provider.key_provider.load_private_key(key.into()).unwrap();
        let forged = CertifiedKey::new(vec![certificate.certificate[0].clone()], key);
        let mut tls = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(Anyone))
            .with_client_cert_resolver(Arc::new(Forged(Arc::new(forged))));
        tls.alpn_protocols = vec![b"perry-link/1".to_vec()];
        let tls = quinn::crypto::rustls::QuicClientConfig::try_from(tls).unwrap();
        let config = quinn::ClientConfig::new(Arc::new(tls));
        let endpoint = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
        let connection = endpoint.connect_with(config, server, "x").unwrap();
        // the client is done before the server has checked it
        let reason = match soon(connection).await {
            Ok(connection) => soon(connection.closed()).await,
            Err(e) => e,
        };
        match reason {
            quinn::ConnectionError::ConnectionClosed(close) => {
                (0x100..0x200).contains(&u64::from(close.error_code))
            }
            _ => false,
        }
    }
}

#[tokio::test]
async fn a_device_taken_off_the_list_is_disconnected() {
    for swapped in [false, true] {
        let (a, b) = pair();
        let (a, b) = if swapped { (b, a) } else { (a, b) };
        let dialled = soon(a.dial(address(&b), b.fingerprint())).await.unwrap();
        let accepted = soon(b.accept()).await.unwrap();
        b.set_allowed(HashSet::new());
        assert!(accepted.is_closed());
        assert!(closed_with(soon(dialled.closed()).await, code::NOT_ALLOWED));
        let result = soon(a.dial(address(&b), b.fingerprint())).await;
        assert!(matches!(result, Err(Error::Refused)), "{result:?}");
        // and back on it
        b.set_allowed(HashSet::from([a.fingerprint()]));
        soon(a.dial(address(&b), b.fingerprint())).await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn dialling_at_the_same_time_gives_one_connection() {
    for _ in 0..40 {
        let (a, b) = pair();
        let (at_a, at_b) = soon(async {
            tokio::join!(
                a.dial(address(&b), b.fingerprint()),
                b.dial(address(&a), a.fingerprint())
            )
        })
        .await;
        let (at_a, at_b) = (at_a.unwrap(), at_b.unwrap());
        assert_connected(&at_a, &at_b).await;
        assert_connected(&at_b, &at_a).await;
        // and it stays
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!at_a.is_closed() && !at_b.is_closed());
    }
}

#[tokio::test]
async fn a_restarted_device_replaces_its_old_connection() {
    for decides in [false, true] {
        let (first, second) = (
            Certificate::generate_self_signed(["ignored".to_owned()]).unwrap(),
            Certificate::generate_self_signed(["ignored".to_owned()]).unwrap(),
        );
        let load = |c: &Certificate| Identity::from_pem(&c.serialize_pem()).unwrap();
        let first_decides = load(&first).fingerprint() < load(&second).fingerprint();
        let (restarts, stays) = if first_decides == decides {
            (first, second)
        } else {
            (second, first)
        };
        let allowed = [load(&stays).fingerprint()];
        let stays = endpoint(load(&stays), &[load(&restarts).fingerprint()]);

        let before = endpoint(load(&restarts), &allowed);
        let lost = soon(before.dial(address(&stays), allowed[0]))
            .await
            .unwrap();
        let old = soon(stays.accept()).await.unwrap();

        // the old one is still open when the new one comes, as after a crash
        let after = endpoint(load(&restarts), &allowed);
        let new = soon(after.dial(address(&stays), allowed[0])).await.unwrap();
        let accepted = soon(stays.accept()).await.unwrap();
        assert!(old.is_closed());
        assert!(closed_with(soon(lost.closed()).await, code::REPLACED));
        assert_connected(&new, &accepted).await;
    }
}

#[tokio::test]
async fn after_closing_a_new_connection_can_be_opened() {
    let (a, b) = pair();
    let first = soon(a.dial(address(&b), b.fingerprint())).await.unwrap();
    let accepted = soon(b.accept()).await.unwrap();
    first.close();
    assert!(closed_with(soon(accepted.closed()).await, code::CLOSED));
    let second = soon(b.dial(address(&a), a.fingerprint())).await.unwrap();
    assert_ne!(second.id(), accepted.id());
    let accepted = soon(a.accept()).await.unwrap();
    assert_connected(&second, &accepted).await;

    soon(a.close()).await;
    assert!(closed_with(soon(second.closed()).await, code::CLOSED));
    assert!(soon(a.accept()).await.is_none());
}

#[tokio::test]
async fn a_device_that_is_not_there_is_a_clear_error() {
    let (a, b) = pair();
    let (gone, fingerprint) = (address(&b), b.fingerprint());
    soon(b.close()).await;
    drop(b);
    let result = timeout(Duration::from_secs(12), a.dial(gone, fingerprint)).await;
    assert!(matches!(result, Ok(Err(Error::TimedOut))), "{result:?}");
}

/// anything else on the port
#[tokio::test]
async fn garbage_is_ignored() {
    let (a, b) = pair();
    let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    for i in 0..200_usize {
        let junk: Vec<u8> = (0..i * 7).map(|j| (i * 31 + j * 17) as u8).collect();
        let _ = socket.send_to(&junk, address(&b));
    }
    soon(a.dial(address(&b), b.fingerprint())).await.unwrap();
}

use std::collections::HashMap;
use std::fs;
use std::io::{self, BufWriter, Read, Write};
use std::path::Path;
use std::sync::{Arc, RwLock};
use std::{fs::File, io::BufReader};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use rustls::pki_types::CertificateDer;
use sha2::{Digest, Sha256};
use thiserror::Error;
use webrtc_dtls::crypto::Certificate;

#[derive(Debug, Error)]
pub enum Error {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Dtls(#[from] webrtc_dtls::Error),
}

pub fn generate_fingerprint(cert: &[u8]) -> String {
    let mut hash = Sha256::new();
    hash.update(cert);
    let bytes = hash
        .finalize()
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect::<Vec<_>>();
    bytes.join(":").to_lowercase()
}

pub fn certificate_fingerprint(cert: &Certificate) -> String {
    let certificate = cert.certificate.first().expect("certificate missing");
    generate_fingerprint(certificate)
}

/// Certificate fingerprints of the peers we trust, mapped to a description.
/// Incoming and outgoing connections share one instance, so a change applies to both.
pub(crate) type AuthorizedKeys = Arc<RwLock<HashMap<String, String>>>;

pub(crate) type VerifyPeerCertificateFn = Arc<
    dyn (Fn(&[Vec<u8>], &[CertificateDer<'static>]) -> Result<(), webrtc_dtls::Error>)
        + Send
        + Sync,
>;

/// A poisoned lock counts as "not authorized".
pub(crate) fn is_authorized(authorized_keys: &AuthorizedKeys, fingerprint: &str) -> bool {
    authorized_keys
        .read()
        .is_ok_and(|keys| keys.contains_key(fingerprint))
}

/// DTLS handshake callback that only accepts peers with an authorized certificate.
/// `on_rejected` receives the fingerprint of a certificate that is not authorized.
///
/// Certificates are self-signed, so there is no chain to check. webrtc-dtls verifies
/// that the peer holds the private key of the first certificate before this runs.
pub(crate) fn peer_verifier(
    authorized_keys: AuthorizedKeys,
    on_rejected: impl Fn(String) + Send + Sync + 'static,
) -> VerifyPeerCertificateFn {
    Arc::new(move |certs, _chains| {
        let cert = certs.first().ok_or(webrtc_dtls::Error::ErrNoCertificates)?;
        let fingerprint = generate_fingerprint(cert);
        if is_authorized(&authorized_keys, &fingerprint) {
            Ok(())
        } else {
            on_rejected(fingerprint);
            Err(webrtc_dtls::Error::ErrVerifyDataMismatch)
        }
    })
}

/// load certificate from file
pub fn load_certificate(path: &Path) -> Result<Certificate, Error> {
    let f = File::open(path)?;

    let mut reader = BufReader::new(f);
    let mut pem = String::new();
    reader.read_to_string(&mut pem)?;
    Ok(Certificate::from_pem(pem.as_str())?)
}

pub(crate) fn load_or_generate_key_and_cert(path: &Path) -> Result<Certificate, Error> {
    if path.exists() && path.is_file() {
        Ok(load_certificate(path)?)
    } else {
        generate_key_and_cert(path)
    }
}

pub(crate) fn generate_key_and_cert(path: &Path) -> Result<Certificate, Error> {
    let cert = Certificate::generate_self_signed(["ignored".to_owned()])?;
    let serialized = cert.serialize_pem();
    let parent = path.parent().expect("is a path");
    fs::create_dir_all(parent)?;
    let f = File::create(path)?;
    #[cfg(unix)]
    {
        let mut perm = f.metadata()?.permissions();
        perm.set_mode(0o400); /* r-- --- --- */
        f.set_permissions(perm)?;
    }
    /* FIXME windows permissions */
    let mut writer = BufWriter::new(f);
    writer.write_all(serialized.as_bytes())?;
    Ok(cert)
}

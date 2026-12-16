//! The certificate of this device, and the fingerprints of all.

use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use sha2::{Digest, Sha256};
use std::{fmt, io, path::Path, str::FromStr};
use thiserror::Error;

/// SHA-256 of a certificate in DER form. Written in lowercase, separated by colons.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Fingerprint([u8; 32]);

#[derive(Debug, Error)]
#[error("not a SHA-256 fingerprint")]
pub struct InvalidFingerprint;

impl Fingerprint {
    pub fn of(certificate: &[u8]) -> Self {
        Self(Sha256::digest(certificate).into())
    }

    /// the beginning, for logs
    pub fn short(&self) -> String {
        self.to_string()[..11].to_owned()
    }
}

impl fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, byte) in self.0.iter().enumerate() {
            let colon = if i == 0 { "" } else { ":" };
            write!(f, "{colon}{byte:02x}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl FromStr for Fingerprint {
    type Err = InvalidFingerprint;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let mut bytes = [0; 32];
        let mut parts = s.trim().split(':');
        for byte in &mut bytes {
            let part = parts.next().ok_or(InvalidFingerprint)?;
            if part.len() != 2 || !part.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(InvalidFingerprint);
            }
            *byte = u8::from_str_radix(part, 16).map_err(|_| InvalidFingerprint)?;
        }
        match parts.next() {
            None => Ok(Self(bytes)),
            Some(_) => Err(InvalidFingerprint),
        }
    }
}

#[derive(Debug, Error)]
pub enum IdentityError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("invalid certificate file: {0}")]
    Pem(#[from] pem::PemError),
    #[error("the certificate file has no {0}")]
    Missing(&'static str),
    #[error("the certificate or its key cannot be used: {0}")]
    Tls(#[from] rustls::Error),
}

/// The certificate of this device and its private key.
pub struct Identity {
    pub(crate) certificate: CertificateDer<'static>,
    pub(crate) key: PrivateKeyDer<'static>,
}

impl Identity {
    /// the file that `webrtc_dtls` writes, see [`Self::from_pem`]
    pub fn load(path: &Path) -> Result<Self, IdentityError> {
        Self::from_pem(&std::fs::read_to_string(path)?)
    }

    /// `webrtc_dtls` puts the key first, in PKCS#8 form but under the name `PRIVATE_KEY`,
    /// with an underscore, which other PEM readers do not know.
    pub fn from_pem(text: &str) -> Result<Self, IdentityError> {
        let (mut key, mut certificate) = (None, None);
        for block in pem::parse_many(text)? {
            match block.tag() {
                "PRIVATE_KEY" | "PRIVATE KEY" if key.is_none() => {
                    key = Some(PrivatePkcs8KeyDer::from(block.into_contents()).into());
                }
                "CERTIFICATE" if certificate.is_none() => {
                    certificate = Some(CertificateDer::from(block.into_contents()));
                }
                _ => {}
            }
        }
        Ok(Self {
            certificate: certificate.ok_or(IdentityError::Missing("certificate"))?,
            key: key.ok_or(IdentityError::Missing("private key"))?,
        })
    }

    pub fn fingerprint(&self) -> Fingerprint {
        Fingerprint::of(&self.certificate)
    }
}

impl fmt::Debug for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Identity({})", self.fingerprint())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprints_are_written_like_in_the_config() {
        let fingerprint = Fingerprint::of(b"certificate");
        let text = fingerprint.to_string();
        assert_eq!(text.len(), 95);
        assert!(
            text.chars()
                .all(|c| matches!(c, '0'..='9' | 'a'..='f' | ':'))
        );
        assert_eq!(text.parse::<Fingerprint>().unwrap(), fingerprint);
        assert_eq!(
            text.to_uppercase().parse::<Fingerprint>().unwrap(),
            fingerprint
        );
    }

    #[test]
    fn other_texts_are_no_fingerprints() {
        let text = Fingerprint::of(b"x").to_string();
        for bad in [
            "".to_owned(),
            text[3..].to_owned(),
            format!("{text}:00"),
            text.replace(':', ""),
            text.replacen(&text[..2], "+1", 1),
            text.replacen(&text[..2], "é", 1),
        ] {
            assert!(bad.parse::<Fingerprint>().is_err(), "{bad}");
        }
    }

    #[test]
    fn the_file_of_webrtc_dtls_is_read() {
        let certificate =
            webrtc_dtls::crypto::Certificate::generate_self_signed(["ignored".to_owned()]).unwrap();
        let text = certificate.serialize_pem();
        assert!(text.contains("BEGIN PRIVATE_KEY"));
        let identity = Identity::from_pem(&text).unwrap();
        assert_eq!(
            identity.fingerprint(),
            Fingerprint::of(&certificate.certificate[0])
        );
        // and no key in the output
        assert_eq!(
            format!("{identity:?}"),
            format!("Identity({})", identity.fingerprint())
        );
    }

    #[test]
    fn incomplete_files_are_refused() {
        assert!(Identity::from_pem("").is_err());
        let certificate = pem::encode(&pem::Pem::new("CERTIFICATE", vec![1, 2, 3]));
        assert!(matches!(
            Identity::from_pem(&certificate),
            Err(IdentityError::Missing("private key"))
        ));
    }
}

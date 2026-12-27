//! The key releases are signed with (ed25519): the owner's half, which
//! signs, and the half built into every Havn, which only checks.

use std::fmt;

use aws_lc_rs::signature::{ED25519, Ed25519KeyPair, KeyPair as _, UnparsedPublicKey};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use crate::ReleaseError;

/// The first line of the private key's file.
const WARNING: &str = "# Havn's release key. Whoever has this file can sign versions that every Havn built with its public half installs. Keep it off servers and out of repositories, and keep a copy.";

/// The private half.
pub struct ReleaseKey(Ed25519KeyPair);

impl ReleaseKey {
    pub fn generate() -> Self {
        Self(Ed25519KeyPair::generate().expect("the system gives random numbers"))
    }

    /// The key in the file that [`ReleaseKey::render`] wrote.
    pub fn parse(file: &str) -> Result<Self, ReleaseError> {
        let key = file
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty() && !line.starts_with('#'))
            .and_then(|line| STANDARD.decode(line).ok())
            .and_then(|key| Ed25519KeyPair::from_pkcs8(&key).ok());
        key.map(Self)
            .ok_or(ReleaseError::NotAKey("what is in that file"))
    }

    /// The file to keep the key in: a warning, and the key.
    pub fn render(&self) -> String {
        let key = self.0.to_pkcs8().expect("a whole key can be written down");
        format!("{WARNING}\n{}\n", STANDARD.encode(key.as_ref()))
    }

    pub fn public(&self) -> PublicKey {
        PublicKey(self.0.public_key().as_ref().to_vec())
    }

    pub fn sign(&self, bytes: &[u8]) -> String {
        STANDARD.encode(self.0.sign(bytes).as_ref())
    }
}

/// The public half.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicKey(Vec<u8>);

impl PublicKey {
    /// The key as `Display` writes it.
    pub fn parse(text: &str) -> Result<Self, ReleaseError> {
        match STANDARD.decode(text.trim()) {
            Ok(key) if key.len() == aws_lc_rs::signature::ED25519_PUBLIC_KEY_LEN => Ok(Self(key)),
            _ => Err(ReleaseError::NotAKey("public_key")),
        }
    }

    /// Whether `signature` was made over `bytes` with the other half.
    pub(crate) fn signed(&self, bytes: &[u8], signature: &str) -> bool {
        STANDARD.decode(signature.trim()).is_ok_and(|signature| {
            UnparsedPublicKey::new(&ED25519, &self.0)
                .verify(bytes, &signature)
                .is_ok()
        })
    }
}

impl fmt::Display for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&STANDARD.encode(&self.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_is_read_back_from_its_file() {
        let key = ReleaseKey::generate();
        let file = key.render();
        assert!(file.starts_with("# "), "the file says what it is");
        let back = ReleaseKey::parse(&file.replace('\n', "\r\n")).unwrap();
        assert_eq!(back.public(), key.public());
        assert_eq!(
            PublicKey::parse(&key.public().to_string()),
            Ok(key.public())
        );
        assert!(ReleaseKey::parse("").is_err());
        assert!(ReleaseKey::parse(&key.public().to_string()).is_err());
        assert!(PublicKey::parse("").is_err());
        assert!(PublicKey::parse(&key.public().to_string()[..20]).is_err());
    }
}

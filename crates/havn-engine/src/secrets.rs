//! Havn's encryption key, and secrets locked with it.
//!
//! One key locks every secret Havn stores (app variables marked secret,
//! database passwords, registry tokens, the secrets of storage keys) and
//! every backup of its own data. It lives in a small text file in the data
//! directory, beside the state but never inside a backup: a backup is only
//! useful to someone who also holds a copy of the key, which is the point.
//!
//! When the key is changed the old one is kept in the same file, marked
//! `earlier`, so backups made with it can still be opened, and the secrets
//! in the state such a backup brings back. Every stored secret is locked
//! again with the new key at once (`system.rs`).
//!
//! Locking is ChaCha20-Poly1305 with a random nonce per secret; the
//! nonce travels in front of what it locked. A secret is bound to what it
//! is for (its `context`), so a locked token cannot be moved to another
//! registry's place and still open.

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use chacha20poly1305::aead::rand_core::RngCore;
use chacha20poly1305::aead::{Aead, KeyInit, OsRng, Payload};
use chacha20poly1305::{AeadCore, ChaCha20Poly1305, Nonce};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::store::replace_file;

/// The key file's name in the data directory.
pub const KEY_FILE: &str = "havn.key";

const NONCE_LEN: usize = 12;
const HEADER: &str = "# Havn's encryption key. It unlocks the secrets Havn stores and its backups.\n\
# Keep a copy somewhere other than the server Havn runs on.\n";

#[derive(Debug, thiserror::Error)]
pub enum KeyError {
    #[error("cannot use the key file {path}: {source}")]
    Io { path: PathBuf, source: io::Error },
    #[error("{path} is not a Havn key file: {reason}")]
    Unreadable { path: PathBuf, reason: String },
    #[error(
        "the key file {path} is missing, and the state holds secrets only it can open; put the key back (a copy from `havn key:export`)"
    )]
    Missing { path: PathBuf },
}

/// The text of a key file. Windows PowerShell saves what a command prints as
/// UTF-16, and some editors put a mark before UTF-8.
fn text_of(bytes: &[u8]) -> String {
    let utf16 = |bytes: &[u8], unit: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = bytes.as_chunks().0.iter().map(|pair| unit(*pair)).collect();
        String::from_utf16_lossy(&units)
    };
    match bytes {
        [0xFF, 0xFE, rest @ ..] => utf16(rest, u16::from_le_bytes),
        [0xFE, 0xFF, rest @ ..] => utf16(rest, u16::from_be_bytes),
        [0xEF, 0xBB, 0xBF, rest @ ..] | rest => String::from_utf8_lossy(rest).into_owned(),
    }
}

/// One key: 32 random bytes.
#[derive(Clone, PartialEq, Eq)]
pub struct Key([u8; 32]);

impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Key({})", self.fingerprint())
    }
}

impl Key {
    pub fn generate() -> Self {
        Self(ChaCha20Poly1305::generate_key(&mut OsRng).into())
    }

    /// A short name for the key that gives nothing of it away: the start
    /// of its SHA-256, in hex.
    pub fn fingerprint(&self) -> String {
        hex(&Sha256::digest(self.0)[..8])
    }

    fn cipher(&self) -> ChaCha20Poly1305 {
        ChaCha20Poly1305::new(&self.0.into())
    }

    /// Locks `plain`, bound to `context`.
    pub fn seal(&self, plain: &[u8], context: &[u8]) -> Vec<u8> {
        let nonce = ChaCha20Poly1305::generate_nonce(&mut OsRng);
        let locked = self
            .cipher()
            .encrypt(
                &nonce,
                Payload {
                    msg: plain,
                    aad: context,
                },
            )
            // Only fails for messages of more than 256 GiB.
            .unwrap_or_default();
        let mut sealed = nonce.to_vec();
        sealed.extend(locked);
        sealed
    }

    /// Unlocks what [`Key::seal`] locked with the same `context`, or `None`
    /// if it was locked with another key, for another context, or changed.
    pub fn open(&self, sealed: &[u8], context: &[u8]) -> Option<Vec<u8>> {
        if sealed.len() < NONCE_LEN {
            return None;
        }
        let (nonce, locked) = sealed.split_at(NONCE_LEN);
        self.cipher()
            .decrypt(
                Nonce::from_slice(nonce),
                Payload {
                    msg: locked,
                    aad: context,
                },
            )
            .ok()
    }
}

/// The key in use and the ones before it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Keys {
    pub current: Key,
    /// Newest first.
    pub earlier: Vec<Key>,
}

impl Keys {
    pub fn generate() -> Self {
        Self {
            current: Key::generate(),
            earlier: Vec::new(),
        }
    }

    /// The current key and then the earlier ones.
    fn all(&self) -> impl Iterator<Item = &Key> {
        std::iter::once(&self.current).chain(&self.earlier)
    }

    /// The key with this fingerprint, current or earlier.
    pub fn find(&self, fingerprint: &str) -> Option<&Key> {
        self.all().find(|key| key.fingerprint() == fingerprint)
    }

    /// Opens a stored secret. It is locked with an earlier key when the
    /// state is older than the key file: it was restored from a backup, or
    /// Havn stopped after it changed the key and before it saved the state.
    pub fn unlock(&self, sealed: &Sealed, context: &str) -> Option<String> {
        self.all().find_map(|key| sealed.unlock(key, context))
    }

    /// A new current key; the one before is kept as the newest earlier key.
    pub fn changed(&self) -> Self {
        let mut earlier = vec![self.current.clone()];
        earlier.extend(self.earlier.iter().cloned());
        Self {
            current: Key::generate(),
            earlier,
        }
    }

    /// The file's text.
    pub fn render(&self) -> String {
        let mut text = HEADER.to_owned();
        text.push_str(&format!("key {}\n", hex(&self.current.0)));
        for key in &self.earlier {
            text.push_str(&format!("earlier {}\n", hex(&key.0)));
        }
        text
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let mut current = None;
        let mut earlier = Vec::new();
        for line in text.lines().map(str::trim) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (kind, value) = line
                .split_once(' ')
                .ok_or_else(|| format!("the line \"{line}\" is not a key"))?;
            let bytes: [u8; 32] = unhex(value.trim())
                .and_then(|bytes| bytes.try_into().ok())
                .ok_or_else(|| "a key is 64 hexadecimal digits".to_owned())?;
            match kind {
                "key" if current.is_none() => current = Some(Key(bytes)),
                "key" => return Err("it has two current keys".to_owned()),
                "earlier" => earlier.push(Key(bytes)),
                other => return Err(format!("\"{other}\" is not a kind of key")),
            }
        }
        let current = current.ok_or_else(|| "it has no current key".to_owned())?;
        Ok(Self { current, earlier })
    }

    pub fn read(path: &Path) -> Result<Self, KeyError> {
        let bytes = fs::read(path).map_err(|source| KeyError::Io {
            path: path.to_owned(),
            source,
        })?;
        Self::parse(&text_of(&bytes)).map_err(|reason| KeyError::Unreadable {
            path: path.to_owned(),
            reason,
        })
    }

    /// Replaces the file whole, so a crash leaves the old one. Only its
    /// owner may read it.
    pub fn write(&self, path: &Path) -> Result<(), KeyError> {
        replace_file(path, self.render().as_bytes(), true).map_err(|source| KeyError::Io {
            path: path.to_owned(),
            source,
        })
    }

    /// The key in `path`, or a new one written there. Says whether it is new.
    pub fn load_or_create(path: &Path) -> Result<(Self, bool), KeyError> {
        match fs::metadata(path) {
            Ok(_) => Ok((Self::read(path)?, false)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let keys = Self::generate();
                keys.write(path)?;
                Ok((keys, true))
            }
            Err(source) => Err(KeyError::Io {
                path: path.to_owned(),
                source,
            }),
        }
    }
}

/// A secret at rest: locked with the current key, written in hex.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Sealed(String);

impl fmt::Debug for Sealed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Sealed(..)")
    }
}

impl Sealed {
    pub fn lock(key: &Key, plain: &str, context: &str) -> Self {
        Self(hex(&key.seal(plain.as_bytes(), context.as_bytes())))
    }

    pub fn unlock(&self, key: &Key, context: &str) -> Option<String> {
        let bytes = unhex(&self.0)?;
        String::from_utf8(key.open(&bytes, context.as_bytes())?).ok()
    }
}

/// Letters and digits that cannot be mistaken for each other.
pub(crate) const PASSWORD_LETTERS: &[u8] =
    b"abcdefghjkmnpqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789";

/// A new password: 32 letters and digits from the system's random source.
pub fn random_password() -> String {
    random_text(PASSWORD_LETTERS, 32)
}

/// `length` characters of `alphabet` (ASCII, at most 256 of them) from the
/// system's random source, each equally likely.
pub fn random_text(alphabet: &[u8], length: usize) -> String {
    let mut out = String::with_capacity(length);
    let mut byte = [0u8; 1];
    // Bytes past the largest multiple of the alphabet are thrown back, so
    // every letter is equally likely.
    let fair = 256 - 256 % alphabet.len();
    while out.len() < length {
        OsRng.fill_bytes(&mut byte);
        let pick = usize::from(byte[0]);
        if pick < fair {
            out.push(char::from(alphabet[pick % alphabet.len()]));
        }
    }
    out
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(text.get(at..at + 2)?, 16).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn a_secret_opens_only_with_its_key_and_its_context() {
        let key = Key::generate();
        let sealed = Sealed::lock(&key, "s3cret", "registry ghcr.io/acme");
        assert_eq!(
            sealed.unlock(&key, "registry ghcr.io/acme").as_deref(),
            Some("s3cret")
        );
        assert_eq!(sealed.unlock(&key, "registry quay.io"), None);
        assert_eq!(
            sealed.unlock(&Key::generate(), "registry ghcr.io/acme"),
            None
        );
        assert!(!format!("{sealed:?}").contains("s3cret"));
    }

    #[test]
    fn the_key_file_keeps_earlier_keys_and_reads_back() {
        let keys = Keys::generate().changed().changed();
        assert_eq!(keys.earlier.len(), 2);
        let again = Keys::parse(&keys.render()).unwrap();
        assert_eq!(again, keys);
        let old = keys.earlier[1].fingerprint();
        assert!(keys.find(&old).is_some());
        assert!(keys.find("0000000000000000").is_none());
        for bad in ["", "key 12", "key zz", "earlier 00", "salt 00"] {
            assert!(Keys::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_key_file_saved_by_powershell_or_an_editor_reads_too() {
        let keys = Keys::generate().changed();
        let text = keys.render();
        let saved = |mark: &[u8], bytes: Vec<u8>| [mark, &bytes].concat();
        let units = |bytes: fn(u16) -> [u8; 2]| text.encode_utf16().flat_map(bytes).collect();
        for file in [
            saved(&[], text.clone().into_bytes()),
            saved(&[0xEF, 0xBB, 0xBF], text.clone().into_bytes()),
            saved(&[0xFF, 0xFE], units(u16::to_le_bytes)),
            saved(&[0xFE, 0xFF], units(u16::to_be_bytes)),
        ] {
            assert_eq!(Keys::parse(&text_of(&file)).unwrap(), keys);
        }
    }

    #[test]
    fn a_secret_locked_with_an_earlier_key_still_opens() {
        let first = Keys::generate();
        let sealed = Sealed::lock(&first.current, "s3cret", "a token");
        let keys = first.changed().changed();
        assert_eq!(keys.unlock(&sealed, "a token").as_deref(), Some("s3cret"));
        assert_eq!(keys.unlock(&sealed, "another token"), None);
        assert_eq!(Keys::generate().unlock(&sealed, "a token"), None);
    }

    #[test]
    fn a_password_is_long_and_unambiguous() {
        let one = random_password();
        assert_eq!(one.len(), 32);
        assert_ne!(one, random_password());
        assert!(one.bytes().all(|byte| PASSWORD_LETTERS.contains(&byte)));
    }

    #[test]
    fn hex_goes_both_ways() {
        assert_eq!(hex(&[0, 15, 255]), "000fff");
        assert_eq!(unhex("000fff"), Some(vec![0, 15, 255]));
        assert_eq!(unhex("0f0"), None);
        assert_eq!(unhex("zz"), None);
    }
}

//! A release of Havn, as `cargo xtask release` writes it on the owner's
//! computer and a running Havn reads it from the feed: one list with the
//! newest version and its program for each system ([`LIST`]), and a
//! signature over exactly those bytes ([`SIGNATURE`]).
//!
//! The signature is what makes a release Havn's: where the files are
//! fetched from, and by which connection, does not matter. The public key
//! is built into the program ([`Source`]), the private one never leaves the
//! owner's computer ([`ReleaseKey`]).
//!
//! Nothing here touches files or the network.

mod key;
mod source;

use std::collections::BTreeMap;

use aws_lc_rs::digest;
use serde::{Deserialize, Serialize};

pub use key::{PublicKey, ReleaseKey};
pub use source::{Source, feed_is_valid};

/// The list of the newest release, in the feed's folder.
pub const LIST: &str = "releases.json";
/// The signature over the bytes of [`LIST`], beside it.
pub const SIGNATURE: &str = "releases.json.sig";

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ReleaseError {
    #[error("it is not signed with Havn's release key")]
    NotSigned,
    #[error("it is signed, but this version of Havn cannot read it: {0}")]
    Unreadable(String),
    #[error("{0} is not a release key")]
    NotAKey(&'static str),
    #[error("the release file cannot be read: {0}")]
    Source(String),
}

/// The newest version there is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    pub version: String,
    /// What it brings, in a line.
    pub note: String,
    /// Its program for each system, by [`system`].
    pub programs: BTreeMap<String, Program>,
}

/// One program of a release: a file beside the list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Program {
    pub file: String,
    /// In bytes.
    pub size: u64,
    /// In hex.
    pub sha256: String,
}

impl Release {
    /// The list to publish, and its signature.
    pub fn sign(&self, key: &ReleaseKey) -> Result<(Vec<u8>, String), ReleaseError> {
        let mut list = serde_json::to_vec_pretty(self)
            .map_err(|error| ReleaseError::Unreadable(error.to_string()))?;
        list.push(b'\n');
        let signature = key.sign(&list);
        Ok((list, signature))
    }

    /// Reads `list`, once its signature shows that it is Havn's. Nothing in
    /// a list that is not signed is looked at.
    pub fn open(list: &[u8], signature: &str, key: &PublicKey) -> Result<Self, ReleaseError> {
        if !key.signed(list, signature) {
            return Err(ReleaseError::NotSigned);
        }
        serde_json::from_slice(list).map_err(|error| ReleaseError::Unreadable(error.to_string()))
    }
}

/// The system this program runs on, as a release names it: `linux-x86_64`.
pub fn system() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

/// What the program of `version` for `system` is called.
pub fn program_file(version: &str, system: &str) -> String {
    let end = if system.starts_with("windows") {
        ".exe"
    } else {
        ""
    };
    format!("havn-{version}-{system}{end}")
}

/// Weighs a program as its bytes go by, so that it need not be in memory.
pub struct Scale {
    size: u64,
    hash: digest::Context,
}

impl Default for Scale {
    fn default() -> Self {
        Self {
            size: 0,
            hash: digest::Context::new(&digest::SHA256),
        }
    }
}

impl Scale {
    pub fn add(&mut self, bytes: &[u8]) {
        self.size += bytes.len() as u64;
        self.hash.update(bytes);
    }

    /// How many bytes went by so far.
    pub fn size(&self) -> u64 {
        self.size
    }

    /// The program those bytes are, called `file`.
    pub fn program(self, file: String) -> Program {
        let hash = self.hash.finish();
        let sha256 = hash.as_ref().iter().map(|byte| format!("{byte:02x}"));
        Program {
            file,
            size: self.size,
            sha256: sha256.collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release() -> Release {
        let mut scale = Scale::default();
        scale.add(b"a pro");
        scale.add(b"gram");
        let file = program_file("0.2.0", "linux-x86_64");
        Release {
            version: "0.2.0".to_owned(),
            note: "A fix".to_owned(),
            programs: [("linux-x86_64".to_owned(), scale.program(file))].into(),
        }
    }

    #[test]
    fn a_signed_list_is_read_back_and_a_changed_one_is_not() {
        let key = ReleaseKey::generate();
        let (list, signature) = release().sign(&key).unwrap();
        let public = key.public();
        assert_eq!(Release::open(&list, &signature, &public), Ok(release()));
        // A line end after the signature, as an editor leaves it.
        assert!(Release::open(&list, &format!("{signature}\r\n"), &public).is_ok());

        let mut changed = list.clone();
        *changed.last_mut().unwrap() = b' ';
        let not_ours = ReleaseKey::generate();
        let (_, forged) = release().sign(&not_ours).unwrap();
        for (list, signature) in [
            (&changed, signature.as_str()),
            (&list, forged.as_str()),
            (&list, ""),
            (&list, "no signature at all"),
        ] {
            assert_eq!(
                Release::open(list, signature, &public),
                Err(ReleaseError::NotSigned),
                "{signature:?}"
            );
        }
    }

    #[test]
    fn the_signature_is_checked_before_the_list_is_read() {
        let key = ReleaseKey::generate();
        let nonsense = b"not a list";
        let error = Release::open(nonsense, "", &key.public()).unwrap_err();
        assert_eq!(error, ReleaseError::NotSigned);
        let error = Release::open(nonsense, &key.sign(nonsense), &key.public()).unwrap_err();
        assert!(matches!(error, ReleaseError::Unreadable(_)), "{error}");
    }

    #[test]
    fn a_list_with_more_in_it_than_this_version_knows_is_still_read() {
        let key = ReleaseKey::generate();
        let list = br#"{"version":"9.0.0","note":"","programs":{},"since":2030}"#;
        let release = Release::open(list, &key.sign(list), &key.public()).unwrap();
        assert_eq!(release.version, "9.0.0");
    }

    #[test]
    fn a_program_is_weighed_and_named() {
        let release = release();
        let program = &release.programs["linux-x86_64"];
        assert_eq!(program.file, "havn-0.2.0-linux-x86_64");
        assert_eq!(program.size, 9);
        assert_eq!(program.sha256.len(), 64);
        assert_eq!(
            Scale::default().program(String::new()).sha256,
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            program_file("0.2.0", "windows-x86_64"),
            "havn-0.2.0-windows-x86_64.exe"
        );
    }
}

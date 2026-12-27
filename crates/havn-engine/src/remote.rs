//! Storage on another server, where backups go: the boundary between what
//! the engine wants kept there and what carries it.
//!
//! The engine names no HTTP or SSH library (`tools/arch-check`), so the
//! carrier is plugged in by whoever builds the engine: the server gives it
//! `havn-remote`, tests give it a folder. It knows whole files under names
//! such as `databases/shop/12.dump`, and nothing of what is in them.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use havn_types::Timestamp;
use havn_ui_contract::clock;
use havn_ui_contract::data::target::{self, Account, Address, DEFAULT_REGION, Login};
use havn_ui_contract::data::{Refusal, Why};

use crate::backup::PASSING_DIR;
use crate::secrets::Sealed;
use crate::system::Relock;
use crate::world::World;

/// A secret on its way to where it is needed. It is never printed.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(pub String);

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(..)")
    }
}

/// A folder on another server, and what it takes to get in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    S3 {
        /// `https://…` of the storage. `None`: Amazon's own.
        endpoint: Option<String>,
        region: String,
        bucket: String,
        /// What every name in the bucket starts with, without slashes
        /// around it. May be empty.
        prefix: String,
        access_key: String,
        secret_key: Secret,
    },
    Sftp {
        host: String,
        port: u16,
        /// Absolute, or below the user's own folder there.
        folder: String,
        user: String,
        /// The password, or a private key as text.
        secret: Secret,
        /// The key the server showed the first time. Nothing is sent to one
        /// that shows another.
        host_key: Option<String>,
    },
}

impl Place {
    /// `address` as `account` gets into it with `secret`. `None` for a
    /// folder on this server.
    pub fn new(address: &Address, account: &Account, secret: String) -> Option<Self> {
        let or =
            |text: &str, default: &str| if text.is_empty() { default } else { text }.to_owned();
        match address {
            Address::Folder(_) => None,
            Address::S3 { bucket, prefix } => Some(Place::S3 {
                endpoint: Some(account.endpoint.clone()).filter(|endpoint| !endpoint.is_empty()),
                region: or(&account.region, DEFAULT_REGION),
                bucket: bucket.clone(),
                prefix: prefix.clone(),
                access_key: account.user.clone(),
                secret_key: Secret(secret),
            }),
            Address::Sftp { host, port, folder } => Some(Place::Sftp {
                host: host.clone(),
                port: *port,
                folder: folder.clone(),
                user: account.user.clone(),
                secret: Secret(secret),
                host_key: account.host_key.clone(),
            }),
        }
    }
}

/// A place that let Havn in.
pub struct Opened {
    pub files: Box<dyn Files>,
    /// The key an SFTP server showed, to hold it to the next time.
    pub host_key: Option<String>,
}

/// Opens places. What goes wrong is said in words for a person, starting in
/// lower case and without a full stop.
#[async_trait]
pub trait Remote: Send + Sync + fmt::Debug {
    async fn open(&self, place: &Place) -> Result<Opened, String>;
}

/// The files of one place. Names are paths below it, with `/` between
/// folders, which are made as needed. Several may be on their way at once.
#[async_trait]
pub trait Files: Send + Sync {
    /// Copies `file` there as `name`, whole or not at all, over what may be
    /// there under that name.
    async fn put(&self, file: &Path, name: &str) -> Result<(), String>;
    /// Copies `name` here as `file`, which may be cut short when it fails.
    async fn get(&self, name: &str, file: &Path) -> Result<(), String>;
    /// The files right in `folder` (`""`: the place itself). None if it is
    /// not there.
    async fn list(&self, folder: &str) -> Result<Vec<Stored>, String>;
    /// Works also when it is gone already.
    async fn delete(&self, name: &str) -> Result<(), String>;
    /// Deletes what was left there by copies that were cut off, of files
    /// right in a folder whose names begin with `start` (`databases/shop/`:
    /// every file in that folder). A connection that breaks leaves nobody to
    /// do it. Only while no such copy is under way.
    async fn clear_unfinished(&self, start: &str) -> Result<(), String>;
}

/// Deletes what copies that were cut off left at `files`, of those whose
/// names begin with one of `starts`. That it does not work, as with a key
/// that may not, keeps nothing from being copied.
pub(crate) async fn clear_unfinished(files: &dyn Files, starts: &[String]) {
    for start in starts {
        if let Err(why) = files.clear_unfinished(start).await {
            tracing::warn!(%start, %why, "could not delete what a copy that was cut off left");
        }
    }
}

/// A file at a place.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stored {
    /// Its name within the folder it was listed in.
    pub name: String,
    pub size: u64,
    /// When it was put there, if the place says so.
    pub modified: Option<Timestamp>,
}

/// A place together with what opens it: all that work off the tick needs to
/// go there.
#[derive(Clone, Debug)]
pub struct Elsewhere {
    remote: Arc<dyn Remote>,
    place: Place,
}

/// What came of going to a place.
#[derive(Clone, Debug)]
pub struct Visit<T> {
    /// The key an SFTP server showed, if Havn got in.
    pub host_key: Option<String>,
    pub result: Result<T, String>,
}

impl Elsewhere {
    /// Opens the place and does `work` with its files.
    pub(crate) async fn visit<T, F>(&self, work: impl FnOnce(Box<dyn Files>) -> F) -> Visit<T>
    where
        F: Future<Output = Result<T, String>>,
    {
        match self.remote.open(&self.place).await {
            Ok(Opened { files, host_key }) => Visit {
                host_key,
                result: work(files).await,
            },
            Err(why) => Visit {
                host_key: None,
                result: Err(why),
            },
        }
    }

    /// Whether `other` goes to the same place in the same way.
    pub(crate) fn is(&self, other: &Self) -> bool {
        self.place == other.place
    }
}

/// How a target another server holds is opened: what a page shows of it,
/// and its secret, sealed for `context`.
pub(crate) type WayIn = (Account, Sealed);

impl World {
    /// The way to `address`, for work to be done there. `context` is what
    /// its secret was sealed for.
    pub(crate) fn elsewhere(
        &self,
        address: &str,
        account: Option<&Account>,
        secret: Option<&Sealed>,
        context: &str,
    ) -> Result<Elsewhere, String> {
        let secret = secret
            .and_then(|sealed| self.unseal(sealed, context))
            .ok_or("Havn has no secret for it that opens. Set the target again")?;
        let place = Place::new(
            &target::parse(address)?,
            account.unwrap_or(&Account::default()),
            secret,
        );
        Ok(Elsewhere {
            remote: self.setting.remote.clone().ok_or(NO_REMOTE)?,
            place: place.ok_or("it is a folder on this server")?,
        })
    }

    /// Seals what a person gave to sign in with at a target, if one is
    /// needed there.
    pub(crate) fn seal_login(
        &self,
        login: Option<Login>,
        context: &str,
    ) -> Result<Option<WayIn>, Refusal> {
        let Some(login) = login else {
            return Ok(None);
        };
        if self.setting.remote.is_none() {
            return Refusal::err(Why::Refused, format!("Nothing was changed: {NO_REMOTE}."));
        }
        match self.seal(&login.secret, context) {
            Some(sealed) => Ok(Some((login.account(), sealed))),
            None => Refusal::err(
                Why::Failed,
                "Havn has no key loaded, so it cannot store a secret. Nothing was changed.",
            ),
        }
    }
}

const NO_REMOTE: &str = "this Havn was started without a way to reach storage on other servers";

/// The secret of a target locked again by `relock`, if there is one, or
/// whose did not open.
pub(crate) fn relocked(
    secret: Option<&Sealed>,
    relock: &Relock<'_>,
    context: &str,
) -> Result<Option<Sealed>, String> {
    let Some(secret) = secret else {
        return Ok(None);
    };
    match relock(secret, context) {
        Some(sealed) => Ok(Some(sealed)),
        None => Err(format!("The secret of {context}")),
    }
}

/// A folder for one file on its way to another server or back, made on
/// creation and gone with what is in it when this goes.
pub(crate) struct Passing(PathBuf);

impl Passing {
    /// `what` keeps two that are under way at once apart.
    pub(crate) fn new(data_dir: &Path, what: &str) -> Result<Self, String> {
        let folder = data_dir.join(PASSING_DIR).join(what);
        std::fs::create_dir_all(&folder)
            .map_err(|error| format!("{} cannot be made: {error}", folder.display()))?;
        Ok(Self(folder))
    }

    pub(crate) fn folder(&self) -> &Path {
        &self.0
    }

    pub(crate) fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Passing {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
        // Works only once nothing else is on its way.
        let _ = self.0.parent().map(std::fs::remove_dir);
    }
}

/// Holds the server behind `account` to the key it showed, from the first
/// time on.
pub(crate) fn pin(account: &mut Option<Account>, host_key: Option<String>) {
    if let (Some(account), Some(shown)) = (account, host_key) {
        account.host_key.get_or_insert(shown);
    }
}

/// `at` as `20261219T155800Z`, which sorts by time and fits in a name.
pub fn utc_stamp(at: Timestamp) -> String {
    clock::iso(at).replace(['-', ':'], "")
}

/// The moment that a [`utc_stamp`] names.
pub fn from_utc_stamp(stamp: &str) -> Option<Timestamp> {
    let number = |from: usize, to: usize| stamp.get(from..to)?.parse::<u32>().ok();
    let at = clock::utc(
        i64::from(number(0, 4)?),
        number(4, 6)?,
        number(6, 8)?,
        number(9, 11)?,
        number(11, 13)?,
        number(13, 15)?,
    );
    // Whatever is no such stamp does not come out as it went in.
    (utc_stamp(at) == stamp).then_some(at)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stamp_names_its_moment_and_nothing_else_is_one() {
        let at = clock::utc(2026, 12, 19, 15, 58, 7);
        assert_eq!(utc_stamp(at), "20261219T155807Z");
        assert_eq!(from_utc_stamp("20261219T155807Z"), Some(at));
        for other in [
            "",
            "20261219",
            "20261219T155807",
            "list",
            "20261299T155807Z",
        ] {
            assert_eq!(from_utc_stamp(other), None, "{other}");
        }
    }
}

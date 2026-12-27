//! Object storage: buckets, the keys that open them, and apps linked to
//! them.
//!
//! Ported from `ui/demo/src/storage.rs`, whose notes are the
//! specification; what is refused, and in which words, both take from
//! [`havn_ui_contract::data::storage`]. The objects themselves are kept by
//! an [`ObjectStore`] that the binary hands the engine (Havn's own S3 server,
//! `havn-storage`, on a listener of its own); this module keeps the record
//! of what exists and who may touch it, and tells the store whenever that
//! changes. What differs from the simulation, because it is real:
//!
//! - a key's secret is kept sealed with the installation key
//!   ([`crate::secrets`]), not as a fingerprint: checking an S3 signature
//!   needs the secret itself. It is shown once, to the person who made it,
//!   and given to the store in clear;
//! - sizes, object counts and when a key was last used are what the store
//!   counted, read every second;
//! - linking an app to a bucket makes a key for that app alone and gives
//!   the app the variables to use it with on its next release;
//! - deleting objects by age is a nightly chore off the tick (`aging`), and
//!   buckets are copied to the databases' backup target and put back from
//!   there (`copies::buckets`). Havn's own backups leave bucket contents
//!   out, which the page says.
//!
//! With object storage off (no store handed over) nothing can make, empty
//! or delete a bucket, or link one; keys can still be revoked.

pub(crate) mod aging;
mod buckets;
mod keys;
mod links;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use havn_types::Timestamp;
use havn_types::storage::{Access, Object, Usage};
use havn_ui_contract::data::storage::{Bucket, Cmd, Fresh, missing_bucket};
use havn_ui_contract::data::{Outcome, Receipt, Refusal, Snapshot, Why};
use serde::{Deserialize, Serialize};

use crate::copies;
use crate::secrets::Sealed;
use crate::system::Relock;
use crate::world::World;

pub(crate) use links::{env_for, secret_values};

/// What the engine needs of the object store. Most calls are quick file
/// work (a folder made, a generation started, a folder moved aside), so
/// commands may make them. Listing objects, putting them back and deleting
/// them by age may take long, and are done off the lock.
pub trait ObjectStore: Send + Sync + fmt::Debug {
    /// Makes an empty bucket.
    fn create(&self, bucket: &str) -> Result<(), String>;
    /// Deletes every object in `bucket`; returns how many there were.
    fn empty(&self, bucket: &str) -> Result<u64, String>;
    /// Deletes `bucket`, which must hold nothing. Says so with
    /// [`StoreRefusal::NotEmpty`] if it does.
    fn delete(&self, bucket: &str) -> Result<(), StoreRefusal>;
    /// What `bucket` holds, by key.
    fn objects(&self, bucket: &str) -> Result<Vec<Object>, String>;
    /// Makes `file` hold the bytes of what `key` is now, whatever becomes of
    /// that object while they are read, and describes it. `None`: there is no
    /// such key. Whoever asked removes the file.
    fn hold(&self, bucket: &str, key: &str, file: &Path) -> Result<Option<Object>, String>;
    /// Deletes the objects written before `before`; returns how many.
    fn expire(&self, bucket: &str, before: Timestamp) -> Result<u64, String>;
    /// Where to put the bytes of an object that is put back.
    fn receiving(&self, bucket: &str) -> Result<PathBuf, String>;
    /// Makes the bytes in `received` the object `object` again, over what
    /// its key holds now. The file is gone after.
    fn put_back(&self, bucket: &str, received: &Path, object: &Object) -> Result<(), String>;
    /// Who may do what from now on.
    fn grant(&self, access: Access);
    /// What each bucket holds, counted by the store.
    fn usage(&self) -> BTreeMap<String, Usage>;
    /// The keys used since the last call.
    fn take_used(&self) -> BTreeSet<String>;
}

/// Why the store would not delete a bucket.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoreRefusal {
    NotEmpty,
    Failed(String),
}

/// The object store and the address people and apps reach it at.
#[derive(Clone, Debug)]
pub struct Objects {
    pub store: Arc<dyn ObjectStore>,
    /// Such as `http://storage.example.com:7090`, without a trailing slash.
    pub endpoint: String,
}

/// What the storage area keeps beyond the snapshot.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct Keep {
    /// Each key's secret, sealed, by key id.
    secrets: BTreeMap<String, Sealed>,
    /// A secret just made, by viewer: shown to the visit that made it for
    /// a short while, and to nobody else. In memory only.
    #[serde(skip)]
    fresh: BTreeMap<String, Fresh>,
    /// What the store was told last.
    #[serde(skip)]
    granted: Option<Access>,
    /// Buckets whose objects are to be looked at for age.
    #[serde(skip)]
    chores: Vec<aging::Chore>,
}

impl Keep {
    pub(crate) fn take_chores(&mut self) -> Vec<aging::Chore> {
        std::mem::take(&mut self.chores)
    }

    /// Whether any secret is kept, which only the key can open.
    pub(crate) fn holds_secrets(&self) -> bool {
        !self.secrets.is_empty()
    }

    /// Every secret locked again by `relock`, to be kept with
    /// [`Keep::relock_with`]; or the first key whose did not open.
    pub(crate) fn relocked(&self, relock: &Relock<'_>) -> Result<BTreeMap<String, Sealed>, String> {
        self.secrets
            .iter()
            .map(|(id, sealed)| match relock(sealed, &keys::context(id)) {
                Some(sealed) => Ok((id.clone(), sealed)),
                None => Err(format!("The secret of the storage key {id}")),
            })
            .collect()
    }

    pub(crate) fn relock_with(&mut self, secrets: BTreeMap<String, Sealed>) {
        self.secrets = secrets;
    }
}

pub fn exec(world: &mut World, command: Cmd) -> Outcome {
    count(world);
    let outcome = match command {
        Cmd::CreateBucket { name } => buckets::create(world, &name),
        Cmd::EmptyBucket { name } => buckets::empty(world, &name),
        Cmd::DeleteBucket { name } => buckets::delete(world, &name),
        Cmd::SetPublic { name, on } => buckets::set_public(world, &name, on),
        Cmd::SetLifecycle { name, days } => bucket_mut(world, &name)?.set_lifecycle(days),
        Cmd::SetCopied { name, on } => copies::buckets::set_copied(world, &name, on),
        Cmd::CopyNow { name } => copies::buckets::copy_now(world, &name),
        Cmd::PutBack { name, to } => copies::buckets::put_back(world, &name, to),
        Cmd::SetLimit { name, gib } => buckets::set_limit(world, &name, gib),
        Cmd::CreateKey {
            label,
            bucket,
            read_only,
        } => keys::create(world, &label, &bucket, read_only),
        Cmd::RotateKey { id } => keys::rotate(world, &id),
        Cmd::RevokeKey { id } => keys::revoke(world, &id),
        Cmd::ForgetSecret => {
            let viewer = world.viewer();
            world.storage.fresh.remove(&viewer);
            Ok(Receipt::silent())
        }
        Cmd::Link { bucket, app } => links::link(world, &bucket, &app),
        Cmd::Unlink { bucket, app } => links::unlink(world, &bucket, &app),
    };
    grant(world);
    outcome
}

/// What is due every night: objects that are too old go, and every bucket is
/// copied.
pub(crate) fn nightly(world: &mut World) {
    aging::nightly(world);
    copies::buckets::nightly(world);
}

pub fn tick(world: &mut World) {
    let now = world.now();
    world.data.storage.node = world.setting.node.clone();
    world.data.storage.endpoint = world
        .setting
        .objects
        .as_ref()
        .map(|objects| objects.endpoint.clone());
    world.storage.fresh.retain(|_, fresh| fresh.until > now);
    let links_went = links::forget_gone_apps(world);
    count(world);
    // Keys change only by command, or with the app they were made for.
    if links_went || world.storage.granted.is_none() {
        grant(world);
    }
}

/// Adds to `view` the secret `viewer` just made, and nobody else's.
pub(crate) fn view(world: &World, viewer: &str, view: &mut Snapshot) {
    view.storage.fresh = world.storage.fresh.get(viewer).cloned();
}

/// Takes in what the store counted: each bucket's size and objects, and
/// the keys used since the last look.
fn count(world: &mut World) {
    let Some(objects) = world.setting.objects.clone() else {
        return;
    };
    let usage = objects.store.usage();
    for bucket in &mut world.data.storage.buckets {
        if let Some(usage) = usage.get(&bucket.name) {
            bucket.size = havn_types::ByteSize(usage.bytes);
            bucket.objects = usage.objects;
        }
    }
    let used = objects.store.take_used();
    let now = world.now();
    for key in &mut world.data.storage.keys {
        if used.contains(&key.id) {
            key.last_used = Some(now);
        }
    }
}

/// Tells the store who may do what, if that changed.
fn grant(world: &mut World) {
    let Some(objects) = world.setting.objects.clone() else {
        return;
    };
    let access = keys::access(world);
    if world.storage.granted.as_ref() != Some(&access) {
        objects.store.grant(access.clone());
        world.storage.granted = Some(access);
    }
}

/// The store, or the refusal that says object storage is off.
pub(crate) fn store(world: &World) -> Result<Arc<dyn ObjectStore>, Refusal> {
    world
        .setting
        .objects
        .as_ref()
        .map(|objects| Arc::clone(&objects.store))
        .ok_or_else(|| {
            Refusal::new(
                Why::Refused,
                "Object storage is off on this server. Start Havn with --storage, or set storage_listen in havn.toml, to turn it on.",
            )
        })
}

pub(crate) fn bucket_mut<'a>(world: &'a mut World, name: &str) -> Result<&'a mut Bucket, Refusal> {
    world
        .data
        .storage
        .buckets
        .iter_mut()
        .find(|bucket| bucket.name == name)
        .ok_or_else(|| missing_bucket(name))
}

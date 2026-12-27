//! Havn's object store: buckets of objects on this server's disk, spoken
//! to with the S3 protocol.
//!
//! The objects are files under one folder (`<data>/storage`); `store.rs`
//! shows the layout and `names.rs` why nothing a client sends becomes a
//! path. The S3 side is the `s3s` crate, which parses requests, writes
//! answers and checks AWS Signature Version 4 (in the header or in a
//! presigned address); this crate answers the operations people use:
//! listing buckets and objects, putting, getting (with ranges), copying
//! and deleting objects, and multipart uploads.
//!
//! What exists and who may touch it is the engine's to say: it hands over
//! an [`Access`] list whenever that changes ([`Storage::grant`]), makes,
//! empties and deletes buckets ([`Storage::create`], [`Storage::empty`],
//! [`Storage::delete`]), and reads back what each bucket holds and which
//! keys were used. Over S3 nothing can make or delete a bucket.
//!
//! `s3s-fs`, the example server that comes with `s3s`, maps keys straight
//! to paths below the bucket's folder. That makes `a` and `a/b` collide,
//! and leaves the store at the mercy of what each operating system does
//! with names such as `..`, `con` or a trailing dot. It was read, not
//! used.
//!
//! Rules for this crate (checked by `tools/arch-check`): it knows neither
//! the engine nor the UI. Its only Havn dependency is `havn-types`, where
//! the list it is given is defined.

mod access;
mod list;
mod multipart;
mod names;
mod object;
mod receive;
mod s3;
mod server;
mod store;

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Once};
use std::time::Duration;

pub use havn_types::storage::{Access, BucketRule, KeyRule, Object, Usage};
pub use names::bucket_name_is_valid;
pub use store::Error;

use crate::access::Gate;
use crate::store::Store;

/// The region Havn says it is in. Any region a client signs for is taken.
pub const REGION: &str = "us-east-1";

/// What a multipart upload's parts must hold, as in S3: 5 MiB, all but the
/// last.
pub const MIN_PART_SIZE: u64 = 5 * 1024 * 1024;

/// How long an upload or a file being received may lie untouched before a
/// sweep removes it.
pub const STALE_AFTER: Duration = Duration::from_secs(7 * 86_400);

/// How the store behaves.
#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// What every part of a multipart upload but the last must hold.
    pub min_part_size: u64,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            min_part_size: MIN_PART_SIZE,
        }
    }
}

/// The object store. Cheap to clone; every clone is the same store.
#[derive(Clone)]
pub struct Storage {
    store: Arc<Store>,
    gate: Arc<Gate>,
    /// The folders of buckets that Havn does not know were named in the log.
    named: Arc<Once>,
}

impl Storage {
    /// Opens the store in `root`, reading what every bucket holds. Run it
    /// once at start, before anything is served: it reads the whole tree.
    pub fn open(root: &Path, options: Options) -> io::Result<Self> {
        Ok(Self {
            store: Arc::new(Store::open(root, options.min_part_size)?),
            gate: Arc::new(Gate::default()),
            named: Arc::new(Once::new()),
        })
    }

    /// Who may do what from now on. Buckets it names that have no folder
    /// get one, so a bucket brought back with Havn's state is usable.
    pub fn grant(&self, access: Access) {
        for bucket in &access.buckets {
            if let Err(error) = self.store.create(&bucket.name) {
                tracing::error!(bucket = %bucket.name, %error, "could not make the folder of a bucket");
            }
        }
        // Havn's state is older than the disk, or lost the bucket.
        self.named.call_once(|| {
            for folder in self.store.unknown(&access.buckets) {
                tracing::warn!(folder = %folder.display(), "Havn has no bucket for this folder of objects, so nobody reaches them; it is kept, and a bucket made with that name has them again");
            }
        });
        self.gate.grant(access);
    }

    /// Makes bucket `name`, keeping whatever a folder left for it holds.
    pub fn create(&self, name: &str) -> Result<(), Error> {
        self.store.create(name)
    }

    /// Deletes every object in bucket `name` at once. Returns how many
    /// there were.
    pub fn empty(&self, name: &str) -> Result<u64, Error> {
        self.store.empty(name)
    }

    /// Deletes bucket `name`, which must hold no objects.
    pub fn delete(&self, name: &str) -> Result<(), Error> {
        self.store.delete(name)
    }

    /// The descriptions of what bucket `name` holds, by key.
    pub fn objects(&self, name: &str) -> Result<Vec<Object>, Error> {
        self.store.objects(name)
    }

    /// Makes `file` hold the bytes of what `key` of `bucket` is now, whatever
    /// becomes of that object while they are read, and describes it. `None`:
    /// there is no such key. Whoever asked removes the file.
    pub fn hold(&self, bucket: &str, key: &str, file: &Path) -> Result<Option<Object>, Error> {
        self.store.hold(bucket, key, file)
    }

    /// Deletes the objects of bucket `name` that were written before the
    /// millisecond `before` since 1970. Returns how many there were.
    pub fn expire(&self, name: &str, before: u64) -> Result<u64, Error> {
        self.store.expire(name, before)
    }

    /// Where to put the bytes of an object that is put back into `bucket`.
    pub fn receiving(&self, bucket: &str) -> Result<PathBuf, Error> {
        self.store.receiving(bucket)
    }

    /// Makes the bytes in `received` (from [`Self::receiving`]) the object
    /// `object` again, over what its key holds now. The file is gone after.
    pub fn put_back(&self, bucket: &str, received: &Path, object: &Object) -> Result<(), Error> {
        self.store.put_back(bucket, received, object)
    }

    /// What every bucket holds. Counted as objects come and go, so asking
    /// costs nothing.
    pub fn usage(&self) -> BTreeMap<String, Usage> {
        self.store.usage()
    }

    /// The keys used since the last call.
    pub fn take_used(&self) -> BTreeSet<String> {
        self.gate.take_used()
    }

    /// Removes what uploads that were given up left behind.
    pub fn sweep(&self) {
        self.store.sweep(STALE_AFTER);
    }

    /// Answers S3 requests on `listener` until `shutdown` completes.
    pub async fn serve(
        &self,
        listener: tokio::net::TcpListener,
        shutdown: impl Future<Output = ()>,
    ) -> io::Result<()> {
        server::serve(
            Arc::clone(&self.store),
            Arc::clone(&self.gate),
            listener,
            shutdown,
        )
        .await
    }
}

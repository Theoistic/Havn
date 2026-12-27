//! Who may do what: the keys and buckets the engine hands over, checked on
//! every request.
//!
//! `s3s` checks the signature with the secret [`Gate`] gives it for the
//! key a request names; then [`Gate::check`] decides whether that key may
//! do this to this bucket. A key opens its one bucket or every bucket, and
//! a read-only key only reads and lists. A request without a signature may
//! only read an object of a public bucket: never list one, never write.
//! Buckets are made and deleted in Havn, not over S3, so that what exists is
//! always what the engine knows of. Some tools (rclone) ask for the bucket to
//! be made before each upload, and go on when they hear that it is theirs.
//!
//! The list is swapped whole, so a revoked key is refused from the next
//! request on.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use havn_types::storage::{Access, KeyRule};
use s3s::access::{S3Access, S3AccessContext};
use s3s::auth::{S3Auth, SecretKey};
use s3s::dto::{CopyObjectInput, CopySource};
use s3s::path::S3Path;
use s3s::{S3Request, S3Result, s3_error};

/// What a read-only key may do, and nothing more.
const READING: &[&str] = &[
    "GetObject",
    "HeadObject",
    "HeadBucket",
    "GetBucketLocation",
    "ListObjects",
    "ListObjectsV2",
    "ListBuckets",
    "ListParts",
    "ListMultipartUploads",
];

/// What anyone may do to a public bucket without a key.
const PUBLIC: &[&str] = &["GetObject", "HeadObject"];

/// What is never done over S3.
const BUCKETS: &[&str] = &["CreateBucket", "DeleteBucket"];

/// The access list in force and the keys used since it was last asked.
#[derive(Default)]
pub struct Gate {
    access: RwLock<Arc<Access>>,
    used: Mutex<BTreeSet<String>>,
}

impl Gate {
    pub fn grant(&self, access: Access) {
        *self.access.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(access);
    }

    pub fn access(&self) -> Arc<Access> {
        Arc::clone(&self.access.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// The keys that were used since the last call.
    pub fn take_used(&self) -> BTreeSet<String> {
        std::mem::take(&mut *self.used.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn key(&self, id: &str) -> Option<KeyRule> {
        self.access().key(id).cloned()
    }

    /// Whether `key` may reach `bucket` at all.
    fn opens(&self, key: &KeyRule, bucket: &str) -> S3Result<()> {
        if self.access().bucket(bucket).is_none() {
            return Err(s3_error!(NoSuchBucket));
        }
        if !key.opens(bucket) {
            return Err(s3_error!(
                AccessDenied,
                "This key does not open the bucket {bucket}."
            ));
        }
        Ok(())
    }
}

/// The secret of the key a request names, for `s3s` to check its signature.
pub struct Secrets(pub Arc<Gate>);

#[async_trait::async_trait]
impl S3Auth for Secrets {
    async fn get_secret_key(&self, access_key: &str) -> S3Result<SecretKey> {
        match self.0.key(access_key) {
            Some(key) => Ok(SecretKey::from(key.secret)),
            None => Err(s3_error!(InvalidAccessKeyId)),
        }
    }
}

/// The checks after the signature.
pub struct Rules(pub Arc<Gate>);

#[async_trait::async_trait]
impl S3Access for Rules {
    async fn check(&self, cx: &mut S3AccessContext<'_>) -> S3Result<()> {
        let operation = cx.s3_op().name();
        let bucket = match cx.s3_path() {
            S3Path::Root => None,
            S3Path::Bucket { bucket } | S3Path::Object { bucket, .. } => Some(bucket.to_string()),
        };
        let Some(credentials) = cx.credentials() else {
            let public = bucket
                .as_deref()
                .and_then(|bucket| self.0.access().bucket(bucket).map(|rule| rule.public))
                .unwrap_or(false);
            return if public && PUBLIC.contains(&operation) {
                Ok(())
            } else {
                Err(s3_error!(AccessDenied, "A key is needed for this."))
            };
        };
        let key = self
            .0
            .key(&credentials.access_key)
            .ok_or_else(|| s3_error!(InvalidAccessKeyId))?;
        self.0
            .used
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key.id.clone());
        if BUCKETS.contains(&operation) {
            let theirs =
                !key.read_only && bucket.is_some_and(|bucket| self.0.opens(&key, &bucket).is_ok());
            if operation == "CreateBucket" && theirs {
                return Err(s3_error!(BucketAlreadyOwnedByYou));
            }
            return Err(s3_error!(
                AccessDenied,
                "Buckets are made and deleted in Havn, on the page Object storage, under Databases."
            ));
        }
        if key.read_only && !READING.contains(&operation) {
            return Err(s3_error!(AccessDenied, "This key may only read."));
        }
        match bucket {
            Some(bucket) => self.0.opens(&key, &bucket),
            None => Ok(()),
        }
    }

    async fn copy_object(&self, req: &mut S3Request<CopyObjectInput>) -> S3Result<()> {
        let CopySource::Bucket { bucket, .. } = &req.input.copy_source else {
            return Err(s3_error!(
                NotImplemented,
                "Only copies from a bucket are supported."
            ));
        };
        let credentials = req
            .credentials
            .as_ref()
            .ok_or_else(|| s3_error!(AccessDenied))?;
        let key = self
            .0
            .key(&credentials.access_key)
            .ok_or_else(|| s3_error!(InvalidAccessKeyId))?;
        self.0.opens(&key, bucket)
    }
}

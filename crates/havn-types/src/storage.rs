//! What the engine tells the object store, and what it reads back.
//!
//! The engine decides who may do what; the object store carries it out.
//! The engine hands the store an [`Access`] list whenever it changes: the
//! buckets that exist, with their size limits and whether anyone may read
//! them, and the keys that open them, secrets included, because checking
//! an S3 signature needs the secret itself. In the other direction the
//! store counts what each bucket holds ([`Usage`]) and which keys were
//! used.
//!
//! What an object is ([`Object`]) is described once for the store, which
//! keeps such a description beside the bytes, and for the copies of buckets
//! on another server, which list what a bucket held.
//!
//! All of it is plain data, here so that neither side depends on the other.

use std::collections::BTreeMap;
use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// Everything the object store serves, and to whom.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Access {
    pub buckets: Vec<BucketRule>,
    pub keys: Vec<KeyRule>,
}

impl Access {
    pub fn bucket(&self, name: &str) -> Option<&BucketRule> {
        self.buckets.iter().find(|bucket| bucket.name == name)
    }

    pub fn key(&self, id: &str) -> Option<&KeyRule> {
        self.keys.iter().find(|key| key.id == id)
    }
}

/// One bucket, as the store should serve it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BucketRule {
    pub name: String,
    /// The most it may hold, in bytes. Uploads past it are refused.
    pub limit: Option<u64>,
    /// Anyone may read its objects without a key. Never list them.
    pub public: bool,
}

/// One access key.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyRule {
    /// The public half, which a request names.
    pub id: String,
    /// The secret half, in clear: S3 signatures are checked with it.
    pub secret: String,
    /// The one bucket it opens, or `None` for every bucket.
    pub bucket: Option<String>,
    /// It may only read and list.
    pub read_only: bool,
}

impl KeyRule {
    /// Whether this key opens `bucket`.
    pub fn opens(&self, bucket: &str) -> bool {
        self.bucket.as_deref().is_none_or(|only| only == bucket)
    }
}

impl fmt::Debug for KeyRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeyRule")
            .field("id", &self.id)
            .field("secret", &"..")
            .field("bucket", &self.bucket)
            .field("read_only", &self.read_only)
            .finish()
    }
}

/// What one bucket holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub objects: u64,
    pub bytes: u64,
}

/// The description of one object.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Object {
    /// The key it was stored under, whole.
    pub key: String,
    /// The name of the file that holds its bytes. Every write of an object
    /// has one of its own, so the same name means the same bytes.
    pub data: String,
    pub size: u64,
    /// The MD5 of its bytes in hex, or for a multipart upload the MD5 of
    /// the parts' MD5s followed by `-` and the number of parts, as S3 does.
    pub etag: String,
    pub content_type: Option<String>,
    #[serde(default)]
    pub headers: Headers,
    /// Milliseconds since 1970.
    pub modified: u64,
    /// What the client sent as `x-amz-meta-*`, by name.
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
}

/// What the client sent with an object for whoever fetches it, given back as
/// it came.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Headers {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_control: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_disposition: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_encoding: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_language: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires: Option<String>,
}

impl Object {
    pub fn modified_at(&self) -> SystemTime {
        UNIX_EPOCH + Duration::from_millis(self.modified)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_opens_its_bucket_or_every_one_and_hides_its_secret() {
        let key = |bucket: Option<&str>| KeyRule {
            id: "HAVNK".to_owned(),
            secret: "s3cret".to_owned(),
            bucket: bucket.map(str::to_owned),
            read_only: false,
        };
        assert!(key(Some("media")).opens("media"));
        assert!(!key(Some("media")).opens("exports"));
        assert!(key(None).opens("exports"));
        assert!(!format!("{:?}", key(None)).contains("s3cret"));
    }

    #[test]
    fn a_description_from_before_headers_were_kept_is_read() {
        let old = r#"{"key":"a.txt","data":"0.1","size":5,"etag":"e","content_type":null,"modified":7,"metadata":{}}"#;
        let object: Object = serde_json::from_str(old).unwrap();
        assert_eq!(object.headers, Headers::default());
    }
}

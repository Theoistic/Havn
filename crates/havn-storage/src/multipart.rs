//! Multipart uploads: a large object sent as numbered parts, each kept as
//! a file of its own until the client says which parts make the object.
//!
//! ```text
//! <generation>/uploads/<id>/upload.json   what the object will be
//! <generation>/uploads/<id>/<n>           the bytes of part n
//! <generation>/uploads/<id>/<n>.json      its size and MD5
//! ```
//!
//! Emptying a bucket starts a new generation, so uploads under way in it
//! end with it, as their objects would have.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use havn_types::storage::Headers;
use s3s::crypto::{Checksum as _, Md5};
use s3s::dto::StreamingBlob;
use serde::{Deserialize, Serialize};

use crate::names::{hex, upload_id_is_valid};
use crate::object::{Object, now_millis};
use crate::receive::{Room, receive};
use crate::store::{Bucket, Condition, Error, Result, remove_quietly};

/// The most parts one upload may have, as in S3.
pub const MAX_PARTS: i32 = 10_000;

/// What an upload will become.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Upload {
    pub key: String,
    pub content_type: Option<String>,
    #[serde(default)]
    pub headers: Headers,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
}

/// One part that arrived.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Part {
    pub number: i32,
    pub size: u64,
    /// The MD5 of the part, in hex.
    pub etag: String,
    pub modified: u64,
}

/// Begins an upload and returns its id.
pub async fn create(bucket: &Bucket, upload: &Upload) -> Result<String> {
    let id = uuid::Uuid::new_v4().simple().to_string();
    let folder = bucket.shelf().uploads().join(&id);
    let text = serde_json::to_vec(upload).map_err(std::io::Error::other)?;
    tokio::fs::create_dir_all(&folder).await?;
    tokio::fs::write(folder.join("upload.json"), text).await?;
    Ok(id)
}

/// An upload that was begun, and neither finished nor given up.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct UnderWay {
    pub key: String,
    pub id: String,
    pub since: SystemTime,
}

/// The uploads under way, by key and id. Plain file work.
pub fn under_way(bucket: &Bucket) -> Result<Vec<UnderWay>> {
    let folder = bucket.shelf().uploads();
    let mut found = Vec::new();
    for entry in fs::read_dir(folder)?.flatten() {
        let description = entry.path().join("upload.json");
        // One that ends meanwhile is not under way.
        let Ok(text) = fs::read(&description) else {
            continue;
        };
        let since = fs::metadata(&description).and_then(|meta| meta.modified());
        if let (Ok(upload), Ok(since), Ok(id)) = (
            serde_json::from_slice::<Upload>(&text),
            since,
            entry.file_name().into_string(),
        ) {
            let key = upload.key;
            found.push(UnderWay { key, id, since });
        }
    }
    found.sort();
    Ok(found)
}

/// The folder of upload `id` of `key`, and what it will become.
async fn find(bucket: &Bucket, id: &str, key: &str) -> Result<(PathBuf, Upload)> {
    if !upload_id_is_valid(id) {
        return Err(Error::NoSuchUpload);
    }
    let folder = bucket.shelf().uploads().join(id);
    let text = tokio::fs::read(folder.join("upload.json"))
        .await
        .map_err(|_| Error::NoSuchUpload)?;
    let upload: Upload = serde_json::from_slice(&text).map_err(|_| Error::NoSuchUpload)?;
    if upload.key != key {
        return Err(Error::NoSuchUpload);
    }
    Ok((folder, upload))
}

/// The parts of the upload in `folder` that arrived, by number.
fn parts_in(folder: &Path) -> BTreeMap<i32, Part> {
    let Ok(entries) = fs::read_dir(folder) else {
        return BTreeMap::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let number: i32 = name.to_str()?.strip_suffix(".json")?.parse().ok()?;
            let part: Part = serde_json::from_slice(&fs::read(entry.path()).ok()?).ok()?;
            (part.number == number).then_some((number, part))
        })
        .collect()
}

/// Takes in part `number` of upload `id`. `limit` is the bucket's size
/// limit, which counts the parts of this upload received so far.
pub async fn upload_part(
    bucket: &Arc<Bucket>,
    id: &str,
    key: &str,
    number: i32,
    body: StreamingBlob,
    limit: Option<u64>,
) -> Result<Part> {
    if !(1..=MAX_PARTS).contains(&number) {
        return Err(Error::BadRequest(format!(
            "A part number is from 1 to {MAX_PARTS}."
        )));
    }
    let (folder, _) = find(bucket, id, key).await?;
    let room = match limit {
        Some(limit) => {
            let earlier: u64 = {
                let folder = folder.clone();
                tokio::task::spawn_blocking(move || parts_in(&folder))
                    .await
                    .unwrap_or_default()
                    .values()
                    .filter(|part| part.number != number)
                    .map(|part| part.size)
                    .sum()
            };
            let used = bucket.usage().bytes + earlier;
            Some(Room {
                free: limit.saturating_sub(used),
                limit,
            })
        }
        None => None,
    };
    let receiving = folder.join(format!(
        "{number}.{}.partial",
        uuid::Uuid::new_v4().simple()
    ));
    let received = receive(body, &receiving, room).await?;
    let part = Part {
        number,
        size: received.size,
        etag: hex(&received.md5),
        modified: now_millis(),
    };
    let text = serde_json::to_vec(&part).map_err(std::io::Error::other)?;
    let data = folder.join(number.to_string());
    if let Err(error) = tokio::fs::rename(&receiving, &data).await {
        remove_quietly(&receiving);
        return Err(error.into());
    }
    let description = folder.join(format!("{number}.json"));
    let partial = folder.join(format!("{number}.json.partial"));
    tokio::fs::write(&partial, text).await?;
    tokio::fs::rename(&partial, &description).await?;
    Ok(part)
}

/// The parts of upload `id` that arrived, in order.
pub async fn parts(bucket: &Bucket, id: &str, key: &str) -> Result<Vec<Part>> {
    let (folder, _) = find(bucket, id, key).await?;
    let parts = tokio::task::spawn_blocking(move || parts_in(&folder))
        .await
        .unwrap_or_default();
    Ok(parts.into_values().collect())
}

/// Makes the object of upload `id` from the parts `chosen` names, in
/// order, each with the ETag the client was given for it. The upload is
/// kept when the key is not as `condition` asks.
pub async fn complete(
    bucket: &Arc<Bucket>,
    id: &str,
    key: &str,
    chosen: &[(i32, String)],
    min_part_size: u64,
    limit: Option<u64>,
    condition: Condition,
) -> Result<Object> {
    let (folder, upload) = find(bucket, id, key).await?;
    let arrived = {
        let folder = folder.clone();
        tokio::task::spawn_blocking(move || parts_in(&folder))
            .await
            .unwrap_or_default()
    };
    if chosen.is_empty() {
        return Err(Error::BadRequest(
            "An upload is completed with at least one part.".to_owned(),
        ));
    }
    if chosen.windows(2).any(|pair| pair[0].0 >= pair[1].0) {
        return Err(Error::BadRequest(
            "The parts must be listed in ascending order.".to_owned(),
        ));
    }
    let mut picked = Vec::with_capacity(chosen.len());
    for (index, (number, etag)) in chosen.iter().enumerate() {
        let part = arrived
            .get(number)
            .filter(|part| part.etag == etag.trim_matches('"'))
            .ok_or_else(|| {
                Error::BadRequest(format!("Part {number} is not one that was uploaded."))
            })?;
        if index + 1 < chosen.len() && part.size < min_part_size {
            return Err(Error::PartTooSmall(min_part_size));
        }
        picked.push(part.clone());
    }

    let receiving = bucket.receiving();
    let joined = join(&folder, &picked, &receiving).await;
    let (size, etag) = match joined {
        Ok(joined) => joined,
        Err(error) => {
            remove_quietly(&receiving);
            return Err(error);
        }
    };
    let object = Object {
        key: upload.key,
        data: String::new(),
        size,
        etag,
        content_type: upload.content_type,
        headers: upload.headers,
        modified: now_millis(),
        metadata: upload.metadata,
    };
    let committed = {
        let bucket = Arc::clone(bucket);
        tokio::task::spawn_blocking(move || bucket.commit(&receiving, object, limit, &condition))
            .await
            .map_err(std::io::Error::other)??
    };
    let _ = tokio::fs::remove_dir_all(&folder).await;
    Ok(committed)
}

/// Writes `parts` one after another to `into`. Returns the size and the
/// multipart ETag: the MD5 of the parts' MD5s, a dash and their number.
async fn join(folder: &Path, parts: &[Part], into: &Path) -> Result<(u64, String)> {
    let mut out = tokio::fs::File::create(into).await?;
    let mut digests = Md5::new();
    let mut size = 0;
    for part in parts {
        let mut file = tokio::fs::File::open(folder.join(part.number.to_string())).await?;
        size += tokio::io::copy(&mut file, &mut out).await?;
        let digest: Vec<u8> = (0..part.etag.len())
            .step_by(2)
            .filter_map(|at| u8::from_str_radix(part.etag.get(at..at + 2)?, 16).ok())
            .collect();
        digests.update(&digest);
    }
    out.sync_all().await?;
    Ok((
        size,
        format!("{}-{}", hex(&digests.finalize()), parts.len()),
    ))
}

/// Ends upload `id` without an object.
pub async fn abort(bucket: &Bucket, id: &str, key: &str) -> Result<()> {
    let (folder, _) = find(bucket, id, key).await?;
    tokio::fs::remove_dir_all(&folder).await?;
    Ok(())
}

//! Taking an upload in: the request body streamed to a file a piece at a
//! time, with its MD5 and size worked out on the way, and cut off as soon
//! as it would take the bucket past its limit.

use std::path::Path;

use futures_util::StreamExt as _;
use s3s::crypto::{Checksum as _, Md5};
use s3s::dto::StreamingBlob;
use tokio::io::AsyncWriteExt as _;

use crate::store::{Error, Result, remove_quietly};

/// How much a bucket with a size limit may still take.
#[derive(Clone, Copy, Debug)]
pub struct Room {
    pub free: u64,
    pub limit: u64,
}

/// What was received.
pub struct Received {
    pub size: u64,
    pub md5: [u8; 16],
}

/// Writes `body` to a new file at `path`. An upload that goes past `room`
/// is refused with [`Error::Full`]. On every failure the file is removed.
pub async fn receive(body: StreamingBlob, path: &Path, room: Option<Room>) -> Result<Received> {
    let result = write(body, path, room).await;
    if result.is_err() {
        remove_quietly(path);
    }
    result
}

async fn write(mut body: StreamingBlob, path: &Path, room: Option<Room>) -> Result<Received> {
    let mut file = tokio::fs::File::create(path).await?;
    let mut md5 = Md5::new();
    let mut size = 0u64;
    while let Some(chunk) = body.next().await {
        let chunk = chunk.map_err(|error| {
            if error.downcast_ref::<s3s::BodySizeLimitExceeded>().is_some() {
                Error::TooLarge
            } else {
                Error::Body(error.to_string())
            }
        })?;
        size += chunk.len() as u64;
        if let Some(room) = room
            && size > room.free
        {
            return Err(Error::Full(room.limit));
        }
        md5.update(&chunk);
        file.write_all(&chunk).await?;
    }
    file.flush().await?;
    file.sync_all().await?;
    Ok(Received {
        size,
        md5: md5.finalize(),
    })
}

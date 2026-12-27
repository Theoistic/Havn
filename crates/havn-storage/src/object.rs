//! The small file that what Havn knows about one object is kept in.
//!
//! An object is two files side by side: its bytes, in a file named after
//! the key's hash and a random suffix, and this description, in
//! `<hash>.json`, which names that file. Replacing the description is the
//! moment an upload counts: a crash before it leaves the old object whole
//! and an unnamed file that the next start removes.

use std::fs;
use std::io;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub use havn_types::storage::Object;

/// The moment `millis` milliseconds after 1970.
pub fn at(millis: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(millis)
}

/// Milliseconds since 1970, now.
pub fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

/// Reads a description written by [`write`].
pub fn read(path: &Path) -> io::Result<Object> {
    serde_json::from_slice(&fs::read(path)?).map_err(io::Error::other)
}

/// Writes `object`'s description to `path` and waits until it is on disk.
/// It counts once it is moved to its place, whole.
pub fn write(path: &Path, object: &Object) -> io::Result<()> {
    let file = fs::File::create(path)?;
    serde_json::to_writer(&file, object).map_err(io::Error::other)?;
    file.sync_all()
}

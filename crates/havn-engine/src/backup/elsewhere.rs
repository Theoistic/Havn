//! Havn's own backup on another server: the same archives under the same
//! names as in a folder, kept for as long, sent there and fetched back
//! through a folder of the data directory that is empty the rest of the
//! time.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use havn_types::Timestamp;

use super::{
    EXTENSION, PREFIX, RestoreError, Restored, Written, expired, keys_for, newest_of, or_another,
    ours, test_archive,
};
use crate::remote::{Files, Passing, clear_unfinished};
use crate::secrets::Keys;
use crate::{blocking, said};

/// The archives there, oldest first.
async fn archives(files: &dyn Files) -> Result<Vec<String>, String> {
    let there = files.list("").await?;
    Ok(ours(there.into_iter().map(|stored| stored.name), EXTENSION))
}

/// Writes a backup of `data_dir`, made at `at`, and sends it there. Those
/// no longer kept go first, as in a folder. The files in `leave` are left
/// out.
pub(crate) async fn write(
    files: &dyn Files,
    data_dir: &Path,
    keys: Keys,
    at: Timestamp,
    leave: BTreeSet<PathBuf>,
) -> Result<Written, String> {
    clear_unfinished(files, &[PREFIX.to_owned()]).await;
    for old in expired(&archives(files).await?, at) {
        if let Err(why) = files.delete(old).await {
            tracing::warn!(archive = %old, %why, "could not drop an old backup");
        }
    }
    let passing = Passing::new(data_dir, "backup")?;
    let (from, to) = (data_dir.to_owned(), passing.folder().to_owned());
    let written = blocking(move || super::write(&from, &keys, &to, at, &leave)).await?;
    files.put(&written.path, &super::name_at(at)).await?;
    Ok(written)
}

const NONE_THERE: &str = "there is no backup of Havn there";

/// The place `address` names, and the archive in it if it ends with the name
/// of one.
pub fn archive_in(address: &str) -> (&str, Option<&str>) {
    match address.rsplit_once('/') {
        Some((place, name)) if name.starts_with(PREFIX) && name.ends_with(EXTENSION) => {
            (place, Some(name))
        }
        _ => (address, None),
    }
}

/// The restore test of the newest archive there. Says which it tested, or
/// why that is of no use; or fails, where none could be fetched.
pub(crate) async fn test_restore(
    files: &dyn Files,
    data_dir: &Path,
    keys: Keys,
    now: Timestamp,
) -> Result<Result<String, String>, String> {
    let archives = archives(files).await?;
    let Some(name) = newest_of(&archives, now) else {
        return Ok(Err(NONE_THERE.to_owned()));
    };
    let passing = Passing::new(data_dir, "restore-test")?;
    let file = passing.file(name);
    files.get(name, &file).await?;
    let tested = blocking(move || test_archive(&file, &keys)).await;
    Ok(tested.map(|()| name.clone()))
}

/// Restores the backup called `archive`, or the newest there, into
/// `data_dir`, as [`restore`](super::restore) does from a folder.
pub async fn restore(
    files: &dyn Files,
    archive: Option<&str>,
    key_file: &Path,
    data_dir: &Path,
    now: Timestamp,
) -> Result<Restored, RestoreError> {
    let refused = RestoreError::Refused;
    // Before a download that may take long.
    keys_for(key_file, data_dir)?;
    let there = archives(files).await.map_err(refused)?;
    let name = match archive {
        Some(name) if !there.iter().any(|known| known == name) => {
            let why = refused(format!("There is no {name} there."));
            return Err(or_another(why, name, &there));
        }
        Some(name) => name,
        None => newest_of(&there, now).ok_or_else(|| refused(NONE_THERE.to_owned()))?,
    };
    let passing = Passing::new(data_dir, "restore").map_err(refused)?;
    let file = passing.file(name);
    let fetched = files.get(name, &file).await;
    fetched.map_err(|why| or_another(refused(said(&why)), name, &there))?;
    let (key_file, into) = (key_file.to_owned(), data_dir.to_owned());
    let restored =
        tokio::task::spawn_blocking(move || super::restore(&file, &key_file, &into, now))
            .await
            .map_err(|error| refused(error.to_string()))?;
    let restored = restored.map_err(|why| or_another(why, name, &there))?;
    Ok(Restored {
        archive: PathBuf::from(name),
        ..restored
    })
}

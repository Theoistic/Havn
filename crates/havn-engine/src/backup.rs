//! Havn's own backup: its data directory as one locked archive in a folder
//! that is not on the server's own disk (another disk, or a network share
//! mounted on the server), and the way back from one. An archive that goes
//! to another server is the same one, sent on ([`elsewhere`]).
//!
//! An archive is the data directory without the key file and without the
//! folders in [`LEFT_OUT`], as a gzipped tar, locked with the key. Its first
//! bytes name the key it was locked with, so a key file with earlier keys in
//! it opens older archives too:
//!
//! ```text
//! HAVNBAK2 <16 hex digits: the key's fingerprint> <the tar.gz in pieces>
//! ```
//!
//! What is in one can be far larger than this server's memory: database
//! backups are in the data directory too. So it is written, tested and
//! restored a piece at a time ([`pieces`] says how, and why that is safe).
//! Before that an archive was locked in one go, and began with `HAVNBAK1`.
//! Those are still read, which takes as much memory as they are large.
//!
//! Everything here is plain blocking file work. The engine runs it off the
//! tick; `havn restore` runs [`restore`] before any server starts.

pub mod elsewhere;
mod pieces;

use std::collections::BTreeSet;
use std::fs;
use std::io::{self, BufReader, Read, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use havn_types::Timestamp;
use havn_ui_contract::data::system;
use serde::Deserialize;

use self::pieces::{Locking, Unlocking, damaged};
use crate::builds::REPOSITORIES_DIR;
use crate::remote::utc_stamp;
use crate::secrets::{KEY_FILE, Key, Keys};
use crate::store::{StoreError, replace_file_with};

const MAGIC: &[u8; 8] = b"HAVNBAK2";
/// How archives locked in one go begin.
const MAGIC_WHOLE: &[u8; 8] = b"HAVNBAK1";
const FINGERPRINT_LEN: usize = 16;
const PREFIX: &str = "havn-backup-";
const EXTENSION: &str = ".havnbak";
/// An archive that is being written, or was when Havn stopped.
const PARTIAL: &str = ".havnbak.partial";
/// The state file every backup must hold to be worth restoring.
pub(crate) const STATE_FILE: &str = "state.json";
/// The folder of the data directory the object store keeps buckets in.
pub const OBJECTS_DIR: &str = "storage";
/// The folder of the data directory with the backups of apps' volumes.
pub const VOLUMES_DIR: &str = "volumes";
/// Held by the server that runs on the data directory, for as long as it
/// runs. It holds nothing, and Windows lets nobody else read it.
pub const LOCK_FILE: &str = "havn.lock";
/// The folder of the data directory with the state from before the last
/// update of Havn, for the way back.
pub const BEFORE_UPDATE_DIR: &str = "before-update";
/// Folders of the data directory that are left out of backups: every archive
/// holds everything again, one is made every hour, and buckets and pushed
/// code can be far larger than Havn's own state. So can backups of volumes.
/// Those and buckets are copied elsewhere on their own (`copies`), code comes
/// back with the next push, and files on their way are gone in a moment.
const LEFT_OUT: [&str; 5] = [
    OBJECTS_DIR,
    VOLUMES_DIR,
    REPOSITORIES_DIR,
    BEFORE_UPDATE_DIR,
    PASSING_DIR,
];
/// The folder of the data directory for files on their way to another
/// server or back from one.
pub const PASSING_DIR: &str = "passing";
/// The mark a restore leaves in the data directory: which archive it came
/// from. The Havn that starts on it takes it into its state, and holds back
/// until a person says that it takes over.
const MARK_FILE: &str = "restored.json";
/// How long archives are kept in the target. The newest is always kept.
pub const KEPT_FOR: Duration = Duration::from_secs(14 * 86_400);

/// A backup that was written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Written {
    pub path: PathBuf,
    /// The archive's size.
    pub bytes: u64,
}

/// The archive's name for a backup made at `at`: it sorts by time.
fn name_at(at: Timestamp) -> String {
    format!("{PREFIX}{}{EXTENSION}", utc_stamp(at))
}

/// The files a backup of `data_dir` holds, in name order, each as its path
/// from there: all but the key, the lock, files being written, and what is
/// in the folders in [`LEFT_OUT`]. Call it with an empty `inside`.
fn files_of(data_dir: &Path, inside: &Path) -> io::Result<Vec<PathBuf>> {
    let mut entries: Vec<_> = fs::read_dir(data_dir.join(inside))?.flatten().collect();
    entries.sort_by_key(fs::DirEntry::file_name);
    let mut files = Vec::new();
    for entry in entries {
        let name = inside.join(entry.file_name());
        let Some(kind) = unless_gone(entry.file_type())? else {
            continue;
        };
        if kind.is_dir() && !LEFT_OUT.iter().any(|folder| name == Path::new(folder)) {
            files.extend(unless_gone(files_of(data_dir, &name))?.unwrap_or_default());
        } else if kind.is_file()
            && entry.file_name() != KEY_FILE
            && entry.file_name() != LOCK_FILE
            && name.extension().is_none_or(|end| end != "partial")
        {
            files.push(name);
        }
    }
    Ok(files)
}

/// `None` for what is not there any more: files of the data directory come
/// and go while a backup is made.
fn unless_gone<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        other => other.map(Some),
    }
}

/// The size of what a backup of `data_dir` holds.
pub fn data_size(data_dir: &Path) -> io::Result<u64> {
    let mut total = 0;
    for name in files_of(data_dir, Path::new(""))? {
        total += unless_gone(fs::metadata(data_dir.join(name)))?.map_or(0, |meta| meta.len());
    }
    Ok(total)
}

/// Writes a backup of `data_dir` into `target`, made at `at`. Archives there
/// older than [`KEPT_FOR`] go first, so that a full disk gets room again.
/// The files in `leave`, paths below `data_dir`, are left out.
///
/// `target` must exist: a folder
/// that is missing usually means a disk or share that is not mounted, and
/// writing to the server's own disk instead would be no backup at all.
pub fn write(
    data_dir: &Path,
    keys: &Keys,
    target: &Path,
    at: Timestamp,
    leave: &BTreeSet<PathBuf>,
) -> Result<Written, String> {
    if !target.is_dir() {
        return Err("the folder does not exist. Is the disk or share mounted?".to_owned());
    }
    // What a crash cut off, which may be what keeps this one from fitting.
    for partial in files_in(target, PARTIAL) {
        drop_file(&target.join(partial));
    }
    prune(target, at);
    let path = target.join(name_at(at));
    let bytes = replace_file_with(&path, false, |file| {
        let head = head(MAGIC, &keys.current);
        file.write_all(&head)?;
        let locking = Locking::start(&mut *file, &keys.current, &head)?;
        let mut tar = tar::Builder::new(GzEncoder::new(locking, Compression::default()));
        append(&mut tar, data_dir, leave)?;
        tar.into_inner()?.finish()?.finish()?;
        Ok(file.metadata()?.len())
    })
    .map_err(|error| error.to_string())?;
    Ok(Written { path, bytes })
}

/// How an archive locked with `key` begins.
fn head(magic: &[u8; 8], key: &Key) -> Vec<u8> {
    [magic, key.fingerprint().as_bytes()].concat()
}

/// Adds what a backup of `data_dir` holds to `tar`, less the files in `leave`.
fn append<W: io::Write>(
    tar: &mut tar::Builder<W>,
    data_dir: &Path,
    leave: &BTreeSet<PathBuf>,
) -> io::Result<()> {
    let mut files = files_of(data_dir, Path::new(""))?;
    files.retain(|name| !leave.contains(name));
    for name in files {
        if let Some(file) = unless_gone(fs::File::open(data_dir.join(&name)))? {
            let meta = file.metadata()?;
            append_file(tar, &name, file, &meta)?;
        }
    }
    Ok(())
}

/// Adds `file` to `tar` as `name`, as long as `meta` says it is. One that
/// grew since (the audit log, a database dump being written) would run over
/// its place and make every file after it unreadable.
fn append_file<W: io::Write>(
    tar: &mut tar::Builder<W>,
    name: &Path,
    file: fs::File,
    meta: &fs::Metadata,
) -> io::Result<()> {
    let mut header = tar::Header::new_gnu();
    header.set_metadata(meta);
    let mut contents = file.take(meta.len());
    tar.append_data(&mut header, name, &mut contents)?;
    if contents.limit() > 0 {
        return Err(io::Error::other(format!(
            "{} became shorter while it was copied.",
            name.display()
        )));
    }
    Ok(())
}

/// The names of Havn's files in `target` that end in `end`, oldest first.
fn files_in(target: &Path, end: &str) -> Vec<String> {
    let entries = fs::read_dir(target).into_iter().flatten().flatten();
    let names = entries.filter_map(|entry| entry.file_name().into_string().ok());
    ours(names, end)
}

/// Those of `names` that are Havn's and end in `end`, oldest first.
fn ours(names: impl Iterator<Item = String>, end: &str) -> Vec<String> {
    let mut found: Vec<String> = names
        .filter(|name| name.starts_with(PREFIX) && name.ends_with(end))
        .collect();
    found.sort();
    found
}

fn drop_file(path: &Path) {
    if let Err(error) = fs::remove_file(path) {
        tracing::warn!(path = %path.display(), %error, "could not drop an old backup");
    }
}

/// The newest archive in `target`, as of `now`.
pub fn newest(target: &Path, now: Timestamp) -> Option<PathBuf> {
    newest_of(&files_in(target, EXTENSION), now).map(|name| target.join(name))
}

/// The newest of `archives`, which are oldest first, as of `now`. One from a
/// time that is still to come was made while the clock was ahead, and says
/// nothing about being the newest: it is taken only when there is no other.
fn newest_of(archives: &[String], now: Timestamp) -> Option<&String> {
    let latest = name_at(now);
    let made_by_now = archives.partition_point(|name| *name <= latest);
    match made_by_now {
        0 => archives.last(),
        some => archives.get(some - 1),
    }
}

/// Those of `archives` that are older than [`KEPT_FOR`], but never the
/// newest, whatever its age.
fn expired(archives: &[String], now: Timestamp) -> impl Iterator<Item = &String> {
    let oldest_kept = name_at(now.minus(KEPT_FOR));
    let newest = newest_of(archives, now);
    archives
        .iter()
        .filter(move |name| **name < oldest_kept && Some(*name) != newest)
}

/// Drops archives that are no longer kept.
fn prune(target: &Path, now: Timestamp) {
    for old in expired(&files_in(target, EXTENSION), now) {
        drop_file(&target.join(old));
    }
}

/// The gzipped tar inside the archive at `path`, unlocked with whichever
/// of `keys` locked it.
fn open(path: &Path, keys: &Keys) -> Result<Box<dyn Read>, String> {
    let cannot_read = |error: io::Error| format!("cannot read {}: {error}", path.display());
    let mut file = BufReader::new(fs::File::open(path).map_err(cannot_read)?);
    let mut head = Vec::new();
    file.by_ref()
        .take((MAGIC.len() + FINGERPRINT_LEN) as u64)
        .read_to_end(&mut head)
        .map_err(cannot_read)?;
    let whole = head.starts_with(MAGIC_WHOLE);
    if head.len() < MAGIC.len() + FINGERPRINT_LEN || !(whole || head.starts_with(MAGIC)) {
        return Err(format!("{} is not a backup of Havn.", path.display()));
    }
    let fingerprint = String::from_utf8_lossy(&head[MAGIC.len()..]);
    let key = keys.find(&fingerprint).ok_or_else(|| {
        format!(
            "{} was locked with the key {fingerprint}, which is not in the key file given. Give the copy of the key from when the backup was made.",
            path.display()
        )
    })?;
    if whole {
        let mut sealed = Vec::new();
        file.read_to_end(&mut sealed).map_err(cannot_read)?;
        let packed = key.open(&sealed, &head).ok_or_else(damaged);
        Ok(Box::new(io::Cursor::new(packed.map_err(cannot_read)?)))
    } else {
        let pieces = Unlocking::start(file, key, &head).map_err(cannot_read)?;
        Ok(Box::new(pieces))
    }
}

/// Reads the archive at `path` through to its end, a piece at a time, and
/// has `take` see each file it holds as it comes by: its path below the data
/// directory, and its contents, which `take` need not read.
fn read_through(
    path: &Path,
    keys: &Keys,
    mut take: impl FnMut(&Path, &mut dyn Read) -> io::Result<()>,
) -> Result<(), String> {
    let mut tar = tar::Archive::new(GzDecoder::new(open(path, keys)?));
    let through = || {
        let mut has_state = false;
        for entry in tar.entries()? {
            let mut entry = entry?;
            let name = entry.path()?.into_owned();
            // Only plain paths below the data directory are ever written.
            if name
                .components()
                .any(|part| !matches!(part, std::path::Component::Normal(_)))
            {
                return Err(io::Error::other(format!(
                    "it holds a path Havn never writes: {}",
                    name.display()
                )));
            }
            take(&name, &mut entry)?;
            has_state |= name == Path::new(STATE_FILE);
        }
        // The tar says where it ends. Whether the archive is whole is known
        // only at its own end.
        io::copy(&mut tar.into_inner(), &mut io::sink())?;
        if has_state {
            Ok(())
        } else {
            Err(io::Error::other("it holds no state file."))
        }
    };
    through().map_err(|error| format!("{}: {error}", path.display()))
}

/// Checks that the state in a backup can be read back: it is the JSON of a
/// state file with a version. What version it is, is for the Havn that
/// starts on it to judge.
fn check_state(state: impl Read) -> io::Result<()> {
    #[derive(Deserialize)]
    struct State {
        version: Option<u64>,
    }
    let state: State = serde_json::from_reader(BufReader::new(state))
        .map_err(|error| io::Error::other(format!("its state file cannot be read: {error}")))?;
    if state.version.is_none() {
        return Err(io::Error::other("its state file has no version."));
    }
    Ok(())
}

/// The restore test: the newest archive in `target` is unlocked and read
/// through to its end, and so is the state in it. Nothing of it is kept.
/// Says which archive it tested.
pub fn test_restore(target: &Path, keys: &Keys, now: Timestamp) -> Result<PathBuf, String> {
    let newest =
        newest(target, now).ok_or_else(|| "there is no backup in the folder.".to_owned())?;
    test_archive(&newest, keys)?;
    Ok(newest)
}

fn test_archive(archive: &Path, keys: &Keys) -> Result<(), String> {
    read_through(archive, keys, |name, contents| {
        if name == Path::new(STATE_FILE) {
            check_state(contents)?;
        }
        Ok(())
    })
}

#[derive(Debug, thiserror::Error)]
pub enum RestoreError {
    #[error("{0}")]
    Refused(String),
    #[error("cannot write to {path}: {source}")]
    Io { path: PathBuf, source: io::Error },
}

/// What a restore brought back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Restored {
    pub archive: PathBuf,
    pub files: usize,
}

/// Restores a backup into `data_dir`, which must not hold an installation
/// already. `from` is an archive or a folder of them, whose newest as of
/// `now` is taken. `key_file` is the copy of the key; it becomes the installation's
/// key file, earlier keys and all.
///
/// The files are unpacked into a folder of their own first, and moved into
/// place once all of the archive was read and found good: until then nothing
/// in `data_dir` changes, and what was unpacked goes again. That folder is
/// inside `data_dir`, which may be a disk of its own.
pub fn restore(
    from: &Path,
    key_file: &Path,
    data_dir: &Path,
    now: Timestamp,
) -> Result<Restored, RestoreError> {
    let refused = RestoreError::Refused;
    let archive = if from.is_dir() {
        newest(from, now)
            .ok_or_else(|| refused(format!("There is no backup of Havn in {}.", from.display())))?
    } else if from.is_file() {
        from.to_owned()
    } else {
        return Err(refused(format!("{} does not exist.", from.display())));
    };
    let keys = keys_for(key_file, data_dir)?;
    let unpacked = data_dir.join("restoring");
    let restored = unpack(&archive, &keys, &unpacked).and_then(|files| {
        let name = archive.file_name().unwrap_or_default();
        let mark = system::Restored {
            at: now,
            from: name.to_string_lossy().into_owned(),
        };
        fs::write(
            unpacked.join(MARK_FILE),
            serde_json::json!(mark).to_string(),
        )
        .map_err(|error| refused(format!("cannot write {MARK_FILE}: {error}")))?;
        keys.write(&unpacked.join(KEY_FILE))
            .map_err(|error| refused(error.to_string()))?;
        // The mark first: a state without it would be taken for the old Havn's.
        move_files(&[PathBuf::from(MARK_FILE)], &unpacked, data_dir)?;
        move_files(&files, &unpacked, data_dir)?;
        move_files(&[PathBuf::from(KEY_FILE)], &unpacked, data_dir)?;
        Ok(files.len())
    });
    // Empty by now, unless something went wrong.
    let _ = fs::remove_dir_all(&unpacked);
    match (restored, archive.file_name()) {
        (Ok(files), _) => Ok(Restored { archive, files }),
        (Err(why), Some(name)) if from.is_dir() => {
            let there = files_in(from, EXTENSION);
            Err(or_another(why, &name.to_string_lossy(), &there))
        }
        (Err(why), _) => Err(why),
    }
}

/// What `data_dir` was restored from, if no Havn has started on it since.
pub(crate) fn mark(data_dir: &Path) -> Result<Option<system::Restored>, StoreError> {
    let path = data_dir.join(MARK_FILE);
    let read = unless_gone(fs::read(&path));
    let mark =
        read.and_then(|mark| Ok(mark.map(|json| serde_json::from_slice(&json)).transpose()?));
    mark.map_err(|source| StoreError::Io { path, source })
}

/// Takes the mark away once the state on disk says the same: left there, it
/// would hold Havn back again after it took over.
pub(crate) fn drop_mark(data_dir: &Path) -> Result<(), StoreError> {
    let path = data_dir.join(MARK_FILE);
    let dropped = unless_gone(fs::remove_file(&path));
    dropped
        .map(drop)
        .map_err(|source| StoreError::Io { path, source })
}

/// `why` the archive `name` was not restored, and which of those that are
/// `there` a person can try in its place.
fn or_another(why: RestoreError, name: &str, there: &[String]) -> RestoreError {
    const NAMED: usize = 5;
    let RestoreError::Refused(why) = why else {
        return why;
    };
    let others = there.iter().rev().map(String::as_str);
    let others: Vec<&str> = others.filter(|other| *other != name).take(NAMED).collect();
    RestoreError::Refused(if others.is_empty() {
        why
    } else {
        format!(
            "{why} To restore another backup, add its name to where it is. The newest others are: {}.",
            others.join(", ")
        )
    })
}

/// The keys in `key_file`, to restore into `data_dir` with: refused where
/// that holds an installation.
fn keys_for(key_file: &Path, data_dir: &Path) -> Result<Keys, RestoreError> {
    let refused = RestoreError::Refused;
    let keys = Keys::read(key_file).map_err(|error| refused(error.to_string()))?;
    if data_dir.join(STATE_FILE).exists() || data_dir.join(KEY_FILE).exists() {
        return Err(refused(format!(
            "{} already holds an installation of Havn. Restore into an empty folder, or move that one away first.",
            data_dir.display()
        )));
    }
    Ok(keys)
}

/// Unpacks `archive` into the folder `to`, made anew. Says which files.
fn unpack(archive: &Path, keys: &Keys, to: &Path) -> Result<Vec<PathBuf>, RestoreError> {
    // Left behind by a restore that was cut off.
    let _ = fs::remove_dir_all(to);
    let mut files = Vec::new();
    read_through(archive, keys, |name, contents| {
        let path = to.join(name);
        fs::create_dir_all(path.parent().unwrap_or(to))
            .and_then(|()| io::copy(contents, &mut fs::File::create(&path)?))
            .map_err(|error| {
                io::Error::other(format!("cannot unpack {}: {error}", name.display()))
            })?;
        if name == Path::new(STATE_FILE) {
            check_state(fs::File::open(&path)?)?;
        }
        files.push(name.to_owned());
        Ok(())
    })
    .map_err(RestoreError::Refused)?;
    Ok(files)
}

/// Moves `files` from one folder to the same paths in another.
fn move_files(files: &[PathBuf], from: &Path, to: &Path) -> Result<(), RestoreError> {
    for name in files {
        let path = to.join(name);
        fs::create_dir_all(path.parent().unwrap_or(to))
            .and_then(|()| fs::rename(from.join(name), &path))
            .map_err(|source| RestoreError::Io { path, source })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use chacha20poly1305::aead::OsRng;
    use chacha20poly1305::aead::rand_core::RngCore;

    use super::*;

    fn dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("havn-backup-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn installation(name: &str) -> (PathBuf, Keys) {
        let data = dir(name);
        fs::write(data.join(STATE_FILE), r#"{"version":1,"world":{}}"#).unwrap();
        fs::create_dir_all(data.join("logs")).unwrap();
        fs::write(data.join("logs/today.log"), "hello").unwrap();
        fs::create_dir_all(data.join(OBJECTS_DIR).join("buckets")).unwrap();
        fs::create_dir_all(data.join(REPOSITORIES_DIR).join("shop.git")).unwrap();
        fs::write(data.join(REPOSITORIES_DIR).join("shop.git/HEAD"), b"ref").unwrap();
        fs::write(
            data.join(OBJECTS_DIR).join("buckets/photo.jpg"),
            "a bucket's bytes",
        )
        .unwrap();
        let (keys, _) = Keys::load_or_create(&data.join(KEY_FILE)).unwrap();
        (data, keys)
    }

    /// A backup with nothing left out of it.
    fn write(
        data_dir: &Path,
        keys: &Keys,
        target: &Path,
        at: Timestamp,
    ) -> Result<Written, String> {
        super::write(data_dir, keys, target, at, &BTreeSet::new())
    }

    const AT: Timestamp = Timestamp::from_millis(1_797_695_880_000);
    const DAY: Duration = Duration::from_secs(86_400);

    #[test]
    fn a_backup_holds_everything_but_the_key_and_the_buckets_and_comes_back_with_it() {
        let (data, keys) = installation("roundtrip");
        let target = dir("roundtrip-target");
        let written = write(&data, &keys, &target, AT).unwrap();
        assert!(
            written
                .path
                .ends_with("havn-backup-20261219T155800Z.havnbak")
        );
        assert_eq!(written.bytes, fs::metadata(&written.path).unwrap().len());
        assert_eq!(
            data_size(&data).unwrap(),
            29,
            "bucket contents and pushed code are left out"
        );
        let raw = fs::read(&written.path).unwrap();
        assert!(
            !raw.windows(5).any(|w| w == b"hello"),
            "the archive is locked"
        );

        assert_eq!(test_restore(&target, &keys, AT).unwrap(), written.path);

        let fresh = dir("roundtrip-fresh");
        let restored = restore(&target, &data.join(KEY_FILE), &fresh, AT).unwrap();
        assert_eq!(restored.files, 2);
        assert_eq!(
            fs::read_to_string(fresh.join("logs/today.log")).unwrap(),
            "hello"
        );
        assert_eq!(Keys::read(&fresh.join(KEY_FILE)).unwrap(), keys);
        let from = "havn-backup-20261219T155800Z.havnbak".to_owned();
        let marked = system::Restored { at: AT, from };
        assert_eq!(mark(&fresh).unwrap(), Some(marked));
        assert_eq!(mark(&data).unwrap(), None);
        assert!(
            matches!(restore(&target, &data.join(KEY_FILE), &fresh, AT), Err(RestoreError::Refused(m)) if m.contains("already holds")),
            "a restore never writes over an installation"
        );
    }

    #[test]
    fn a_file_that_changes_while_it_is_copied_does_not_spoil_the_archive() {
        let data = dir("growing");
        let log = data.join("audit.jsonl");
        fs::write(&log, "before").unwrap();
        fs::write(data.join(STATE_FILE), r#"{"version":1}"#).unwrap();
        let mut tar = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        for name in ["audit.jsonl", STATE_FILE] {
            let file = fs::File::open(data.join(name)).unwrap();
            let meta = file.metadata().unwrap();
            // As the server does while a backup is made.
            fs::write(&log, "before, and more than a block of it".repeat(20)).unwrap();
            append_file(&mut tar, Path::new(name), file, &meta).unwrap();
        }
        let packed = tar.into_inner().unwrap().finish().unwrap();
        let mut back = tar::Archive::new(GzDecoder::new(&packed[..]));
        let files: Vec<String> = back
            .entries()
            .unwrap()
            .map(|entry| io::read_to_string(entry.unwrap()).unwrap())
            .collect();
        assert_eq!(files, ["before", r#"{"version":1}"#]);

        let file = fs::File::open(&log).unwrap();
        let meta = file.metadata().unwrap();
        fs::write(&log, "short").unwrap();
        let mut tar = tar::Builder::new(Vec::new());
        let error = append_file(&mut tar, Path::new("audit.jsonl"), file, &meta).unwrap_err();
        assert!(error.to_string().contains("became shorter"), "{error}");
    }

    /// What is below `dir`, as paths from there.
    fn all_in(dir: &Path) -> Vec<PathBuf> {
        files_of(dir, Path::new("")).unwrap()
    }

    #[test]
    fn a_large_backup_comes_back_whole_or_not_at_all() {
        let (data, keys) = installation("large");
        // It does not shrink, so the archive takes several pieces.
        let mut dump = vec![0; 5 * 1024 * 1024 / 2];
        OsRng.fill_bytes(&mut dump);
        fs::create_dir_all(data.join("backups/pg-shop")).unwrap();
        fs::write(data.join("backups/pg-shop/1.dump"), &dump).unwrap();
        let target = dir("large-target");
        let written = write(&data, &keys, &target, AT).unwrap();
        assert!(written.bytes > dump.len() as u64);

        assert_eq!(test_restore(&target, &keys, AT).unwrap(), written.path);
        let fresh = dir("large-fresh");
        restore(&target, &data.join(KEY_FILE), &fresh, AT).unwrap();
        drop_mark(&fresh).unwrap();
        assert_eq!(all_in(&fresh).len(), 3);
        assert!(fs::read(fresh.join("backups/pg-shop/1.dump")).unwrap() == dump);
        assert!(!fresh.join("restoring").exists());

        let whole = fs::read(&written.path).unwrap();
        let (head, pieces) = whole.split_at(MAGIC.len() + FINGERPRINT_LEN + 60);
        let mut pieces: Vec<Vec<u8>> = pieces
            .chunks(1024 * 1024 + 16)
            .map(<[u8]>::to_vec)
            .collect();
        assert_eq!(pieces.len(), 3);
        let cut = [head, &pieces[..2].concat()].concat();
        pieces.swap(0, 1);
        let swapped = [head, &pieces.concat()].concat();
        let mut flipped = whole.clone();
        flipped[whole.len() - 9] ^= 1;
        let kept = dir("large-kept");
        fs::write(kept.join("notes.txt"), "mine").unwrap();
        for (how, archive) in [("cut", cut), ("swapped", swapped), ("flipped", flipped)] {
            fs::write(&written.path, archive).unwrap();
            let problem = test_restore(&target, &keys, AT).unwrap_err();
            assert!(problem.contains("is damaged"), "{how}: {problem}");
            let error = restore(&target, &data.join(KEY_FILE), &kept, AT).unwrap_err();
            assert!(error.to_string().contains("is damaged"), "{how}: {error}");
            assert_eq!(all_in(&kept), [Path::new("notes.txt")], "{how}");
        }
        for large in [data, target, fresh] {
            fs::remove_dir_all(large).unwrap();
        }
    }

    #[test]
    fn a_backup_from_before_archives_were_locked_in_pieces_still_comes_back() {
        let (data, keys) = installation("whole");
        let mut tar = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::default()));
        append(&mut tar, &data, &BTreeSet::new()).unwrap();
        let packed = tar.into_inner().unwrap().finish().unwrap();
        let mut archive = head(MAGIC_WHOLE, &keys.current);
        archive.extend(keys.current.seal(&packed, &archive));
        let target = dir("whole-target");
        let path = target.join(name_at(AT));
        fs::write(&path, &archive).unwrap();

        assert_eq!(test_restore(&target, &keys, AT).unwrap(), path);
        let fresh = dir("whole-fresh");
        let restored = restore(&target, &data.join(KEY_FILE), &fresh, AT).unwrap();
        assert_eq!(restored.files, 2);
        drop_mark(&fresh).unwrap();
        assert_eq!(all_in(&fresh), all_in(&data));

        archive.pop();
        fs::write(&path, &archive).unwrap();
        let problem = test_restore(&target, &keys, AT).unwrap_err();
        assert!(problem.contains("is damaged"), "{problem}");
    }

    #[test]
    fn a_backup_that_holds_what_havn_never_writes_is_not_restored() {
        let (data, keys) = installation("strange");
        let target = dir("strange-target");
        let path = target.join(name_at(AT));
        let state = (STATE_FILE, r#"{"version":1}"#);
        for (file, why) in [
            (("../havn.key", ""), "a path Havn never writes"),
            (("/etc/passwd", ""), "a path Havn never writes"),
            (("logs/today.log", ""), "no state file"),
            ((STATE_FILE, "{}"), "no version"),
            ((STATE_FILE, "{"), "cannot be read"),
        ] {
            let head = head(MAGIC, &keys.current);
            let mut archive = head.clone();
            let locking = Locking::start(&mut archive, &keys.current, &head).unwrap();
            let mut tar = tar::Builder::new(GzEncoder::new(locking, Compression::default()));
            let with_state = why.contains("path").then_some(state);
            for (name, contents) in with_state.into_iter().chain([file]) {
                // `set_path` would not take some of these.
                let mut header = tar::Header::new_gnu();
                header.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
                header.set_size(contents.len() as u64);
                header.set_cksum();
                tar.append(&header, contents.as_bytes()).unwrap();
            }
            let locking = tar.into_inner().unwrap().finish().unwrap();
            locking.finish().unwrap();
            fs::write(&path, archive).unwrap();

            let problem = test_restore(&target, &keys, AT).unwrap_err();
            assert!(problem.contains(why), "{problem}");
            let fresh = dir("strange-fresh");
            let error = restore(&target, &data.join(KEY_FILE), &fresh, AT).unwrap_err();
            assert!(error.to_string().contains(why), "{error}");
            assert_eq!(fs::read_dir(&fresh).unwrap().count(), 0, "{why}");
        }
    }

    #[test]
    fn a_backup_that_was_cut_off_leaves_nothing_that_looks_like_one() {
        let (data, keys) = installation("cut-off");
        let target = dir("cut-off-target");
        let at = AT;
        write(&data.join("gone"), &keys, &target, at).unwrap_err();
        assert_eq!(fs::read_dir(&target).unwrap().count(), 0);

        // Havn stopped while it wrote the one before.
        let partial = target.join("havn-backup-20261219T150000Z.havnbak.partial");
        fs::write(&partial, "HAVNBAK2").unwrap();
        assert_eq!(newest(&target, AT), None);
        let written = write(&data, &keys, &target, at).unwrap();
        assert!(!partial.exists());
        assert_eq!(newest(&target, AT), Some(written.path));
    }

    #[test]
    fn a_backup_needs_the_key_it_was_made_with() {
        let (data, keys) = installation("wrong-key");
        let target = dir("wrong-key-target");
        write(&data, &keys, &target, AT).unwrap();
        let other = dir("wrong-key-other");
        Keys::generate().write(&other.join(KEY_FILE)).unwrap();
        let error =
            restore(&target, &other.join(KEY_FILE), &dir("wrong-key-fresh"), AT).unwrap_err();
        assert!(
            error.to_string().contains("not in the key file given"),
            "{error}"
        );
        // A key file whose current key changed since still opens it.
        keys.changed().write(&other.join(KEY_FILE)).unwrap();
        restore(&target, &other.join(KEY_FILE), &dir("wrong-key-fresh2"), AT).unwrap();
    }

    #[test]
    fn an_archive_from_a_time_to_come_is_not_the_newest() {
        let (data, keys) = installation("to-come");
        let target = dir("to-come-target");
        // Written while the clock was a month ahead.
        let ahead = write(&data, &keys, &target, AT.plus(30 * DAY)).unwrap();
        let early = write(&data, &keys, &target, AT.minus(20 * DAY)).unwrap();
        assert_eq!(newest(&target, AT), Some(early.path.clone()));
        prune(&target, AT);
        assert_eq!(files_in(&target, EXTENSION).len(), 2, "the newest stays");
        assert_eq!(test_restore(&target, &keys, AT).unwrap(), early.path);
        let restored = restore(&target, &data.join(KEY_FILE), &dir("to-come-fresh"), AT).unwrap();
        assert_eq!(restored.archive, early.path);

        // With no other, it is what there is.
        fs::remove_file(&early.path).unwrap();
        assert_eq!(newest(&target, AT), Some(ahead.path));
    }

    #[test]
    fn a_missing_folder_is_not_written_to_and_old_archives_go() {
        let (data, keys) = installation("prune");
        let missing = std::env::temp_dir().join("havn-backup-not-mounted-anywhere");
        assert!(
            write(&data, &keys, &missing, AT)
                .unwrap_err()
                .contains("mounted")
        );
        let target = dir("prune-target");
        write(&data, &keys, &target, AT.minus(20 * DAY)).unwrap();
        write(&data, &keys, &target, AT.minus(10 * DAY)).unwrap();
        write(&data, &keys, &target, AT).unwrap();
        assert_eq!(
            files_in(&target, EXTENSION).len(),
            2,
            "the one from 20 days ago is gone"
        );
    }
}

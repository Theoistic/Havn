//! Buckets and objects as files under one folder.
//!
//! ```text
//! <root>/buckets/bucket-<name>/
//!   generation                  the id of the shelf in use
//!   <generation>/objects/<hh>/  <hash>.json and the file it names
//!   <generation>/uploads/<id>/  multipart uploads under way
//!   <generation>/tmp/           uploads being received, and descriptions
//!                               of deleted objects until their bytes went
//!   <generation>.emptied        says that this shelf was emptied and goes
//! ```
//!
//! Nothing is deleted because something else is missing: the disk may have
//! been restored in part, or be of another day than Havn's state. A shelf
//! goes when it was noted as emptied, and the folder of a bucket once it has
//! neither a `generation` file nor a shelf without that note. Where only the
//! `generation` file is missing, the shelf that is there is the bucket's. A
//! bucket whose file is damaged, or missing beside several shelves, is left
//! out, with an error in the log, and nothing touches its files until
//! someone has put it right.
//!
//! Every bucket keeps a list of its objects in memory, read from the
//! descriptions on disk when the store opens, and changed with every
//! write and delete: listings and usage figures never walk the folders.
//! A bucket is emptied by starting a new shelf and removing the old one
//! in the background, so emptying is immediate whatever it held.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use havn_types::storage::{BucketRule, Usage};
use s3s::crypto::{Checksum as _, Md5};
use s3s::dto::ETagCondition;

use crate::list::{self, Ask, Page};
use crate::names::{bucket_folder, bucket_name_is_valid, hex, key_hash};
use crate::object::{self, Object};

const GENERATION_FILE: &str = "generation";
const EMPTIED: &str = "emptied";
const BUCKET_PREFIX: &str = "bucket-";

/// What went wrong with a request to the store.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("there is no such bucket")]
    NoSuchBucket,
    #[error("the bucket could not be read when Havn started; Havn's log says why and what to do")]
    LeftOut,
    #[error("there is no such key")]
    NoSuchKey,
    #[error("there is no such upload")]
    NoSuchUpload,
    #[error("the bucket still holds objects")]
    NotEmpty,
    #[error("the object is not what the request said it must be")]
    PreconditionFailed,
    #[error("the bucket would grow past its limit of {0} bytes")]
    Full(u64),
    #[error("{0}")]
    BadRequest(String),
    #[error("a part is smaller than the {0} bytes every part but the last must have")]
    PartTooSmall(u64),
    #[error("the upload was cut off: {0}")]
    Body(String),
    #[error("the upload is larger than one request may carry")]
    TooLarge,
    #[error(transparent)]
    Io(#[from] io::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

/// The objects of every bucket.
pub struct Store {
    root: PathBuf,
    buckets: Mutex<BTreeMap<String, Arc<Bucket>>>,
    /// The least every part of a multipart upload but the last must hold.
    pub(crate) min_part_size: u64,
}

impl Store {
    /// Opens the store in `root`, reading the description of every object
    /// of every bucket there. Run once at start; it reads the whole tree.
    pub fn open(root: &Path, min_part_size: u64) -> io::Result<Self> {
        fs::create_dir_all(root.join("buckets"))?;
        let mut buckets = BTreeMap::new();
        for (name, dir) in bucket_folders(root)? {
            if was_deleted(&dir) {
                continue;
            }
            match Bucket::load(&name, dir) {
                Ok(bucket) => {
                    buckets.insert(name, Arc::new(bucket));
                }
                // One bucket must not keep all of Havn from starting.
                Err(error) => {
                    tracing::error!(bucket = %name, %error, "a bucket is left out; its files stay as they are");
                }
            }
        }
        // Where earlier versions moved deleted buckets.
        remove_folder(&root.join("trash"));
        Ok(Self {
            root: root.to_owned(),
            buckets: Mutex::new(buckets),
            min_part_size,
        })
    }

    fn buckets(&self) -> MutexGuard<'_, BTreeMap<String, Arc<Bucket>>> {
        lock(&self.buckets)
    }

    pub(crate) fn bucket(&self, name: &str) -> Result<Arc<Bucket>> {
        self.find(&self.buckets(), name)
    }

    /// Bucket `name` of `buckets`. One that is on disk and not among them
    /// could not be read.
    fn find(&self, buckets: &BTreeMap<String, Arc<Bucket>>, name: &str) -> Result<Arc<Bucket>> {
        match buckets.get(name) {
            Some(bucket) => Ok(Arc::clone(bucket)),
            None if was_deleted(&self.dir_of(name)) => Err(Error::NoSuchBucket),
            None => Err(Error::LeftOut),
        }
    }

    /// The folder of bucket `name`, which must be valid.
    fn dir_of(&self, name: &str) -> PathBuf {
        self.root.join("buckets").join(bucket_folder(name))
    }

    /// Makes bucket `name` if it is not there. What its folder holds is kept,
    /// unless the bucket was deleted: one brought back with Havn's state finds
    /// its objects again.
    pub fn create(&self, name: &str) -> Result<()> {
        if !bucket_name_is_valid(name) {
            return Err(Error::BadRequest(format!("{name} is not a bucket name")));
        }
        let mut buckets = self.buckets();
        if !buckets.contains_key(name) {
            let dir = self.dir_of(name);
            // The empty folder of a deleted bucket would lend it its age.
            let _ = fs::remove_dir(&dir);
            buckets.insert(name.to_owned(), Arc::new(Bucket::load(name, dir)?));
        }
        Ok(())
    }

    /// Deletes every object in bucket `name` at once, and uploads under
    /// way. Returns how many objects there were.
    pub fn empty(&self, name: &str) -> Result<u64> {
        self.bucket(name)?.empty()
    }

    /// Deletes bucket `name`, which must hold no objects.
    pub fn delete(&self, name: &str) -> Result<()> {
        let mut buckets = self.buckets();
        match self.find(&buckets, name) {
            Ok(bucket) => bucket.end()?,
            Err(Error::NoSuchBucket) => return Ok(()),
            Err(error) => return Err(error),
        }
        buckets.remove(name);
        Ok(())
    }

    /// The descriptions of what bucket `name` holds, by key.
    pub fn objects(&self, name: &str) -> Result<Vec<Object>> {
        Ok(self
            .bucket(name)?
            .shelf()
            .objects
            .values()
            .cloned()
            .collect())
    }

    /// Makes `file` hold the bytes of what `key` of bucket `name` is now,
    /// which it keeps when that is replaced or deleted. `None`: there is no
    /// such key.
    pub fn hold(&self, name: &str, key: &str, file: &Path) -> Result<Option<Object>> {
        self.bucket(name)?.hold(key, file)
    }

    /// Deletes the objects of bucket `name` that were written before the
    /// millisecond `before`. Returns how many there were.
    pub fn expire(&self, name: &str, before: u64) -> Result<u64> {
        self.bucket(name)?.expire(before)
    }

    /// A new file to receive an object of bucket `name` into.
    pub fn receiving(&self, name: &str) -> Result<PathBuf> {
        Ok(self.bucket(name)?.receiving())
    }

    /// Makes the bytes in `received` the object `object` of bucket `name`
    /// again, as it was described then, over what its key holds now.
    pub fn put_back(&self, name: &str, received: &Path, object: &Object) -> Result<()> {
        self.bucket(name)?.put_back(received, object)
    }

    /// What every bucket holds, from the counts kept in memory.
    pub fn usage(&self) -> BTreeMap<String, Usage> {
        self.buckets()
            .iter()
            .map(|(name, bucket)| (name.clone(), bucket.usage()))
            .collect()
    }

    /// The folders of the buckets that are none of `known`.
    pub fn unknown(&self, known: &[BucketRule]) -> Vec<PathBuf> {
        let buckets = self.buckets();
        let unknown = buckets
            .iter()
            .filter(|(name, _)| known.iter().all(|rule| rule.name != **name));
        unknown.map(|(_, bucket)| bucket.dir.clone()).collect()
    }

    /// Removes what is left behind: folders of deleted buckets, shelves that
    /// were emptied and could not be removed at once, uploads untouched
    /// for `stale_after`, and files being received that were abandoned.
    pub fn sweep(&self, stale_after: std::time::Duration) {
        self.sweep_folders();
        let buckets: Vec<Arc<Bucket>> = self.buckets().values().cloned().collect();
        for bucket in buckets {
            bucket.sweep(stale_after);
        }
    }

    /// Removes the generations that were emptied, and the folders of deleted
    /// buckets once they hold none. Looks under the lock: a bucket made
    /// meanwhile would have its folder taken for a deleted one's.
    fn sweep_folders(&self) {
        let buckets = self.buckets();
        for (name, dir) in bucket_folders(&self.root).unwrap_or_default() {
            if let Some(bucket) = buckets.get(&name) {
                remove_emptied(&dir, Some(&bucket.shelf().generation));
            } else if was_deleted(&dir) {
                remove_emptied(&dir, None);
                remove_quietly(&partial_marker(&dir));
                // Only once nothing is left in it.
                let _ = fs::remove_dir(&dir);
            }
        }
    }
}

/// What a write asks of the object its key holds: the `If-Match` and
/// `If-None-Match` of the request.
#[derive(Clone, Debug, Default)]
pub(crate) struct Condition {
    pub(crate) if_match: Option<ETagCondition>,
    pub(crate) if_none_match: Option<ETagCondition>,
}

impl Condition {
    /// Refuses the write unless `held`, the object there now, is as asked.
    fn check(&self, held: Option<&Object>) -> Result<()> {
        let names = |condition: &ETagCondition, object: &Object| {
            condition
                .as_etag()
                .is_none_or(|etag| etag.value() == object.etag)
        };
        if let Some(wanted) = &self.if_match {
            let held = held.ok_or(Error::NoSuchKey)?;
            if !names(wanted, held) {
                return Err(Error::PreconditionFailed);
            }
        }
        if let (Some(unwanted), Some(object)) = (&self.if_none_match, held)
            && names(unwanted, object)
        {
            return Err(Error::PreconditionFailed);
        }
        Ok(())
    }
}

/// One bucket: its folder and the list of its objects.
pub(crate) struct Bucket {
    dir: PathBuf,
    shelf: Mutex<Shelf>,
}

/// The objects of one generation of a bucket.
pub(crate) struct Shelf {
    /// The folder of the generation in use.
    pub(crate) generation: PathBuf,
    pub(crate) objects: BTreeMap<String, Object>,
    pub(crate) bytes: u64,
}

impl Shelf {
    fn objects_dir(&self) -> PathBuf {
        self.generation.join("objects")
    }

    /// The folder the files of `key` are in.
    fn folder_of(&self, hash: &str) -> PathBuf {
        self.objects_dir().join(&hash[..2])
    }

    /// The file that holds the bytes of `object`.
    pub(crate) fn data_of(&self, object: &Object) -> PathBuf {
        self.folder_of(&key_hash(&object.key)).join(&object.data)
    }

    pub(crate) fn uploads(&self) -> PathBuf {
        self.generation.join("uploads")
    }

    pub(crate) fn tmp(&self) -> PathBuf {
        self.generation.join("tmp")
    }
}

impl Bucket {
    /// Reads bucket `name` from `dir`, making what is missing.
    fn load(name: &str, dir: PathBuf) -> io::Result<Self> {
        fs::create_dir_all(&dir)?;
        let marker = dir.join(GENERATION_FILE);
        let unusable = |reason: &str| {
            io::Error::other(format!(
                "{} cannot be used: {reason}. It must hold the name of the folder beside it that has the bucket's objects (32 letters and digits). Write that name into it and start Havn again.",
                marker.display()
            ))
        };
        let named = match fs::read_to_string(&marker) {
            Ok(id) if is_generation(id.trim()) => Some(id.trim().to_owned()),
            Ok(_) => return Err(unusable("it is damaged")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(unusable(&error.to_string())),
        };
        if let Some(id) = &named {
            // Left by an emptying that was cut off before it counted.
            match fs::remove_file(emptied_note(&dir.join(id))) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
        let held = generations(&dir)?;
        let id = match (&named, held.as_slice()) {
            (Some(id), held) if held.contains(id) => id.clone(),
            (None, []) => new_id(),
            (Some(id), []) => {
                tracing::warn!(bucket = name, folder = %dir.join(id).display(), "the folder with the bucket's objects is missing, so the bucket is empty");
                id.clone()
            }
            (_, [only]) => {
                tracing::warn!(bucket = name, folder = %dir.join(only).display(), "the bucket's file `generation` was missing, or named a folder that is not there; Havn wrote it anew, for the one folder of objects that is");
                only.clone()
            }
            _ => {
                return Err(unusable(
                    "it is missing, or names a folder that is not there, and there are several to choose from",
                ));
            }
        };
        if named.as_ref() != Some(&id) {
            start_generation(&dir, &id)?;
        }
        for other in held.iter().filter(|other| **other != id) {
            tracing::warn!(bucket = name, folder = %dir.join(other).display(), "this folder may have objects the bucket held once; it is not used, and Havn does not delete it");
        }
        let generation = dir.join(&id);
        let mut shelf = Shelf {
            generation,
            objects: BTreeMap::new(),
            bytes: 0,
        };
        make_folders(&shelf.generation)?;
        let ended = ended_files(&shelf.tmp());
        let mut nameless = 0;
        for folder in fs::read_dir(shelf.objects_dir())?.flatten() {
            nameless += read_folder(&folder.path(), &ended, &mut shelf);
        }
        clear(&shelf.tmp());
        if nameless > 0 {
            tracing::warn!(bucket = name, files = nameless, folder = %shelf.objects_dir().display(), "files have no description (.json) beside them, so Havn does not know which objects they are; they are left out and kept");
        }
        tracing::debug!(bucket = name, objects = shelf.objects.len(), "bucket read");
        remove_emptied(&dir, Some(&shelf.generation));
        Ok(Self {
            dir,
            shelf: Mutex::new(shelf),
        })
    }

    pub(crate) fn shelf(&self) -> MutexGuard<'_, Shelf> {
        lock(&self.shelf)
    }

    /// When the bucket's folder was made, as far as the file system says.
    pub(crate) fn created(&self) -> Option<std::time::SystemTime> {
        let meta = fs::metadata(&self.dir).ok()?;
        meta.created().or_else(|_| meta.modified()).ok()
    }

    pub(crate) fn usage(&self) -> Usage {
        let shelf = self.shelf();
        Usage {
            objects: shelf.objects.len() as u64,
            bytes: shelf.bytes,
        }
    }

    /// The description of `key` and the file that holds its bytes.
    pub(crate) fn get(&self, key: &str) -> Result<(Object, PathBuf)> {
        let shelf = self.shelf();
        let object = shelf.objects.get(key).ok_or(Error::NoSuchKey)?;
        Ok((object.clone(), shelf.data_of(object)))
    }

    fn hold(&self, key: &str, file: &Path) -> Result<Option<Object>> {
        remove_quietly(file);
        loop {
            let (object, data) = match self.get(key) {
                Err(Error::NoSuchKey) => return Ok(None),
                found => found?,
            };
            let Err(error) = second_name(&data, file) else {
                return Ok(Some(object));
            };
            // Another object may have taken its place in between.
            let still = |(now, _): &(Object, PathBuf)| now.data == object.data;
            if self.get(key).is_ok_and(|found| still(&found)) {
                return Err(error.into());
            }
            remove_quietly(file);
        }
    }

    pub(crate) fn list(&self, ask: &Ask<'_>) -> Page {
        list::page(&self.shelf().objects, ask)
    }

    /// A new file to receive an upload into, in the generation in use.
    pub(crate) fn receiving(&self) -> PathBuf {
        self.shelf()
            .tmp()
            .join(uuid::Uuid::new_v4().simple().to_string())
    }

    /// Makes the bytes received into `received` the object `object.key`,
    /// replacing what was there, unless that is not as `condition` asks or
    /// takes the bucket past `limit`. Plain file work: run it off the async
    /// threads.
    pub(crate) fn commit(
        &self,
        received: &Path,
        mut object: Object,
        limit: Option<u64>,
        condition: &Condition,
    ) -> Result<Object> {
        let hash = key_hash(&object.key);
        object.data = format!("{hash}.{}", uuid::Uuid::new_v4().simple());
        self.describe_and_place(received, &object, limit, condition)?;
        Ok(object)
    }

    /// Makes `received` the object `object` as it was written once, under
    /// the name its bytes had then. A limit set since does not count.
    fn put_back(&self, received: &Path, object: &Object) -> Result<()> {
        let checked = if is_file_of(&object.data, &object.key) {
            check_received(received, object)
        } else {
            Err(Error::BadRequest(format!(
                "{} does not name a file of its key",
                object.data
            )))
        };
        if checked.is_err() {
            remove_quietly(received);
            return checked;
        }
        self.describe_and_place(received, object, None, &Condition::default())
    }

    /// Writes the description of `object` and puts it in place with the
    /// bytes in `received`. On a failure both are removed.
    fn describe_and_place(
        &self,
        received: &Path,
        object: &Object,
        limit: Option<u64>,
        condition: &Condition,
    ) -> Result<()> {
        // Synced to disk before the bucket is locked: on a slow disk that
        // would hold up everyone who reads from it.
        let description = received.with_extension("json");
        let placed = object::write(&description, object)
            .map_err(Error::from)
            .and_then(|()| self.place(received, &description, object, limit, condition));
        if placed.is_err() {
            remove_quietly(received);
            remove_quietly(&description);
        }
        placed
    }

    /// The part under the lock: the checks, and the two files moved to where
    /// they belong, the description last.
    fn place(
        &self,
        received: &Path,
        description: &Path,
        object: &Object,
        limit: Option<u64>,
        condition: &Condition,
    ) -> Result<()> {
        let mut shelf = self.shelf();
        if !received.starts_with(&shelf.generation) {
            return Err(io::Error::other(
                "the bucket was emptied or deleted while the upload came in",
            )
            .into());
        }
        let held = shelf.objects.get(&object.key);
        condition.check(held)?;
        let old = held.map_or(0, |held| held.size);
        let after = shelf.bytes - old + object.size;
        if let Some(limit) = limit
            && after > limit
            && object.size > old
        {
            return Err(Error::Full(limit));
        }
        let hash = key_hash(&object.key);
        let folder = shelf.folder_of(&hash);
        fs::create_dir_all(&folder)?;
        let data = folder.join(&object.data);
        fs::rename(received, &data)?;
        if let Err(error) = fs::rename(description, folder.join(format!("{hash}.json"))) {
            remove_quietly(&data);
            return Err(error.into());
        }
        let replaced = shelf.objects.insert(object.key.clone(), object.clone());
        shelf.bytes = after;
        if let Some(replaced) = replaced
            && replaced.data != object.data
        {
            remove_quietly(&folder.join(replaced.data));
        }
        Ok(())
    }

    /// Deletes `key`. Deleting what is not there is no error, as in S3.
    pub(crate) fn delete(&self, key: &str) -> Result<()> {
        self.delete_if(key, |_| true).map(drop)
    }

    /// Deletes the objects written before the millisecond `before`, each on
    /// its own, so that requests get their turn in between.
    fn expire(&self, before: u64) -> Result<u64> {
        let is_old = |object: &Object| object.modified < before;
        let shelf = self.shelf();
        let objects = shelf.objects.values();
        let old: Vec<String> = objects
            .filter(|object| is_old(object))
            .map(|object| object.key.clone())
            .collect();
        drop(shelf);
        let mut gone = 0;
        for key in old {
            gone += u64::from(self.delete_if(&key, is_old)?);
        }
        Ok(gone)
    }

    /// Deletes `key` if what it holds is `wanted`, and says whether it did.
    fn delete_if(&self, key: &str, wanted: impl Fn(&Object) -> bool) -> Result<bool> {
        let mut shelf = self.shelf();
        let Some(object) = shelf.objects.get(key).filter(|object| wanted(object)) else {
            return Ok(false);
        };
        let hash = key_hash(key);
        let folder = shelf.folder_of(&hash);
        // The description stays until the bytes are gone: if that is cut
        // off, the next start knows them by it.
        let description = shelf.tmp().join(format!("{}.json", new_id()));
        fs::rename(folder.join(format!("{hash}.json")), &description)?;
        let data = folder.join(&object.data);
        let size = object.size;
        shelf.objects.remove(key);
        shelf.bytes -= size;
        if remove_quietly(&data) {
            remove_quietly(&description);
        }
        Ok(true)
    }

    /// Starts a new generation and removes the old one in the background.
    fn empty(&self) -> Result<u64> {
        let mut shelf = self.shelf();
        let id = new_id();
        let fresh = self.dir.join(&id);
        let retired = retire(std::slice::from_ref(&shelf.generation), || {
            start_generation(&self.dir, &id)
        });
        if let Err(error) = retired {
            remove_folder(&fresh);
            return Err(error.into());
        }
        shelf.generation = fresh;
        let objects = shelf.objects.len() as u64;
        shelf.objects.clear();
        shelf.bytes = 0;
        remove_emptied(&self.dir, Some(&shelf.generation));
        Ok(objects)
    }

    /// Deletes the bucket, which must hold no objects, by removing its
    /// marker. Its folder is left to the next sweep: Windows neither moves
    /// nor removes a folder while anyone has something in it open, be it an
    /// upload or the removal of what the bucket held.
    fn end(&self) -> Result<()> {
        let mut shelf = self.shelf();
        if !shelf.objects.is_empty() {
            return Err(Error::NotEmpty);
        }
        let held = generations(&self.dir)?;
        let held: Vec<PathBuf> = held.iter().map(|id| self.dir.join(id)).collect();
        retire(&held, || fs::remove_file(self.dir.join(GENERATION_FILE)))?;
        // A generation nobody makes: uploads still coming in are refused.
        shelf.generation = self.dir.join(new_id());
        remove_emptied(&self.dir, None);
        Ok(())
    }

    /// Removes uploads untouched for `stale_after`, begun or being received.
    fn sweep(&self, stale_after: std::time::Duration) {
        let (uploads, tmp) = {
            let shelf = self.shelf();
            (shelf.uploads(), shelf.tmp())
        };
        for folder in [uploads, tmp] {
            let Ok(entries) = fs::read_dir(&folder) else {
                continue;
            };
            for entry in entries.flatten() {
                let untouched = entry
                    .metadata()
                    .and_then(|meta| meta.modified())
                    .ok()
                    .and_then(|modified| modified.elapsed().ok())
                    .is_some_and(|age| age > stale_after);
                if untouched {
                    let path = entry.path();
                    if path.is_dir() {
                        remove_folder(&path);
                    } else if !is_description(&path) {
                        // The next start needs the description of an object
                        // whose bytes could not be removed.
                        remove_quietly(&path);
                    }
                }
            }
        }
    }
}

/// Reads the descriptions in one folder of a shelf into it, and removes the
/// files that are known to be no object's any more: those that were replaced,
/// and those of `ended`. Returns how many others have no description. They
/// stay, as do the bytes beside a description that cannot be used: they may
/// be all that is left of an object.
fn read_folder(folder: &Path, ended: &HashSet<String>, shelf: &mut Shelf) -> usize {
    let Ok(entries) = fs::read_dir(folder) else {
        return 0;
    };
    // By the hash of the key: the file its description names, if that is good.
    let mut described: HashMap<String, Option<String>> = HashMap::new();
    let mut files = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(hash) = name.strip_suffix(".json") {
            match object::read(&path) {
                Ok(object)
                    if key_hash(&object.key) == hash && folder.join(&object.data).is_file() =>
                {
                    described.insert(hash.to_owned(), Some(object.data.clone()));
                    shelf.bytes += object.size;
                    shelf.objects.insert(object.key.clone(), object);
                }
                Ok(_) | Err(_) => {
                    described.insert(hash.to_owned(), None);
                    tracing::warn!(path = %path.display(), "an object's description does not hold together; the object is left out and its files are kept");
                }
            }
        } else {
            files.push((name, path));
        }
    }
    let mut nameless = 0;
    for (name, path) in files {
        let hash = name.split('.').next().unwrap_or_default();
        let is_over = match described.get(hash) {
            Some(Some(data)) => *data != name,
            Some(None) => false,
            None => {
                let is_over = ended.contains(&name);
                nameless += usize::from(!is_over);
                is_over
            }
        };
        if is_over {
            remove_quietly(&path);
        }
    }
    nameless
}

/// The files of objects whose description is in `tmp`: it was moved there
/// when the object was deleted, or never left it because the upload was cut
/// off.
fn ended_files(tmp: &Path) -> HashSet<String> {
    let entries = fs::read_dir(tmp).into_iter().flatten().flatten();
    entries
        .map(|entry| entry.path())
        .filter(|path| is_description(path))
        .filter_map(|path| Some(object::read(&path).ok()?.data))
        .collect()
}

fn is_description(path: &Path) -> bool {
    path.extension().is_some_and(|kind| kind == "json")
}

/// The folders of buckets in the store at `root`, each with the bucket's name.
fn bucket_folders(root: &Path) -> io::Result<Vec<(String, PathBuf)>> {
    let entries = fs::read_dir(root.join("buckets"))?.flatten();
    Ok(entries
        .filter_map(|entry| {
            let file_name = entry.file_name();
            let name = file_name.to_str()?.strip_prefix(BUCKET_PREFIX)?;
            let is_bucket = bucket_name_is_valid(name) && entry.path().is_dir();
            is_bucket.then(|| (name.to_owned(), entry.path()))
        })
        .collect())
}

/// Whether the bucket in `dir` was deleted, or never made: there is neither
/// its marker nor a generation that was not emptied. One that only cannot be
/// looked at now is there.
fn was_deleted(dir: &Path) -> bool {
    matches!(dir.join(GENERATION_FILE).try_exists(), Ok(false))
        && generations(dir).is_ok_and(|held| held.is_empty())
}

/// The generations in `dir`, less those that were emptied.
fn generations(dir: &Path) -> io::Result<Vec<String>> {
    let entries = match fs::read_dir(dir) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        entries => entries?,
    };
    let mut held = Vec::new();
    for entry in entries {
        let path = entry?.path();
        let id = path.file_name().and_then(|name| name.to_str());
        if let Some(id) = id.filter(|id| is_generation(id))
            && path.is_dir()
            && !emptied_note(&path).try_exists()?
        {
            held.push(id.to_owned());
        }
    }
    Ok(held)
}

/// The file that says that `generation` was emptied. It is beside the folder
/// and not in it, so that it is there until the last of the objects went.
fn emptied_note(generation: &Path) -> PathBuf {
    generation.with_extension(EMPTIED)
}

fn is_generation(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Whether `name` is one this store gives the bytes of `key`.
fn is_file_of(name: &str, key: &str) -> bool {
    let id = name
        .strip_prefix(&key_hash(key))
        .and_then(|rest| rest.strip_prefix('.'));
    id.is_some_and(is_generation)
}

/// Gives the bytes of `data` the second name `file`, which must be free.
/// That takes no space and no time; where the disk has no such thing they
/// are copied.
fn second_name(data: &Path, file: &Path) -> io::Result<()> {
    fs::hard_link(data, file).or_else(|_| {
        let mut from = fs::File::open(data)?;
        let mut to = fs::File::create_new(file)?;
        io::copy(&mut from, &mut to).map(drop)
    })
}

/// Checks that `received` holds the bytes `object` had, and waits until they
/// are on disk. The ETag of an object is the MD5 of its bytes, unless it
/// was sent in parts.
fn check_received(received: &Path, object: &Object) -> Result<()> {
    let mut file = fs::File::options().read(true).write(true).open(received)?;
    file.sync_all()?;
    let size = file.metadata()?.len();
    if size != object.size {
        let bytes = object.size;
        return Err(Error::Body(format!("it is {size} bytes, not {bytes}")));
    }
    let is_md5 = object.etag.len() == 32 && !object.etag.contains('-');
    if is_md5 && md5_of(&mut file)? != object.etag {
        return Err(Error::Body("its bytes are not those it had".to_owned()));
    }
    Ok(())
}

fn md5_of(file: &mut fs::File) -> io::Result<String> {
    let mut md5 = Md5::new();
    let mut piece = vec![0; 256 * 1024];
    loop {
        match file.read(&mut piece)? {
            0 => return Ok(hex(&md5.finalize())),
            read => md5.update(&piece[..read]),
        }
    }
}

/// The id of a new generation.
fn new_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// Makes generation `id` the one in use of the bucket in `dir`. Naming it
/// in the marker comes last: if anything fails, the one before still counts.
fn start_generation(dir: &Path, id: &str) -> io::Result<()> {
    make_folders(&dir.join(id))?;
    let partial = partial_marker(dir);
    let mut file = fs::File::create(&partial)?;
    file.write_all(id.as_bytes())?;
    // Moved into place unsynced, it could be empty after a power cut.
    file.sync_all()?;
    drop(file);
    fs::rename(&partial, dir.join(GENERATION_FILE))?;
    // The new marker counts by now, so this is no reason to say it failed.
    #[cfg(unix)]
    if let Err(error) = fs::File::open(dir).and_then(|dir| dir.sync_all()) {
        tracing::warn!(path = %dir.display(), %error, "could not make sure a bucket's folder is on disk");
    }
    Ok(())
}

/// Where the marker of the bucket in `dir` is written before it counts.
fn partial_marker(dir: &Path) -> PathBuf {
    dir.join(format!("{GENERATION_FILE}.partial"))
}

/// Notes that `generations` were emptied, and makes the `change` of the
/// marker that takes them out of use. The notes come first: without one,
/// nobody could tell after a crash that the objects are to go. While the
/// marker names a generation, its note does not count.
fn retire(generations: &[PathBuf], change: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    let notes: Vec<PathBuf> = generations.iter().map(|one| emptied_note(one)).collect();
    let noted = notes.iter().try_for_each(|note| fs::write(note, ""));
    let retired = noted.and_then(|()| change());
    if retired.is_err() {
        for note in &notes {
            remove_quietly(note);
        }
    }
    retired
}

/// Makes the folders of `generation` that are not there.
fn make_folders(generation: &Path) -> io::Result<()> {
    for part in ["objects", "uploads", "tmp"] {
        fs::create_dir_all(generation.join(part))?;
    }
    Ok(())
}

/// Removes, in the background, the generations in `dir` that were emptied,
/// but never the one `in_use`. The note goes last.
fn remove_emptied(dir: &Path, in_use: Option<&Path>) {
    let entries = fs::read_dir(dir).into_iter().flatten().flatten();
    let old: Vec<PathBuf> = entries
        .filter_map(|entry| {
            let name = entry.file_name();
            let id = name.to_str()?.strip_suffix(EMPTIED)?.strip_suffix('.')?;
            is_generation(id).then(|| dir.join(id))
        })
        .filter(|generation| Some(generation.as_path()) != in_use)
        .collect();
    if old.is_empty() {
        return;
    }
    std::thread::spawn(move || {
        for generation in old {
            remove_folder(&generation);
            if matches!(generation.try_exists(), Ok(false)) {
                remove_quietly(&emptied_note(&generation));
            }
        }
    });
}

/// Removes everything inside `dir`, keeping `dir`.
fn clear(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        remove_quietly(&entry.path());
    }
}

fn remove_folder(path: &Path) {
    if let Err(error) = fs::remove_dir_all(path)
        && error.kind() != io::ErrorKind::NotFound
    {
        tracing::warn!(path = %path.display(), %error, "could not remove a folder of the object store; it is tried again later");
    }
}

/// Removes a file Havn no longer needs, and says whether it is gone. One that
/// cannot be removed now (it is open, on Windows) is left for the next sweep
/// or start.
pub(crate) fn remove_quietly(path: &Path) -> bool {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            tracing::debug!(path = %path.display(), %error, "could not remove a file of the object store");
            false
        }
        _ => true,
    }
}

/// A poisoned lock still holds consistent data: every change under one is
/// made whole before the in-memory list is touched.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use havn_types::storage::Headers;

    use super::*;

    /// The object `key` that holds "hello".
    fn hello(key: &str) -> Object {
        Object {
            key: key.to_owned(),
            data: String::new(),
            size: 5,
            etag: "5d41402abc4b2a76b9719d911017c592".to_owned(),
            content_type: None,
            headers: Headers::default(),
            modified: 0,
            metadata: BTreeMap::new(),
        }
    }

    /// Puts "hello" in `bucket` under `key` and returns the file it is in.
    fn put(bucket: &Bucket, key: &str) -> PathBuf {
        let received = bucket.receiving();
        fs::write(&received, "hello").unwrap();
        let put = bucket.commit(&received, hello(key), None, &Condition::default());
        bucket.shelf().data_of(&put.unwrap())
    }

    /// Finishes an upload begun into `received`, which must be refused.
    fn finish_too_late(bucket: &Bucket, received: &Path) {
        let refused = bucket.commit(received, hello("a.txt"), None, &Condition::default());
        assert!(matches!(refused, Err(Error::Io(_))), "{refused:?}");
        assert_eq!(bucket.usage().objects, 0);
    }

    #[test]
    fn an_upload_that_came_in_while_its_bucket_was_emptied_or_deleted_is_refused() {
        let root =
            std::env::temp_dir().join(format!("havn-store-{}", uuid::Uuid::new_v4().simple()));
        let store = Store::open(&root, 1).unwrap();
        store.create("media").unwrap();
        let bucket = store.bucket("media").unwrap();

        let received = bucket.receiving();
        fs::write(&received, "hello").unwrap();
        store.empty("media").unwrap();
        finish_too_late(&bucket, &received);

        let received = bucket.receiving();
        fs::write(&received, "hello").unwrap();
        store.delete("media").unwrap();
        finish_too_late(&bucket, &received);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_damaged_marker_costs_its_bucket_alone_and_no_object() {
        let root = std::env::temp_dir().join(format!("havn-store-{}", new_id()));
        let store = Store::open(&root, 1).unwrap();
        store.create("media").unwrap();
        store.create("exports").unwrap();
        let bucket = store.bucket("media").unwrap();
        let data = put(&bucket, "a.txt");
        let marker = bucket.dir.join(GENERATION_FILE);
        let id = fs::read_to_string(&marker).unwrap();
        drop((bucket, store));

        fs::write(&marker, "").unwrap();
        let store = Store::open(&root, 1).unwrap();
        assert!(store.bucket("exports").is_ok());
        assert!(matches!(store.bucket("media"), Err(Error::LeftOut)));
        // Nothing takes it for a new or a deleted bucket.
        let why = store.create("media").unwrap_err().to_string();
        assert!(why.contains(&marker.display().to_string()), "{why}");
        assert!(matches!(store.empty("media"), Err(Error::LeftOut)));
        assert!(matches!(store.delete("media"), Err(Error::LeftOut)));
        store.sweep(std::time::Duration::ZERO);
        assert_eq!(fs::read_to_string(&marker).unwrap(), "");
        assert_eq!(fs::read_to_string(&data).unwrap(), "hello");

        fs::write(&marker, id).unwrap();
        let store = Store::open(&root, 1).unwrap();
        assert_eq!(store.usage()["media"].objects, 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_generation_that_cannot_be_made_leaves_the_one_in_use() {
        let root = std::env::temp_dir().join(format!("havn-store-{}", new_id()));
        let store = Store::open(&root, 1).unwrap();
        store.create("media").unwrap();
        let bucket = store.bucket("media").unwrap();
        put(&bucket, "a.txt");

        // A file where the folder must go stands in for a full disk.
        let id = new_id();
        fs::write(bucket.dir.join(&id), "").unwrap();
        assert!(start_generation(&bucket.dir, &id).is_err());
        drop((bucket, store));
        let store = Store::open(&root, 1).unwrap();
        assert_eq!(store.usage()["media"].objects, 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn the_bytes_beside_a_damaged_description_are_kept() {
        let root = std::env::temp_dir().join(format!("havn-store-{}", new_id()));
        let store = Store::open(&root, 1).unwrap();
        store.create("media").unwrap();
        let bucket = store.bucket("media").unwrap();
        let data = put(&bucket, "a.txt");
        let good = fs::read(data.with_extension("json")).unwrap();
        fs::write(data.with_extension("json"), "{").unwrap();
        drop((bucket, store));

        let store = Store::open(&root, 1).unwrap();
        assert_eq!(store.usage()["media"].objects, 0);
        assert_eq!(fs::read_to_string(&data).unwrap(), "hello");

        fs::write(data.with_extension("json"), good).unwrap();
        let store = Store::open(&root, 1).unwrap();
        assert_eq!(store.usage()["media"].objects, 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn bytes_whose_description_is_missing_stay_and_those_of_a_deleted_object_go() {
        let root = std::env::temp_dir().join(format!("havn-store-{}", new_id()));
        let store = Store::open(&root, 1).unwrap();
        store.create("media").unwrap();
        let bucket = store.bucket("media").unwrap();
        let tmp = bucket.shelf().tmp();
        let restored_in_part = put(&bucket, "a.txt");
        let description = fs::read(restored_in_part.with_extension("json")).unwrap();
        fs::remove_file(restored_in_part.with_extension("json")).unwrap();
        // Deleted, or uploaded, and cut off half way through.
        let ended = put(&bucket, "b.txt");
        fs::rename(ended.with_extension("json"), tmp.join("cut-off.json")).unwrap();
        // Written over, and the bytes of before could not be removed.
        let replaced = put(&bucket, "c.txt");
        put(&bucket, "c.txt");
        fs::write(&replaced, "hello").unwrap();
        store.sweep(std::time::Duration::ZERO);
        drop((bucket, store));

        let store = Store::open(&root, 1).unwrap();
        assert!(!ended.exists() && !replaced.exists());
        assert_eq!(store.usage()["media"].objects, 1);
        assert_eq!(fs::read_to_string(&restored_in_part).unwrap(), "hello");
        assert_eq!(fs::read_dir(tmp).unwrap().count(), 0);

        fs::write(restored_in_part.with_extension("json"), description).unwrap();
        let store = Store::open(&root, 1).unwrap();
        assert_eq!(store.usage()["media"].objects, 2);
        // Deleting leaves neither the bytes nor a description behind.
        let bucket = store.bucket("media").unwrap();
        bucket.delete("a.txt").unwrap();
        assert!(!restored_in_part.exists());
        assert_eq!(fs::read_dir(bucket.shelf().tmp()).unwrap().count(), 0);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_bucket_that_havn_does_not_know_is_told_apart() {
        let root =
            std::env::temp_dir().join(format!("havn-store-{}", uuid::Uuid::new_v4().simple()));
        let store = Store::open(&root, 1).unwrap();
        store.create("media").unwrap();
        store.create("old-photos").unwrap();
        let known = [BucketRule {
            name: "media".to_owned(),
            public: false,
            limit: None,
        }];
        assert_eq!(store.unknown(&known), [store.dir_of("old-photos")]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_bucket_without_its_marker_has_its_objects_all_the_same() {
        let root = std::env::temp_dir().join(format!("havn-store-{}", new_id()));
        let store = Store::open(&root, 1).unwrap();
        store.create("media").unwrap();
        let bucket = store.bucket("media").unwrap();
        let data = put(&bucket, "a.txt");
        let marker = bucket.dir.join(GENERATION_FILE);
        let id = fs::read_to_string(&marker).unwrap();
        drop((bucket, store));

        // It is missing, or of a day when the bucket had other folders.
        for missing in [None, Some(new_id())] {
            fs::remove_file(&marker).unwrap();
            if let Some(other) = missing {
                fs::write(&marker, other).unwrap();
            }
            let store = Store::open(&root, 1).unwrap();
            store.create("media").unwrap();
            store.sweep(std::time::Duration::ZERO);
            assert_eq!(store.usage()["media"].objects, 1);
            assert_eq!(fs::read_to_string(&marker).unwrap(), id);
            assert_eq!(fs::read_to_string(&data).unwrap(), "hello");
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn folders_nobody_emptied_stay_and_havn_does_not_guess_between_them() {
        let root = std::env::temp_dir().join(format!("havn-store-{}", new_id()));
        let store = Store::open(&root, 1).unwrap();
        store.create("media").unwrap();
        let bucket = store.bucket("media").unwrap();
        put(&bucket, "a.txt");
        let marker = bucket.dir.join(GENERATION_FILE);
        let id = fs::read_to_string(&marker).unwrap();
        // A backup of another day was put over the folder.
        let other = bucket.dir.join(new_id());
        make_folders(&other).unwrap();
        drop((bucket, store));

        let store = Store::open(&root, 1).unwrap();
        store.sweep(std::time::Duration::ZERO);
        assert_eq!(store.usage()["media"].objects, 1);
        assert!(other.exists());
        drop(store);

        fs::remove_file(&marker).unwrap();
        let store = Store::open(&root, 1).unwrap();
        let why = store.create("media").unwrap_err().to_string();
        assert!(why.contains("several"), "{why}");
        assert!(matches!(store.delete("media"), Err(Error::LeftOut)));
        store.sweep(std::time::Duration::ZERO);
        assert!(other.exists());

        fs::write(&marker, id).unwrap();
        let store = Store::open(&root, 1).unwrap();
        assert_eq!(store.usage()["media"].objects, 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn an_emptying_that_was_cut_off_is_finished_once_it_counted_and_not_before() {
        let root = std::env::temp_dir().join(format!("havn-store-{}", new_id()));
        let store = Store::open(&root, 1).unwrap();
        store.create("media").unwrap();
        let bucket = store.bucket("media").unwrap();
        put(&bucket, "a.txt");
        let (dir, old) = (bucket.dir.clone(), bucket.shelf().generation.clone());
        drop((bucket, store));

        fs::write(emptied_note(&old), "").unwrap();
        let store = Store::open(&root, 1).unwrap();
        assert_eq!(store.usage()["media"].objects, 1);
        assert!(!emptied_note(&old).exists());
        drop(store);

        fs::write(emptied_note(&old), "").unwrap();
        start_generation(&dir, &new_id()).unwrap();
        let store = Store::open(&root, 1).unwrap();
        assert_eq!(store.usage()["media"].objects, 0);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while old.exists() || emptied_note(&old).exists() {
            assert!(std::time::Instant::now() < deadline, "it stays");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn what_was_written_before_a_moment_goes_and_nothing_else() {
        let root = std::env::temp_dir().join(format!("havn-store-{}", new_id()));
        let store = Store::open(&root, 1).unwrap();
        store.create("media").unwrap();
        let bucket = store.bucket("media").unwrap();
        put(&bucket, "old.txt");
        let written = store.objects("media").unwrap()[0].modified;
        assert_eq!(store.expire("media", written).unwrap(), 0, "not before");
        assert_eq!(store.expire("media", written + 1).unwrap(), 1);
        let usage = store.usage()["media"];
        assert_eq!((usage.objects, usage.bytes), (0, 0));
        assert!(matches!(
            store.expire("gone", written),
            Err(Error::NoSuchBucket)
        ));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn an_object_is_put_back_as_it_was_and_only_whole() {
        let root = std::env::temp_dir().join(format!("havn-store-{}", new_id()));
        let store = Store::open(&root, 1).unwrap();
        store.create("media").unwrap();
        let bucket = store.bucket("media").unwrap();
        put(&bucket, "a.txt");
        let was = store.objects("media").unwrap()[0].clone();
        let received = |bytes: &str| {
            let file = store.receiving("media").unwrap();
            fs::write(&file, bytes).unwrap();
            file
        };
        store.empty("media").unwrap();

        for damaged in ["hel", "hallo"] {
            let damaged = received(damaged);
            assert!(store.put_back("media", &damaged, &was).is_err());
            assert!(!damaged.exists());
        }
        // Nobody kept what the ETag of an object sent in parts is made of.
        let in_parts = Object {
            etag: "5d41402abc4b2a76b9719d911017c592-2".to_owned(),
            ..was.clone()
        };
        store
            .put_back("media", &received("hello"), &in_parts)
            .unwrap();
        store.empty("media").unwrap();
        // A description that did not come from this store names no file.
        let forged = Object {
            data: format!("../{}", was.data),
            ..was.clone()
        };
        assert!(
            store
                .put_back("media", &received("hello"), &forged)
                .is_err()
        );
        assert_eq!(store.usage()["media"].objects, 0);

        // Also when it is there already, and after a restart.
        for _ in 0..2 {
            store.put_back("media", &received("hello"), &was).unwrap();
            assert_eq!(store.objects("media").unwrap(), std::slice::from_ref(&was));
        }
        drop((bucket, store));
        let store = Store::open(&root, 1).unwrap();
        assert_eq!(store.objects("media").unwrap(), std::slice::from_ref(&was));
        let (_, file) = store.bucket("media").unwrap().get("a.txt").unwrap();
        assert_eq!(fs::read_to_string(file).unwrap(), "hello");
        assert_eq!(store.usage()["media"].bytes, 5);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn bytes_that_are_held_stay_when_the_object_is_replaced_or_deleted() {
        let root = std::env::temp_dir().join(format!("havn-store-{}", new_id()));
        let store = Store::open(&root, 1).unwrap();
        store.create("media").unwrap();
        let bucket = store.bucket("media").unwrap();
        put(&bucket, "a.txt");
        let was = store.objects("media").unwrap()[0].clone();

        let held = root.join("held");
        assert_eq!(store.hold("media", "a.txt", &held).unwrap(), Some(was));
        // Held again over what was held before, which must not touch it.
        assert!(store.hold("media", "a.txt", &held).unwrap().is_some());
        put(&bucket, "a.txt");
        bucket.delete("a.txt").unwrap();
        assert_eq!(fs::read_to_string(&held).unwrap(), "hello");

        assert_eq!(store.hold("media", "a.txt", &held).unwrap(), None);
        assert!(!held.exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn bytes_that_are_missing_are_an_error_and_not_waited_for() {
        let root = std::env::temp_dir().join(format!("havn-store-{}", new_id()));
        let store = Store::open(&root, 1).unwrap();
        store.create("media").unwrap();
        let data = put(&store.bucket("media").unwrap(), "a.txt");
        fs::remove_file(data).unwrap();
        assert!(store.hold("media", "a.txt", &root.join("held")).is_err());
        let _ = fs::remove_dir_all(&root);
    }
}

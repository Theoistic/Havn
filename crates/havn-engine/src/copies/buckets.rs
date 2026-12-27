//! Buckets at the target, copied every night and by hand, and put back from
//! there.
//!
//! ```text
//! buckets/<bucket>/objects/<file>        the bytes of every object
//! buckets/<bucket>/copies/<moment>.json  what the bucket held then
//! buckets/<bucket>/gone.json             since when a file is not in the bucket
//! ```
//!
//! The object store gives every write of an object a file of its own, so a
//! file that is there already is never sent again: a night's copy is the new
//! objects and one list. Lists are kept for fourteen days, and files as long
//! after the first night that missed them, so a list never names a file that
//! went.
//!
//! A bucket is in use while it is copied. Each object is sent as it is when
//! its turn comes, and its bytes are held until they are there: one that is
//! written over meanwhile is in the copy all the same, as it was a moment
//! before.
//!
//! A copy counts once its list is there. That what is no longer kept cannot
//! be deleted, as with a key that may not, is said on its own.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures_util::{Stream, StreamExt, stream};
use havn_types::Timestamp;
use havn_types::storage::Object;
use havn_ui_contract::data::databases::{Finished, KEEP_DAYS};
use havn_ui_contract::data::storage::{Bucket, Kept};
use havn_ui_contract::data::{Outcome, Receipt};

use super::{AGAIN, Came, failing, hand_out};
use crate::blocking;
use crate::remote::{Elsewhere, Files, Passing, clear_unfinished, from_utc_stamp, utc_stamp};
use crate::storage::{ObjectStore, bucket_mut, store};
use crate::world::World;

/// How long a copy is kept, and what a deleted or changed object was.
const KEPT_FOR: Duration = Duration::from_secs(KEEP_DAYS * 86_400);
/// How many objects are on their way at once: many are small, and each
/// waits for an answer.
const AT_ONCE: usize = 8;
/// After this many objects failed, the rest are not tried.
const ENOUGH: usize = 10;
/// The folders a bucket has at the target. Lists first: deleted in this
/// order, none ever names a file that went.
const FOLDERS: [&str; 3] = ["copies", "objects", ""];

/// What is kept in memory only: a restart begins anything cut off again.
#[derive(Clone, Debug, Default)]
pub(super) struct Keep {
    /// A bucket is being copied or forgotten.
    busy: bool,
    /// The buckets being put back.
    putting_back: BTreeSet<String>,
    /// When each bucket is tried again after a failure.
    not_before: BTreeMap<String, Timestamp>,
}

impl Keep {
    pub(super) fn try_now(&mut self) {
        self.not_before.clear();
    }
}

/// What is to be done with one bucket.
#[derive(Clone, Debug)]
pub(super) struct Errand {
    bucket: String,
    work: Work,
    /// Where files on their way are for a moment.
    data_dir: PathBuf,
    now: Timestamp,
}

#[derive(Clone, Debug)]
enum Work {
    Copy(Arc<dyn ObjectStore>),
    PutBack(Arc<dyn ObjectStore>, Timestamp),
    /// Deletes everything there of a bucket that is gone or not copied any
    /// more.
    Forget,
}

/// A bucket that was copied.
#[derive(Clone, Debug)]
pub(super) struct Copied {
    /// The moments it can be put back to now, newest first.
    copies: Vec<Timestamp>,
    /// Whether something that is no longer kept was deleted, or why it could
    /// not be.
    tidied: Result<bool, String>,
}

// ---- at the target ----

impl Errand {
    pub(super) async fn run(self, files: &dyn Files) -> Result<Came, String> {
        if !matches!(self.work, Work::PutBack(..)) {
            let folders = FOLDERS.map(|folder| format!("{}/", self.there(folder)));
            clear_unfinished(files, &folders).await;
        }
        match &self.work {
            Work::Copy(store) => self.copy(files, store).await.map(Came::Copied),
            Work::PutBack(store, to) => self.put_back(files, store, *to).await.map(Came::PutBack),
            Work::Forget => self.forget(files).await.map(|()| Came::Done),
        }
    }

    /// The name of `file` of this bucket at the target, or with `""` of the
    /// folder of them all.
    fn there(&self, file: &str) -> String {
        there(&self.bucket, file)
    }

    fn list_there(&self, at: Timestamp) -> String {
        self.there(&format!("copies/{}.json", utc_stamp(at)))
    }

    async fn names_in(&self, files: &dyn Files, folder: &str) -> Result<Vec<String>, String> {
        let stored = files.list(&self.there(folder)).await?;
        Ok(stored.into_iter().map(|file| file.name).collect())
    }

    async fn holds(&self, store: &Arc<dyn ObjectStore>) -> Result<Vec<Object>, String> {
        let (store, bucket) = (Arc::clone(store), self.bucket.clone());
        blocking(move || store.objects(&bucket)).await
    }

    fn passing(&self, what: &str) -> Result<Passing, String> {
        Passing::new(&self.data_dir, &format!("{what}-{}", self.bucket))
    }

    /// Sends what is not there yet and a list of all the bucket holds, and
    /// deletes what is no longer kept.
    async fn copy(
        &self,
        files: &dyn Files,
        store: &Arc<dyn ObjectStore>,
    ) -> Result<Copied, String> {
        let there: BTreeSet<String> = self.names_in(files, "objects").await?.into_iter().collect();
        let passing = self.passing("copy")?;
        let sent = stream::iter(self.holds(store).await?)
            .map(|object| self.send(files, store, &there, &passing, object))
            .buffered(AT_ONCE);
        let (sent, failures) = gather(sent).await;
        if let Some(why) = failures.first() {
            return Err(why.clone());
        }
        let held: Vec<Object> = sent.into_iter().flatten().collect();
        let list = passing.file("list.json");
        write_json(&list, &held).await?;
        files.put(&list, &self.list_there(self.now)).await?;
        let (copies, old) = self.lists(files).await?;
        // The lists first: one that stays may name a file that would go.
        let tidied = async {
            let lists = !old.is_empty();
            self.forget_lists(files, old).await?;
            let gone = self.forget_gone(files, there, &held, &passing).await?;
            Ok(lists || gone)
        };
        let tidied = tidied.await;
        Ok(Copied { copies, tidied })
    }

    /// Sends the bytes of what the key of `object` holds now, unless they
    /// are `there`. `None`: it was deleted since it was listed.
    async fn send(
        &self,
        files: &dyn Files,
        store: &Arc<dyn ObjectStore>,
        there: &BTreeSet<String>,
        passing: &Passing,
        object: Object,
    ) -> Result<Option<Object>, String> {
        if there.contains(&object.data) {
            return Ok(Some(object));
        }
        let held = passing.file(&object.data);
        let (key, file) = (object.key, held.clone());
        let (store, bucket) = (Arc::clone(store), self.bucket.clone());
        let Some(object) = blocking(move || store.hold(&bucket, &key, &file)).await? else {
            return Ok(None);
        };
        let name = self.there(&format!("objects/{}", object.data));
        let sent = files.put(&held, &name).await;
        let _ = tokio::fs::remove_file(&held).await;
        match sent {
            Ok(()) => Ok(Some(object)),
            Err(why) => Err(format!("{}: {why}", object.key)),
        }
    }

    /// The moments of the lists that are there: of those kept, newest first,
    /// and of those kept long enough.
    async fn lists(&self, files: &dyn Files) -> Result<(Vec<Timestamp>, Vec<Timestamp>), String> {
        let lists = copies_of(files, &self.bucket).await?.into_iter();
        Ok(lists.partition(|at| at.plus(KEPT_FOR) > self.now))
    }

    async fn forget_lists(&self, files: &dyn Files, old: Vec<Timestamp>) -> Result<(), String> {
        for at in old {
            files.delete(&self.list_there(at)).await?;
        }
        Ok(())
    }

    /// Notes which of the files that were `there` the bucket no longer
    /// holds, and deletes those it has not held for long enough. Returns
    /// whether there were any.
    async fn forget_gone(
        &self,
        files: &dyn Files,
        there: BTreeSet<String>,
        held: &[Object],
        passing: &Passing,
    ) -> Result<bool, String> {
        let (name, file) = (self.there("gone.json"), passing.file("gone.json"));
        let known = self.names_in(files, "").await?;
        let before: BTreeMap<String, Timestamp> = if known.iter().any(|name| name == "gone.json") {
            files.get(&name, &file).await?;
            // One that cannot be read costs time: the days count from now.
            read_json(&file).await.unwrap_or_default()
        } else {
            BTreeMap::new()
        };
        let held: BTreeSet<&str> = held.iter().map(|object| object.data.as_str()).collect();
        let missing = there
            .into_iter()
            .filter(|file| !held.contains(file.as_str()));
        let mut gone: BTreeMap<String, Timestamp> = missing
            .map(|file| {
                let since = before.get(&file).copied().unwrap_or(self.now);
                (file, since)
            })
            .collect();
        let old: Vec<String> = gone
            .iter()
            .filter(|(_, since)| since.plus(KEPT_FOR) <= self.now)
            .map(|(file, _)| file.clone())
            .collect();
        let mut deleted = Ok(!old.is_empty());
        for file in old {
            if let Err(why) = files.delete(&self.there(&format!("objects/{file}"))).await {
                deleted = Err(why);
                break;
            }
            gone.remove(&file);
        }
        // The days of the rest count on, whatever became of these.
        if gone != before {
            write_json(&file, &gone).await?;
            files.put(&file, &name).await?;
        }
        deleted
    }

    /// Puts the objects that are not as they were at `to` back. Returns when
    /// each of them was written.
    async fn put_back(
        &self,
        files: &dyn Files,
        store: &Arc<dyn ObjectStore>,
        to: Timestamp,
    ) -> Result<Vec<Timestamp>, String> {
        let passing = self.passing("put-back")?;
        let list = passing.file("list.json");
        files.get(&self.list_there(to), &list).await?;
        let then: Vec<Object> = read_json(&list).await?;
        let holds = self.holds(store).await?;
        let now: BTreeSet<&str> = holds.iter().map(|object| object.data.as_str()).collect();
        let missing = then
            .into_iter()
            .filter(|object| !now.contains(object.data.as_str()));
        let put = stream::iter(missing)
            .map(|object| self.receive(files, store, object))
            .buffered(AT_ONCE);
        let (put, failures) = gather(put).await;
        match failures.first() {
            None => Ok(put),
            Some(why) => Err(format!(
                "{} objects are back, and {} or more could not be put back. The first: {why}",
                put.len(),
                failures.len()
            )),
        }
    }

    async fn receive(
        &self,
        files: &dyn Files,
        store: &Arc<dyn ObjectStore>,
        object: Object,
    ) -> Result<Timestamp, String> {
        let (key, written) = (object.key.clone(), object.modified_at());
        let received = store.receiving(&self.bucket)?;
        let name = self.there(&format!("objects/{}", object.data));
        let put = match files.get(&name, &received).await {
            Ok(()) => {
                let (store, bucket) = (Arc::clone(store), self.bucket.clone());
                blocking(move || store.put_back(&bucket, &received, &object)).await
            }
            Err(why) => {
                let _ = tokio::fs::remove_file(&received).await;
                Err(why)
            }
        };
        put.map(|()| Timestamp::from_system_time(written))
            .map_err(|why| format!("{key}: {why}"))
    }

    async fn forget(&self, files: &dyn Files) -> Result<(), String> {
        for folder in FOLDERS {
            for name in self.names_in(files, folder).await? {
                let file = format!("{folder}/{name}");
                let file = file.trim_start_matches('/');
                files.delete(&self.there(file)).await?;
            }
        }
        Ok(())
    }
}

/// The name of `file` of `bucket` at the target, or with `""` of the folder of
/// them all.
fn there(bucket: &str, file: &str) -> String {
    let name = format!("buckets/{bucket}/{file}");
    name.trim_end_matches('/').to_owned()
}

/// The moments of the lists of `bucket` that are there, newest first.
pub(super) async fn copies_of(files: &dyn Files, bucket: &str) -> Result<Vec<Timestamp>, String> {
    let lists = files.list(&there(bucket, "copies")).await?.into_iter();
    let mut copies: Vec<Timestamp> = lists
        .filter_map(|list| from_utc_stamp(list.name.strip_suffix(".json")?))
        .collect();
    copies.sort_by(|a, b| b.cmp(a));
    Ok(copies)
}

/// Waits for all of `works` and goes on past those that fail, unless many
/// do. Returns what came of those that worked, and why the others did not.
async fn gather<T>(works: impl Stream<Item = Result<T, String>>) -> (Vec<T>, Vec<String>) {
    let (mut done, mut failures) = (Vec::new(), Vec::new());
    let mut works = std::pin::pin!(works);
    while failures.len() < ENOUGH
        && let Some(came) = works.next().await
    {
        match came {
            Ok(came) => done.push(came),
            Err(why) => failures.push(why),
        }
    }
    (done, failures)
}

async fn write_json<T: serde::Serialize>(file: &Path, what: &T) -> Result<(), String> {
    let words = |error: &dyn std::fmt::Display| format!("cannot write {}: {error}", file.display());
    let json = serde_json::to_vec(what).map_err(|error| words(&error))?;
    let written = tokio::fs::write(file, json).await;
    written.map_err(|error| words(&error))
}

async fn read_json<T: serde::de::DeserializeOwned>(file: &Path) -> Result<T, String> {
    let words = |error: &dyn std::fmt::Display| {
        format!("the list of what the bucket held cannot be read: {error}")
    };
    let json = tokio::fs::read(file).await.map_err(|error| words(&error))?;
    serde_json::from_slice(&json).map_err(|error| words(&error))
}

// ---- what is asked for ----

pub(crate) fn set_copied(world: &mut World, name: &str, on: bool) -> Outcome {
    let target = world.data.copies_go_to().map(str::to_owned);
    bucket_mut(world, name)?.set_copied(on, target.as_deref().map_err(|why| *why))
}

pub(crate) fn copy_now(world: &mut World, name: &str) -> Outcome {
    store(world)?;
    let target = world.data.copies_go_to().map(str::to_owned);
    let bucket = bucket_mut(world, name)?;
    bucket.may_copy_now(target.as_deref().map_err(|why| *why))?;
    bucket.copying = true;
    world.copies.buckets.not_before.remove(name);
    Ok(Receipt::note(format!(
        "Copying {name}. Only what is new or changed since the last copy is sent."
    )))
}

pub(crate) fn put_back(world: &mut World, name: &str, to: Timestamp) -> Outcome {
    store(world)?;
    bucket_mut(world, name)?.begin_put_back(to)
}

/// The buckets that are copied are due.
pub(crate) fn nightly(world: &mut World) {
    let copied = world.data.databases.elsewhere().is_some() && world.setting.objects.is_some();
    for bucket in &mut world.data.storage.buckets {
        bucket.copying |= copied && bucket.copied;
    }
}

/// This Havn was restored from a backup: the copies that were due are the old
/// one's. These buckets hold nothing yet, and wait for a night of their own.
pub(crate) fn restored(world: &mut World) {
    let storage = &mut world.data.storage;
    storage.tidying_failing = None;
    for bucket in &mut storage.buckets {
        bucket.copying = false;
        bucket.copy_failing = None;
    }
}

/// The new bucket `name` can be put back from what is left of an earlier one.
pub(crate) fn made(world: &mut World, name: &str) {
    let kept = &mut world.data.storage.kept;
    let Some(at) = kept.iter().position(|kept| kept.name == name) else {
        return;
    };
    let copies = kept.remove(at).copies;
    if let Ok(bucket) = bucket_mut(world, name) {
        bucket.copies = copies;
    }
}

/// The copies of `bucket`, which was deleted, stay for a while.
pub(crate) fn deleted(world: &mut World, bucket: &Bucket) {
    // One that was not whole yet may have left files there.
    if !bucket.copies.is_empty() || bucket.copying {
        keep(world, &bucket.name, bucket.copies.clone());
    }
}

/// Without `copies` nothing can be put back, so what is there goes at once.
fn keep(world: &mut World, name: &str, copies: Vec<Timestamp>) {
    let now = world.now();
    let stays = if copies.is_empty() {
        Duration::ZERO
    } else {
        KEPT_FOR
    };
    let kept = &mut world.data.storage.kept;
    kept.retain(|kept| kept.name != name);
    kept.push(Kept {
        name: name.to_owned(),
        deleted: now,
        copies,
        until: now.plus(stays),
    });
}

// ---- one after the other ----

pub(super) fn tick(world: &mut World, place: Option<&Result<Elsewhere, String>>) {
    let asked: Vec<(String, Timestamp)> = world
        .data
        .storage
        .buckets
        .iter()
        .filter(|bucket| !world.copies.buckets.putting_back.contains(&bucket.name))
        .filter_map(|bucket| Some((bucket.name.clone(), bucket.putting_back?)))
        .collect();
    for (name, to) in asked {
        match (place, store(world)) {
            (Some(Ok(place)), Ok(store)) => {
                world.copies.buckets.putting_back.insert(name.clone());
                begin(world, place, name, Work::PutBack(store, to));
            }
            (Some(Err(why)), _) => ended(world, &name, Err(why.clone())),
            (None, _) => {
                let why = "there is no backup target any more";
                ended(world, &name, Err(why.to_owned()));
            }
            (_, Err(refusal)) => ended(world, &name, Err(refusal.message)),
        }
    }
    let Some(place) = place.filter(|_| !world.copies.buckets.busy) else {
        return;
    };
    let Some((name, work)) = next(world) else {
        return;
    };
    match place {
        Ok(place) => {
            world.copies.buckets.busy = true;
            begin(world, place, name, work);
        }
        Err(why) => failed(world, &name, &work, why.clone()),
    }
}

fn begin(world: &mut World, place: &Elsewhere, bucket: String, work: Work) {
    let data_dir = world.system.data_dir().map(Path::to_owned);
    let errand = Errand {
        bucket,
        work,
        data_dir: data_dir.unwrap_or_else(std::env::temp_dir),
        now: world.now(),
    };
    hand_out(world, place.clone(), super::Errand::Bucket(errand));
}

/// The bucket whose turn it is, and what is done with it.
fn next(world: &World) -> Option<(String, Work)> {
    if world.data.system.holds_back() {
        return None;
    }
    let now = world.now();
    let waits = &world.copies.buckets.not_before;
    let ready = |name: &str| waits.get(name).is_none_or(|at| *at <= now);
    let storage = &world.data.storage;
    let over = |copies: &[Timestamp]| {
        let last = copies.first();
        last.is_some_and(|last| last.plus(KEPT_FOR) <= now)
    };
    let deleted = storage.kept.iter().filter(|kept| kept.until <= now);
    let switched_off = storage
        .buckets
        .iter()
        .filter(|bucket| !bucket.copied && bucket.putting_back.is_none() && over(&bucket.copies));
    let mut forgotten = deleted
        .map(|kept| &kept.name)
        .chain(switched_off.map(|bucket| &bucket.name));
    if let Some(name) = forgotten.find(|name| ready(name)) {
        return Some((name.clone(), Work::Forget));
    }
    let store = store(world).ok()?;
    let mut buckets = storage.buckets.iter();
    let bucket = buckets.find(|bucket| bucket.copying && ready(&bucket.name))?;
    Some((bucket.name.clone(), Work::Copy(store)))
}

/// `work` on the bucket `name` did not work: it is tried again later.
fn failed(world: &mut World, name: &str, work: &Work, why: String) {
    let now = world.now();
    let waits = &mut world.copies.buckets.not_before;
    waits.insert(name.to_owned(), now.plus(AGAIN));
    if let Work::Forget = work {
        return tidied(world, Err(why));
    }
    tracing::warn!(bucket = name, %why, "could not copy a bucket to another server");
    if let Ok(bucket) = bucket_mut(world, name)
        && bucket.copied
    {
        bucket.copy_failing = Some(failing(bucket.copy_failing.as_ref(), now, why));
    }
}

/// Whether what is no longer kept at the target could be deleted.
fn tidied(world: &mut World, came: Result<(), String>) {
    let now = world.now();
    let said = &mut world.data.storage.tidying_failing;
    *said = came.err().map(|why| {
        tracing::warn!(%why, "could not delete old copies of buckets on another server");
        failing(said.as_ref(), now, why)
    });
}

/// Writes down how putting `name` back went.
fn ended(world: &mut World, name: &str, came: Result<Vec<Timestamp>, String>) {
    let (now, clock) = (world.now(), world.clock());
    let Ok(bucket) = bucket_mut(world, name) else {
        return;
    };
    let when = bucket.putting_back.take().map(|to| clock.stamp(to));
    let when = when.unwrap_or_default();
    let (ok, text) = match came {
        Ok(written) => {
            let old = written
                .iter()
                .filter(|at| bucket.is_past_its_age(**at, now));
            let (objects, old) = (written.len() as u64, old.count() as u64);
            (true, bucket.was_put_back(objects, old, &when))
        }
        Err(why) => (
            false,
            format!(
                "{name} is not back to how it was on {when}: {why}. What is back stays. Put it back again to go on from there."
            ),
        ),
    };
    bucket.put_back = Some(Finished { at: now, ok, text });
}

/// Takes in how an errand went. `still`: it went to the target of now.
pub(super) fn settle(world: &mut World, still: bool, errand: Errand, came: Result<Came, String>) {
    let name = errand.bucket;
    if let Work::PutBack(..) = errand.work {
        world.copies.buckets.putting_back.remove(&name);
        let written = came.map(|came| match came {
            Came::PutBack(written) => written,
            _ => Vec::new(),
        });
        return ended(world, &name, written);
    }
    world.copies.buckets.busy = false;
    if !still {
        return;
    }
    match came {
        Err(why) => failed(world, &name, &errand.work, why),
        Ok(Came::Copied(copied)) => {
            // That there was nothing to delete says nothing.
            if copied.tidied != Ok(false) {
                tidied(world, copied.tidied.map(drop));
            }
            match bucket_mut(world, &name) {
                Ok(bucket) => {
                    bucket.copies = copied.copies;
                    bucket.copying = false;
                    bucket.copy_failing = None;
                }
                // It was deleted meanwhile.
                Err(_) => keep(world, &name, copied.copies),
            }
        }
        Ok(_) => {
            tidied(world, Ok(()));
            world.data.storage.kept.retain(|kept| kept.name != name);
            if let Ok(bucket) = bucket_mut(world, &name) {
                bucket.copies.clear();
            }
        }
    }
}

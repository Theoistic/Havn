//! Backups of databases and of volumes at the target: sent there once they
//! are finished, kept as long as here, and fetched back when one is wanted
//! that is no longer on this server. They are there as
//! `databases/NAME/ID.dump` and `volumes/NAME/ID.tar.gz`, the way they are
//! here as `backups/NAME/ID.dump` and `volumes/NAME/ID.tar.gz`.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use havn_types::Timestamp;
use havn_ui_contract::data::databases::Backup;
use serde::{Deserialize, Serialize};

use super::found::{self, Names};
use super::{AGAIN, Came, failing, hand_out, place};
use crate::remote::{Elsewhere, Files, Passing, clear_unfinished};
use crate::world::World;
use crate::{databases, volumes};

/// The most files one errand deletes, so that others get their turn.
const DROPPED_AT_ONCE: usize = 100;
/// How long after a backup could not be fetched back a person who asks for
/// it is told so, instead of it being tried again.
pub(crate) const SAID_FOR: Duration = AGAIN;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct Keep {
    /// The files at the target that are no longer wanted, and from when.
    #[serde(default)]
    leaving: BTreeMap<String, Timestamp>,
    /// The target was set, and Havn has not been let in there since.
    #[serde(default)]
    unseen: bool,
    /// This Havn was restored from a backup, and what the old one left at the
    /// target since has yet to be looked for: see [`found`].
    #[serde(default)]
    unlisted: bool,
    /// Something is being sent or deleted.
    #[serde(skip)]
    busy: bool,
    /// Nothing is sent before this.
    #[serde(skip)]
    not_before: Option<Timestamp>,
    /// Nothing is deleted before this.
    #[serde(skip)]
    tidy_not_before: Option<Timestamp>,
    /// The backups being fetched back.
    #[serde(skip)]
    fetches: BTreeMap<(Of, u32), Fetch>,
}

/// What a backup is of, by its name. Databases come first: a volume can take
/// hours to send.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Of {
    Database(String),
    Volume(String),
}

impl Of {
    /// Where its backups are at the target.
    pub(super) fn folder_there(&self) -> String {
        match self {
            Of::Database(name) => format!("databases/{name}"),
            Of::Volume(name) => format!("volumes/{name}"),
        }
    }

    fn file_name(&self, id: u32) -> String {
        match self {
            Of::Database(_) => format!("{id}.dump"),
            Of::Volume(_) => format!("{id}.tar.gz"),
        }
    }

    /// Where backup `id` of it is at the target.
    fn name_there(&self, id: u32) -> String {
        format!("{}/{}", self.folder_there(), self.file_name(id))
    }

    /// The backup whose file at the target is called `name`, if it is one.
    pub(super) fn id_of(&self, name: &str) -> Option<u32> {
        let id = name.split('.').next()?.parse().ok()?;
        (self.file_name(id) == name).then_some(id)
    }

    /// Where backup `id` of it is on this server.
    fn file_here(&self, world: &World, id: u32) -> Option<PathBuf> {
        match self {
            Of::Database(name) => databases::file_on_host(world, name, id),
            Of::Volume(name) => volumes::file_on_host(world, name, id),
        }
    }

    pub(super) fn backups_mut<'a>(&self, world: &'a mut World) -> Option<&'a mut Vec<Backup>> {
        match self {
            Of::Database(name) => {
                let mut list = world.data.databases.list.iter_mut();
                let database = list.find(|known| known.name == *name)?;
                Some(&mut database.backups)
            }
            Of::Volume(name) => Some(&mut world.data.volumes.get_mut(name)?.backups),
        }
    }

    fn backup_mut<'a>(&self, world: &'a mut World, id: u32) -> Option<&'a mut Backup> {
        let mut backups = self.backups_mut(world)?.iter_mut();
        backups.find(|backup| backup.id == id)
    }
}

#[derive(Clone, Debug)]
enum Fetch {
    /// It is on its way.
    Coming,
    /// It could not be fetched, and when and why.
    Failed(Timestamp, String),
}

impl Keep {
    /// What did not work is no reason to wait any more.
    pub(super) fn try_now(&mut self) {
        self.not_before = None;
        self.tidy_not_before = None;
        self.fetches
            .retain(|_, fetch| matches!(fetch, Fetch::Coming));
    }

    /// The target was set: whether Havn is let in there is seen at once.
    pub(super) fn look(&mut self) {
        self.unseen = true;
    }

    /// Whether backup `id` of `of` at the target is no longer wanted.
    pub(super) fn is_leaving(&self, of: &Of, id: u32) -> bool {
        self.leaving.contains_key(&of.name_there(id))
    }

    pub(super) fn leave_all(&mut self) {
        self.leaving.clear();
        self.unseen = false;
        self.try_now();
    }
}

#[derive(Clone, Debug)]
pub(super) enum Errand {
    /// Sees whether the target lets Havn in, and what is there of these.
    Look(Names),
    /// Sends a backup there.
    Send { of: Of, backup: u32, file: PathBuf },
    /// Deletes these files there.
    Drop(Vec<String>),
    /// Brings a backup of `size` bytes back as `file`.
    Fetch {
        of: Of,
        backup: u32,
        file: PathBuf,
        size: u64,
    },
}

impl Errand {
    pub(super) async fn run(self, files: &dyn Files) -> Result<Came, String> {
        match self {
            Errand::Look(names) => {
                files.list("databases").await?;
                return names.look(files).await.map(Came::Found);
            }
            Errand::Send { of, backup, file } => {
                let name = of.name_there(backup);
                clear_unfinished(files, &folders_of([&name])).await;
                files.put(&file, &name).await?;
            }
            Errand::Drop(names) => {
                // Of what is gone nothing is sent any more.
                clear_unfinished(files, &folders_of(&names)).await;
                for name in names {
                    files.delete(&name).await?;
                }
            }
            Errand::Fetch {
                of,
                backup,
                file,
                size,
            } => fetch(files, &of.name_there(backup), &file, size).await?,
        }
        Ok(Came::Done)
    }
}

/// The folders `names` are in, each once and with a slash at its end.
fn folders_of<'a>(names: impl IntoIterator<Item = &'a String>) -> Vec<String> {
    let folders = names.into_iter().filter_map(|name| {
        let (folder, _) = name.rsplit_once('/')?;
        Some(format!("{folder}/"))
    });
    folders.collect::<BTreeSet<_>>().into_iter().collect()
}

/// Brings `name` back as `file`, which appears once it is whole: `size`
/// bytes, unless that is 0 and nobody wrote it down.
async fn fetch(files: &dyn Files, name: &str, file: &Path, size: u64) -> Result<(), String> {
    // `file` is `FOLDER/NAME/ID.dump` in the data directory.
    let data_dir = file.ancestors().nth(3).unwrap_or(file);
    let passing = Passing::new(data_dir, &name.replace('/', "-"))?;
    let partial = passing.file("dump");
    files.get(name, &partial).await?;
    let words = |error: std::io::Error| format!("cannot write {}: {error}", file.display());
    let came = tokio::fs::metadata(&partial).await.map_err(words)?.len();
    if came != size && size > 0 {
        return Err(format!(
            "the copy at the backup target is damaged: it is {came} bytes, and the backup was {size}"
        ));
    }
    if let Some(folder) = file.parent() {
        tokio::fs::create_dir_all(folder).await.map_err(words)?;
    }
    tokio::fs::rename(&partial, file).await.map_err(words)
}

pub(super) fn tick(world: &mut World, place: Result<Elsewhere, String>) {
    let now = world.now();
    let keep = &world.copies.dumps;
    if keep.busy {
        return;
    }
    let waits = |until: Option<Timestamp>| until.is_some_and(|at| at > now);
    // What is no longer wanted goes once everything else is there: a key
    // that may not delete keeps no backup from being copied.
    let (errand, waits) = match next(world) {
        Some(errand) => (errand, waits(keep.not_before)),
        None => {
            let gone = no_longer_wanted(world);
            let waits = waits(keep.tidy_not_before);
            world.data.databases.copy_failing = None;
            if gone.is_empty() {
                world.data.databases.tidying_failing = None;
                return;
            }
            (Errand::Drop(gone), waits)
        }
    };
    match place {
        _ if waits => {}
        Ok(place) => {
            world.copies.dumps.busy = true;
            hand_out(world, place, super::Errand::Dump(errand));
        }
        Err(why) => failed(world, &errand, why),
    }
}

/// The files at the target that are to be deleted now, not too many.
fn no_longer_wanted(world: &World) -> Vec<String> {
    if world.data.system.holds_back() {
        return Vec::new();
    }
    let now = world.now();
    let leaving = world.copies.dumps.leaving.iter();
    leaving
        .filter(|(_, from)| **from <= now)
        .map(|(name, _)| name.clone())
        .take(DROPPED_AT_ONCE)
        .collect()
}

/// What is to be sent to the target next, if anything.
fn next(world: &World) -> Option<Errand> {
    let keep = &world.copies.dumps;
    if keep.unseen || keep.unlisted {
        // Of any other Havn nothing is there that it does not know of.
        let restored = keep.unlisted || world.data.system.holds_back();
        let names = restored.then(|| Names::all(world));
        return Some(Errand::Look(names.unwrap_or_default()));
    }
    if world.data.system.holds_back() {
        return None;
    }
    let data = &world.data.databases;
    let of_databases = data.list.iter().flat_map(|database| {
        let backups = database.backups.iter();
        backups.map(|backup| (Of::Database(database.name.clone()), backup))
    });
    let of_volumes = world.data.volumes.list.iter().flat_map(|held| {
        let backups = held.backups.iter();
        backups.map(|backup| (Of::Volume(held.name().to_owned()), backup))
    });
    let mut waiting: Vec<(Of, &Backup)> = of_databases
        .chain(of_volumes)
        .filter(|(_, backup)| data.awaits_copy(backup))
        .collect();
    // The newest first: it is the one that would be missed.
    waiting.sort_by_key(|(of, backup)| {
        let is_volume = matches!(of, Of::Volume(_));
        (is_volume, Reverse(backup.at), Reverse(backup.id))
    });
    waiting.into_iter().find_map(|(of, backup)| {
        let file = of.file_here(world, backup.id)?;
        // After a restore of Havn a backup may be at an earlier target only.
        file.is_file().then_some(Errand::Send {
            of,
            backup: backup.id,
            file,
        })
    })
}

/// `errand` did not work, for `why`: it is tried again later.
fn failed(world: &mut World, errand: &Errand, why: String) {
    let now = world.now();
    let (keep, data) = (&mut world.copies.dumps, &mut world.data.databases);
    let (not_before, said) = if let Errand::Drop(_) = errand {
        tracing::warn!(%why, "could not delete old backups on another server");
        (&mut keep.tidy_not_before, &mut data.tidying_failing)
    } else {
        tracing::warn!(%why, "could not copy backups to another server");
        (&mut keep.not_before, &mut data.copy_failing)
    };
    *not_before = Some(now.plus(AGAIN));
    *said = Some(failing(said.as_ref(), now, why));
}

/// Takes in how an errand went. `still`: it went to the target of now.
pub(super) fn settle(world: &mut World, still: bool, errand: Errand, came: Result<Came, String>) {
    if let Errand::Fetch { of, backup, .. } = errand {
        // The file is there, or this says why not. That an earlier target
        // did not have it says nothing: whoever waits has it tried again.
        let now = world.now();
        let fetches = &mut world.copies.dumps.fetches;
        fetches.remove(&(of.clone(), backup));
        match (came, of) {
            (Ok(_), Of::Volume(volume)) => volumes::fetched(world, &volume, backup),
            (Err(why), of) if still => {
                tracing::warn!(?of, backup, %why, "could not fetch a backup back");
                fetches.insert((of, backup), Fetch::Failed(now, why));
            }
            _ => {}
        }
        return;
    }
    world.copies.dumps.busy = false;
    if !still {
        return;
    }
    let came = match came {
        Ok(came) => came,
        Err(why) => {
            let wanted = match &errand {
                Errand::Send { of, backup, .. } => of.backup_mut(world, *backup).is_some(),
                _ => true,
            };
            // A backup that went while it was being sent is missed by nobody.
            if wanted {
                failed(world, &errand, why);
            }
            return;
        }
    };
    match errand {
        Errand::Look(names) => {
            world.copies.dumps.unseen = false;
            // What was made since it set out was not looked for.
            world.copies.dumps.unlisted &= names != Names::all(world);
            if let Came::Found(found) = came {
                found::take_in(world, found);
            }
            volumes::listed(world);
        }
        Errand::Send { of, backup, .. } => {
            world.data.databases.copy_failing = None;
            let site = world.data.databases.site();
            let now = world.now();
            match of.backup_mut(world, backup) {
                Some(backup) => backup.copied = site,
                None => {
                    let name = of.name_there(backup);
                    world.copies.dumps.leaving.insert(name, now);
                }
            }
            if let Of::Volume(volume) = of {
                volumes::tidy(world, &volume);
            }
        }
        Errand::Drop(names) => {
            world.data.databases.tidying_failing = None;
            for name in names {
                world.copies.dumps.leaving.remove(&name);
            }
        }
        Errand::Fetch { .. } => {}
    }
}

/// This Havn was restored from a backup: what the old one left at the target
/// since is looked for.
pub(crate) fn look_for_more(world: &mut World) {
    world.copies.dumps.unlisted = true;
}

/// Whether backups may be at the target that are in no list yet.
pub(crate) fn may_be_more(world: &World) -> bool {
    world.copies.dumps.unlisted && world.data.databases.elsewhere().is_some()
}

/// `backups` of `of` are not wanted at the target from `at` on.
pub(crate) fn leave(world: &mut World, of: &Of, backups: &[Backup], at: Timestamp) {
    let data = &world.data.databases;
    let names: Vec<String> = backups
        .iter()
        .filter(|backup| data.is_copied(backup))
        .map(|backup| of.name_there(backup.id))
        .collect();
    let leaving = &mut world.copies.dumps.leaving;
    leaving.extend(names.into_iter().map(|name| (name, at)));
}

/// Whether a backup is on this server.
pub(crate) enum Here {
    /// As this file.
    Yes(PathBuf),
    /// It is being fetched back.
    Coming,
    /// It is not, and why it cannot be fetched.
    No(String),
}

/// Whether backup `id` of `of` is being fetched back now.
pub(crate) fn is_coming(world: &World, of: &Of, id: u32) -> bool {
    let fetch = world.copies.dumps.fetches.get(&(of.clone(), id));
    matches!(fetch, Some(Fetch::Coming))
}

const NOWHERE: &str =
    "its file is not on this server any more, and there is no copy at the backup target";

/// Whether backup `id` of `of` is on this server. If it is not, but is at the
/// target, it is fetched from now on. That it could not be before `since` is
/// no reason not to try.
pub(crate) fn bring(world: &mut World, of: &Of, id: u32, since: Timestamp) -> Here {
    let Some(file) = of.file_here(world, id) else {
        return Here::No(NOWHERE.to_owned());
    };
    if file.is_file() {
        return Here::Yes(file);
    }
    let key = (of.clone(), id);
    match world.copies.dumps.fetches.remove(&key) {
        Some(Fetch::Coming) => {
            world.copies.dumps.fetches.insert(key, Fetch::Coming);
            return Here::Coming;
        }
        // Said once: whoever asks after that wants it tried again.
        Some(Fetch::Failed(at, why)) if at >= since => return Here::No(why),
        _ => {}
    }
    let copied = of
        .backup_mut(world, id)
        .cloned()
        .filter(|backup| world.data.databases.is_copied(backup));
    match (place(world), copied) {
        (None, _) | (_, None) => Here::No(NOWHERE.to_owned()),
        (Some(Err(why)), _) => Here::No(why),
        (Some(Ok(place)), Some(backup)) => {
            world.copies.dumps.fetches.insert(key, Fetch::Coming);
            let errand = Errand::Fetch {
                of: of.clone(),
                backup: id,
                file,
                size: backup.size.bytes(),
            };
            hand_out(world, place, super::Errand::Dump(errand));
            Here::Coming
        }
    }
}

/// The files of the data directory that are at the target as well. Havn's
/// own backup, which is made every hour, leaves them out. It never holds a
/// backup of a volume.
pub(crate) fn safe_elsewhere(world: &World) -> BTreeSet<PathBuf> {
    let data = &world.data.databases;
    let list = data.list.iter().flat_map(|database| {
        let backups = database.backups.iter();
        let copied = backups.filter(|backup| data.is_copied(backup));
        copied.map(|backup| Of::Database(database.name.clone()).name_there(backup.id))
    });
    let deleted = world.copies.dumps.leaving.keys().cloned();
    list.chain(deleted)
        .filter_map(|name| Some(Path::new("backups").join(name.strip_prefix("databases/")?)))
        .collect()
}

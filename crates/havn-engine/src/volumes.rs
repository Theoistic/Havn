//! Backups of the volumes of apps, and putting them back.
//!
//! What a volume is and how it gets into containers is in
//! [`crate::config::volumes`]. Here all that is on one is read through a
//! container that Havn makes for that and never starts ([`jobs`]), and kept
//! as `volumes/NAME/ID.tar.gz` in the data directory. From there it goes to
//! the backup target like a database's backup ([`crate::copies::dumps`]);
//! once it is there, only the newest stays on this server.
//!
//! They are taken on the same night as those of databases and kept for as
//! long ([`nightly`]). What takes a while is done a step at a time
//! ([`steps`]).
//!
//! Which files are on this server is kept with the records, and looked up
//! once at the start: Havn's own archive holds the records alone, so after a
//! restore of it on another server none of them is there.

mod archive;
pub(crate) mod jobs;
mod nightly;
mod steps;

use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::PathBuf;
use std::time::Duration;

use havn_types::{ByteSize, Timestamp};
use havn_ui_contract::data::databases::{BackupKind, Finished};
use havn_ui_contract::data::volumes::{Cmd, Work};
use havn_ui_contract::data::{Outcome, Receipt, Refusal, Why};
use serde::{Deserialize, Serialize};

pub(crate) use self::jobs::{Chore, Done};
pub(crate) use self::nightly::nightly;
use crate::backup::VOLUMES_DIR;
use crate::copies::dumps::{self, Here, Of};
use crate::downloads::{self, Contents};
use crate::observe::Observation;
use crate::world::World;

/// How long a backup that was fetched to be downloaded waits here for whoever
/// asked to ask again.
const WAITS: Duration = Duration::from_secs(600);

/// What is kept of the backups of volumes beyond the snapshot.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct Keep {
    /// The id the last backup got, of whichever volume. Ids are never given
    /// twice: the files of backups are named after them.
    #[serde(default)]
    last_backup: u32,
    /// The volumes whose backup of the night has yet to begin, and why it
    /// could not so far.
    #[serde(default)]
    due: BTreeMap<String, Option<String>>,
    /// How far each operation under way has got, by volume.
    #[serde(default)]
    progress: BTreeMap<String, steps::Progress>,
    /// The backups that are here to be downloaded, and until when, whether
    /// or not they are spare.
    #[serde(skip)]
    lent: BTreeMap<(String, u32), Timestamp>,
    #[serde(skip)]
    chores: Vec<Chore>,
    /// Those that go out only once a state that knows of them is on disk.
    #[serde(skip)]
    once_saved: Vec<Chore>,
}

impl Keep {
    pub(crate) fn take_chores(&mut self) -> Vec<Chore> {
        std::mem::take(&mut self.chores)
    }

    /// The chores that go out once the state as it is now is saved.
    pub(crate) fn take_once_saved(&mut self) -> Vec<Chore> {
        std::mem::take(&mut self.once_saved)
    }

    /// The state could not be saved, so `chores` wait for the next try.
    pub(crate) fn not_saved(&mut self, chores: Vec<Chore>) {
        self.once_saved.extend(chores);
    }

    fn next_id(&mut self) -> u32 {
        self.last_backup += 1;
        self.last_backup
    }
}

/// This Havn was restored from a backup: no night that the old one was in the
/// middle of is made up for, and the next backup gets a number after `last`
/// at the least.
///
/// Nor does it go on with a backup that the old one was in the middle of:
/// there is nothing on the volume here, and that one has its number.
pub(crate) fn restored(world: &mut World, last: u32) {
    let keep = &mut world.volumes;
    keep.due.clear();
    keep.last_backup = keep.last_backup.max(last);
    for volume in names(world) {
        steps::end_backup(world, &volume, "Havn was restored from a backup meanwhile");
    }
}

/// Where backup `id` of `volume` is on this server.
pub(crate) fn file_on_host(world: &World, volume: &str, id: u32) -> Option<PathBuf> {
    let folder = world.system.data_dir()?.join(VOLUMES_DIR).join(volume);
    Some(folder.join(format!("{id}.tar.gz")))
}

/// Havn starts: what is here of the backups in the records.
pub(crate) fn start(world: &mut World) {
    // It may be another server, or another disk.
    world.data.volumes.room = None;
    for volume in names(world) {
        let here = on_this_server(world, &volume);
        if let Some(held) = world.data.volumes.get_mut(&volume) {
            held.here = here;
        }
    }
    listed(world);
}

fn names(world: &World) -> Vec<String> {
    let list = world.data.volumes.list.iter();
    list.map(|held| held.name().to_owned()).collect()
}

/// The records say where each backup is: those that are nowhere go.
pub(crate) fn listed(world: &mut World) {
    for volume in names(world) {
        let lost = forget_lost(world, &volume);
        let now = world.now();
        if lost > 0
            && let Some(held) = world.data.volumes.get_mut(&volume)
        {
            let text = held.backups_lost(lost);
            tracing::warn!(volume, "{text}");
            held.finished = Some(Finished {
                at: now,
                ok: false,
                text,
            });
        }
        tidy(world, &volume);
    }
}

/// The finished backups of `volume` whose files are on this server.
fn on_this_server(world: &World, volume: &str) -> BTreeSet<u32> {
    let backups = world.data.volumes.get(volume).into_iter();
    let backups = backups.flat_map(|held| &held.backups);
    let done = backups.filter(|backup| backup.state.is_done());
    done.map(|backup| backup.id)
        .filter(|id| {
            let file = file_on_host(world, volume, *id);
            file.is_some_and(|file| match std::fs::metadata(&file) {
                Ok(_) => true,
                Err(error) if error.kind() == ErrorKind::NotFound => false,
                // One that cannot be looked at now is not taken for gone.
                Err(error) => {
                    tracing::warn!(file = %file.display(), %error, "could not look at a backup of a volume");
                    true
                }
            })
        })
        .collect()
}

/// Takes the records of backups of `volume` that are nowhere any more out,
/// and says how many those were.
fn forget_lost(world: &mut World, volume: &str) -> usize {
    if dumps::may_be_more(world) {
        return 0;
    }
    let volumes = &mut world.data.volumes;
    let lost = volumes.lost(volume, &world.data.databases);
    if let Some(held) = volumes.get_mut(volume) {
        held.forget(&lost);
    }
    lost.len()
}

pub(crate) fn exec(world: &mut World, command: Cmd) -> Outcome {
    // One that was added a moment ago can be backed up.
    world.data.follow_volumes();
    match command {
        Cmd::BackUp { volume } => {
            let work = world.data.volume_backup(&volume, BackupKind::Manual)?;
            begin(world, &volume, work);
            Ok(Receipt::silent())
        }
        Cmd::Download { volume, backup } => download(world, &volume, backup),
        Cmd::RestoreOver {
            volume,
            backup,
            over,
        } => {
            let work = world.data.volume_restore_over(&volume, backup, &over)?;
            begin(world, &over, work);
            Ok(Receipt::silent())
        }
        Cmd::RestoreAsNew {
            volume,
            backup,
            app,
            process,
            mount,
        } => {
            let app = world.app(&app)?;
            let data = &world.data;
            let new = data.volume_from_backup(&volume, backup, app, &process, &mount)?;
            let note = new.filling(backup);
            world.data.volumes.list.push(new);
            world.save_now = true;
            Ok(Receipt::note(note))
        }
        Cmd::SetNightly { volume, on } => {
            let set = world.data.volumes.set_nightly(&volume, on)?;
            if !on {
                world.volumes.due.remove(&volume);
            }
            Ok(set)
        }
        Cmd::SetPause { volume, on } => world.data.volumes.set_pause(&volume, on),
        Cmd::Dismiss { volume } => world.data.volumes.dismiss(&volume),
    }
}

/// `volume` does `work` from now on.
fn begin(world: &mut World, volume: &str, work: Work) {
    let now = world.now();
    if let Some(held) = world.data.volumes.get_mut(volume) {
        held.begin(work, now);
    }
    world.volumes.progress.remove(volume);
    world.save_now = true;
}

fn download(world: &mut World, volume: &str, id: u32) -> Outcome {
    world.data.volumes.known(volume)?.backup(id)?;
    let of = Of::Volume(volume.to_owned());
    // What is on its way has taken part of the room that was found for it.
    if !dumps::is_coming(world, &of, id) {
        world.data.room_to_fetch(volume, id, ByteSize(0))?;
    }
    // Why the last try of a moment ago did not work is what they want to know.
    let lately = world.now().minus(dumps::SAID_FOR);
    match dumps::bring(world, &of, id, lately) {
        Here::Yes(path) => {
            lend(world, volume, id, downloads::KEPT);
            let file = world.offer(
                &format!("{volume}-{id}.tar.gz"),
                "application/gzip",
                Contents::File(path),
            );
            Ok(Receipt::file(
                format!(
                    "A download link for backup {id} of {volume} was made. It works once, for 2 minutes."
                ),
                file,
            ))
        }
        Here::Coming => Ok(Receipt::note(format!(
            "Backup {id} of {volume} is being fetched from the backup target. Press Download again in a moment."
        ))),
        Here::No(why) => Refusal::err(
            Why::Missing,
            format!("There is nothing to download of backup {id}: {why}."),
        ),
    }
}

/// Backup `id` of `volume` stays here for so long, to be downloaded.
fn lend(world: &mut World, volume: &str, id: u32, long: Duration) {
    let until = world.now().plus(long);
    world.volumes.lent.insert((volume.to_owned(), id), until);
}

/// Backup `id` of `volume` was fetched back from the target.
pub(crate) fn fetched(world: &mut World, volume: &str, id: u32) {
    let held = world.data.volumes.get_mut(volume);
    let Some(held) = held.filter(|held| held.backup(id).is_ok()) else {
        // It was forgotten while it was on its way.
        return drop_files(world, volume, &[id]);
    };
    held.here.insert(id);
    if !world.data.volumes.is_read(volume, id) {
        lend(world, volume, id, WAITS);
    }
}

/// What was here for a download goes once nobody can fetch it any more.
fn end_loans(world: &mut World) {
    let now = world.now();
    let lent = std::mem::take(&mut world.volumes.lent);
    let (over, lent) = lent.into_iter().partition(|(_, until)| *until <= now);
    world.volumes.lent = lent;
    let over: BTreeMap<(String, u32), Timestamp> = over;
    for (volume, _) in over.into_keys() {
        tidy(world, &volume);
    }
}

pub(crate) fn tick(world: &mut World, observation: &Observation) {
    let own = observation.servers.get(&world.setting.node);
    if let Some(room) = own.and_then(|reading| reading.report.room) {
        world.data.volumes.room = Some(room);
    }
    world.data.follow_volumes();
    end_loans(world);
    nightly::tick(world);
    let list = world.data.volumes.list.iter();
    let working = list.filter(|held| held.operation.is_some());
    let working: Vec<String> = working.map(|held| held.name().to_owned()).collect();
    for volume in working {
        steps::advance(world, &volume);
    }
}

/// Whether anything is being done to a volume on `server`.
pub(crate) fn work_on(world: &World, server: &str) -> bool {
    let mut list = world.data.volumes.list.iter();
    list.any(|held| held.volume.node == server && held.operation.is_some())
}

/// Takes in how a job went.
pub(crate) fn settle(world: &mut World, done: Done) {
    steps::settle(world, done);
}

/// The server's clock was ahead and was set right: nothing waits for a time
/// it showed, and no backup is from one.
pub(crate) fn clock_set_back(world: &mut World) {
    let now = world.now();
    for held in &mut world.data.volumes.list {
        crate::databases::not_ahead(&mut held.backups, now);
        if let Some(operation) = &mut held.operation {
            operation.started = operation.started.min(now);
        }
    }
    for progress in world.volumes.progress.values_mut() {
        progress.clock_set_back();
    }
    for until in world.volumes.lent.values_mut() {
        *until = (*until).min(now.plus(WAITS));
    }
}

/// Havn goes to the backup target of until now no more.
pub(crate) fn leave_target(world: &mut World) {
    world.data.volumes.leave_target();
}

/// A backup of `volume` is at the backup target now, or no longer needed
/// here: what is there stays on this server no longer than it has to.
pub(crate) fn tidy(world: &mut World, volume: &str) {
    // The target may have been left while a restore read one.
    forget_lost(world, volume);
    let mut spare = world.data.volumes.spare(volume, &world.data.databases);
    let lent = &world.volumes.lent;
    spare.retain(|id| !lent.contains_key(&(volume.to_owned(), *id)));
    drop_files(world, volume, &spare);
}

/// Deletes the files of the backups `ids` of `volume` on this server. Those
/// that are not there are no matter.
fn drop_files(world: &mut World, volume: &str, ids: &[u32]) {
    if let Some(held) = world.data.volumes.get_mut(volume) {
        held.here.retain(|id| !ids.contains(id));
    }
    let files = ids.iter();
    let files: Vec<PathBuf> = files
        .filter_map(|id| file_on_host(world, volume, *id))
        .collect();
    if !files.is_empty() {
        world.volumes.chores.push(Chore::drop(files));
    }
}

/// Takes the records of `ids` of `volume` out, with their files here and at
/// the backup target.
fn forget(world: &mut World, volume: &str, ids: &[u32], at: Timestamp) {
    let Some(held) = world.data.volumes.get_mut(volume) else {
        return;
    };
    let gone = held.forget(ids);
    dumps::leave(world, &Of::Volume(volume.to_owned()), &gone, at);
    drop_files(world, volume, ids);
}

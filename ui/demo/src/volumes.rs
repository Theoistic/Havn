//! Backups of the volumes of apps, simulated: what a backup holds is how much
//! there was on the volume.
//!
//! A volume does one thing at a time, in steps that take a few seconds each.
//! What a step changes happens when it ends.

use std::collections::{BTreeMap, BTreeSet};

use havn_types::{ByteSize, Timestamp};
use havn_ui_core::clock::Clock;
use havn_ui_core::data::cluster::Node;
use havn_ui_core::data::databases::{BackupKind, BackupState};
use havn_ui_core::data::volumes::{Backups, Cmd, Operation, Work};
use havn_ui_core::data::{Outcome, Receipt};

use crate::World;
use crate::databases::last_nights;

/// Seconds each step takes.
const STEP_SECS: i64 = 3;
/// Why a copy that was made to fail did.
const COPY_FAILED: &str = "the files changed while they were read, and the copy ended early";
const PUT_FAILED: &str = "no space left on device";

/// What the simulation keeps to itself about them.
#[derive(Clone, Debug, Default)]
pub(crate) struct Keep {
    /// The number the last backup got.
    last_backup: u32,
    /// The volumes whose backup of the night has yet to begin.
    due: BTreeSet<String>,
    /// How much was on the volume when each backup was taken.
    held: BTreeMap<u32, ByteSize>,
    /// When the step a volume is at began.
    step_started: BTreeMap<String, Timestamp>,
    fail_next_backup: bool,
    fail_next_restore: bool,
}

/// The nights the simulation starts with.
pub fn seed(world: &mut World) {
    world.data.follow_volumes();
    let nights: Vec<Timestamp> = last_nights(world.now()).collect();
    let site = world.data.databases.site();
    let mut volumes = std::mem::take(&mut world.data.volumes);
    for held in &mut volumes.list {
        for night in nights.iter().rev() {
            let id = record(world, held, BackupKind::Nightly, BackupState::Done, *night);
            if let Some(backup) = held.backup_mut(id) {
                backup.copied.clone_from(&site);
            }
        }
    }
    world.data.volumes = volumes;
    for held in world.data.volumes.list.clone() {
        drop_spare(world, held.name());
    }
}

/// Of the backups of `volume` at the target only the newest stays here.
pub(crate) fn drop_spare(world: &mut World, volume: &str) {
    let spare = world.data.volumes.spare(volume, &world.data.databases);
    if let Some(held) = world.data.volumes.get_mut(volume) {
        held.here.retain(|id| !spare.contains(id));
    }
}

pub fn exec(world: &mut World, command: Cmd) -> Outcome {
    match command {
        Cmd::BackUp { volume } => {
            let work = world.data.volume_backup(&volume, BackupKind::Manual)?;
            begin(world, &volume, work);
            Ok(Receipt::silent())
        }
        Cmd::Download { volume, backup } => {
            world.data.room_to_fetch(&volume, backup, ByteSize(0))?;
            Ok(Receipt::note(format!(
                "A download link for backup {backup} of {volume} was made. It works once, for 2 minutes."
            )))
        }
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

fn begin(world: &mut World, volume: &str, work: Work) {
    let now = world.now();
    if let Some(held) = world.data.volumes.get_mut(volume) {
        held.begin(work, now);
    }
    world.volumes.step_started.remove(volume);
}

/// Writes down a backup of `held` from `at`, and returns its number.
fn record(
    world: &mut World,
    held: &mut Backups,
    kind: BackupKind,
    state: BackupState,
    at: Timestamp,
) -> u32 {
    let keep = &mut world.volumes;
    keep.last_backup += 1;
    let id = keep.last_backup;
    let done = state.is_done();
    held.record(id, kind, state, at);
    if done {
        let used = held.volume.used.unwrap_or(ByteSize(0));
        keep.held.insert(id, used);
        if let Some(backup) = held.backup_mut(id) {
            backup.size = ByteSize(used.bytes() * 2 / 5);
        }
    }
    id
}

/// The same of the volume with this name, now.
fn record_now(world: &mut World, volume: &str, kind: BackupKind, state: BackupState) {
    let now = world.now();
    if let Some(mut held) = world.data.volumes.get(volume).cloned() {
        record(world, &mut held, kind, state, now);
        if let Some(there) = world.data.volumes.get_mut(volume) {
            *there = held;
        }
    }
}

/// A new night has begun. Backups of volumes are taken one after the other.
pub(crate) fn nightly(world: &mut World) {
    for volume in std::mem::take(&mut world.volumes.due) {
        let why = "it could not begin all day".to_owned();
        record_now(
            world,
            &volume,
            BackupKind::Nightly,
            BackupState::Missed(why),
        );
    }
    let now = world.now();
    let gone = world.data.volumes_kept_long_enough();
    let volumes = &mut world.data.volumes;
    volumes
        .list
        .retain(|held| !gone.contains(&held.volume.name));
    for held in &mut volumes.list {
        let old = held.expired(now);
        held.forget(&old);
        if held.nightly && held.volume.made && held.deleted.is_none() && !held.is_being_filled() {
            world.volumes.due.insert(held.name().to_owned());
        }
    }
}

/// Begins what is due, unless one of the night is under way.
fn begin_due(world: &mut World) {
    let nightly = |held: &Backups| {
        let work = held.operation.as_ref().map(|operation| &operation.work);
        matches!(work, Some(Work::BackingUp { kind, .. }) if *kind == BackupKind::Nightly)
    };
    if world.data.volumes.list.iter().any(nightly) {
        return;
    }
    for volume in world.volumes.due.clone() {
        let Ok(held) = world.data.volumes.there(&volume) else {
            world.volumes.due.remove(&volume);
            continue;
        };
        let missed = world.data.no_backup_of(held);
        if let Some(why) = missed.filter(|_| held.operation.is_none()) {
            world.volumes.due.remove(&volume);
            record_now(
                world,
                &volume,
                BackupKind::Nightly,
                BackupState::Missed(why),
            );
        } else if let Ok(work) = world.data.volume_backup(&volume, BackupKind::Nightly) {
            world.volumes.due.remove(&volume);
            return begin(world, &volume, work);
        }
    }
}

pub fn tick(world: &mut World) {
    world.data.follow_volumes();
    let mut nodes = world.data.cluster.nodes.iter();
    let own = nodes.find(|node| node.control_plane);
    world.data.volumes.room = own.and_then(Node::free_disk);
    begin_due(world);
    let now = world.now();
    let list = world.data.volumes.list.iter();
    let working: Vec<(String, Operation)> = list
        .filter(|held| world.data.volume_reachable(held).is_ok())
        .filter_map(|held| Some((held.name().to_owned(), held.operation.clone()?)))
        .collect();
    world
        .volumes
        .step_started
        .retain(|volume, _| working.iter().any(|(name, _)| name == volume));
    for (volume, operation) in working {
        let started = *world
            .volumes
            .step_started
            .entry(volume.clone())
            .or_insert(now);
        if stops_app(&operation) {
            stop_app(world, &volume);
        }
        if world.since(started) < STEP_SECS
            || (stops_app(&operation) && world.data.is_mounted(&volume))
        {
            continue;
        }
        world.volumes.step_started.insert(volume.clone(), now);
        match step_ends(world, &volume, &operation) {
            Ok(()) => step_done(world, &volume, &operation),
            Err(why) => failed(world, &volume, &operation, why),
        }
    }
}

/// Whether the step `operation` is in waits for the app to stop.
fn stops_app(operation: &Operation) -> bool {
    match operation.work {
        Work::BackingUp { pauses, .. } => pauses && operation.step == 0,
        Work::RestoringOver { .. } => operation.step == 1,
        Work::Filling { .. } => false,
    }
}

fn stop_app(world: &mut World, volume: &str) {
    let Some(held) = world.data.volumes.get(volume) else {
        return;
    };
    let app = held.app.clone();
    if let Ok(found) = world.app_mut(&app)
        && found.runs()
    {
        found.stopped = true;
        if let Some(held) = world.data.volumes.get_mut(volume)
            && let Some(operation) = &mut held.operation
        {
            operation.paused = true;
        }
    }
}

/// What the step that `operation` is in changes, or why it does not work.
fn step_ends(world: &mut World, volume: &str, operation: &Operation) -> Result<(), String> {
    let Some(held) = world.data.volumes.get(volume) else {
        return Ok(());
    };
    if world.data.app(&held.app).is_none() {
        return Err(format!("{} was deleted meanwhile", held.app));
    }
    let is_whole = held.is_whole();
    match (&operation.work, operation.step) {
        (Work::BackingUp { kind, pauses }, step) if step == usize::from(*pauses) => {
            take(world, volume, *kind)
        }
        (Work::RestoringOver { .. }, 2) if is_whole => take(world, volume, BackupKind::Safety),
        (Work::RestoringOver { backup, .. }, 3) | (Work::Filling { backup, .. }, 1) => {
            if std::mem::take(&mut world.volumes.fail_next_restore) {
                return Err(PUT_FAILED.to_owned());
            }
            let used = world.volumes.held.get(backup).copied();
            for volumes in world.data.config.volumes_mut() {
                if volumes.name == volume {
                    volumes.used = used;
                }
            }
            if let Some(held) = world.data.volumes.get_mut(volume) {
                held.volume.used = used;
            }
            world.data.volume_is_whole(volume);
            Ok(())
        }
        _ => Ok(()),
    }
}

fn take(world: &mut World, volume: &str, kind: BackupKind) -> Result<(), String> {
    if std::mem::take(&mut world.volumes.fail_next_backup) {
        let why = COPY_FAILED.to_owned();
        record_now(world, volume, kind, BackupState::Failed(why.clone()));
        return Err(why);
    }
    record_now(world, volume, kind, BackupState::Done);
    Ok(())
}

/// The step `operation` was in is over.
fn step_done(world: &mut World, volume: &str, operation: &Operation) {
    let Some(held) = world.data.volumes.get_mut(volume) else {
        return;
    };
    if operation.step + 1 < operation.work.steps(&held.app).len() {
        if let Some(operation) = &mut held.operation {
            operation.step += 1;
        }
        return;
    }
    let volumes = &world.data.volumes;
    let Some(held) = volumes.get(volume) else {
        return;
    };
    let clock = Clock::default();
    let newest = held.newest().map_or(0, |backup| backup.id);
    let text = match &operation.work {
        Work::BackingUp { .. } => held.backed_up(&world.data.backup_done(newest)),
        Work::RestoringOver { from, backup } => {
            volumes.restored_over(held, from, *backup, safety(held, operation), clock)
        }
        Work::Filling { from, backup } => volumes.filled(held, from, *backup, clock),
    };
    if matches!(operation.work, Work::Filling { .. })
        && let Err(why) = world.data.volume_is_filled(volume)
    {
        return world.data.volume_not_filled(volume, &why);
    }
    finish(world, volume, true, text);
}

/// The step `operation` was in did not work: things are as they were before.
fn failed(world: &mut World, volume: &str, operation: &Operation, why: String) {
    let Some(held) = world.data.volumes.get(volume) else {
        return;
    };
    let text = match (&operation.work, operation.step) {
        (Work::Filling { .. }, _) => return world.data.volume_not_filled(volume, &why),
        (Work::BackingUp { .. }, _) => held.not_backed_up(&why),
        (Work::RestoringOver { .. }, _) => match safety(held, operation) {
            Some(safety) => held.put_back(&why, safety),
            None => held.nothing_changed(&why),
        },
    };
    finish(world, volume, false, text);
}

/// The backup `operation` took of what was on `held` before, if that was worth
/// one.
fn safety(held: &Backups, operation: &Operation) -> Option<u32> {
    let mut backups = held.backups.iter();
    let safety = backups.find(|backup| {
        backup.kind == BackupKind::Safety
            && backup.state.is_done()
            && backup.at >= operation.started
    });
    safety.map(|backup| backup.id)
}

fn finish(world: &mut World, volume: &str, ok: bool, text: String) {
    let now = world.now();
    let Some(held) = world.data.volumes.get_mut(volume) else {
        return;
    };
    let app = held.app.clone();
    let paused = held.operation.as_ref().is_some_and(|doing| doing.paused);
    held.finish(ok, text, now);
    if paused && let Ok(found) = world.app_mut(&app) {
        found.stopped = false;
    }
}

/// Things this area can make go wrong on request: a label for the demo
/// panel and what it does to the world.
pub fn scenarios() -> crate::Switches {
    vec![
        ("The next backup of a volume fails", |world| {
            world.volumes.fail_next_backup = true;
        }),
        (
            "The next restore of a volume breaks off half way",
            |world| {
                world.volumes.fail_next_restore = true;
            },
        ),
    ]
}

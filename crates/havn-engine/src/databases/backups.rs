//! Backups: dumps taken inside a database's container into its own
//! directory under the data directory, nightly at 03:10 and on request,
//! kept for fourteen days (the newest finished one for as long as it is the
//! newest), and thirty after the database is deleted. On Sunday nights the
//! newest finished backup of each database is restored into a throwaway
//! copy, the weekly proof that backups can be restored.

use std::path::PathBuf;
use std::time::Duration;

use havn_services::BACKUPS;
use havn_types::{ByteSize, Timestamp};
use havn_ui_contract::data::databases::{
    Backup, BackupKind, BackupState, Work, backup_night, expired_backups,
};
use havn_ui_contract::data::{Outcome, Receipt, Refusal, Why};

use super::containers::{self, Purpose, Target};
use super::{begin, find, find_mut, restores};
use crate::copies::dumps::{self, Here, Of};
use crate::downloads::Contents;
use crate::services::{Action, Done, Failure, File};
use crate::world::World;
use crate::{storage, volumes};

/// Says on the page where backups are kept, unless they are copied elsewhere.
pub(super) fn show_target(world: &mut World) {
    if world.data.databases.elsewhere().is_none() {
        let dir = world.setting.backups.as_ref();
        world.data.databases.target = dir.map(|dir| format!("this server, {}", dir.display()));
    }
}

/// The directory a database's backups are written to on the host.
pub(super) fn dir_of(world: &World, name: &str) -> Option<PathBuf> {
    Some(world.setting.backups.as_ref()?.join(name))
}

/// Where backup `id` of `name` is on the host.
pub(crate) fn file_on_host(world: &World, name: &str, id: u32) -> Option<PathBuf> {
    Some(dir_of(world, name)?.join(file_name(id)))
}

/// Backup `id` of `name`, for a command in its container that makes it or
/// reads it.
pub(super) fn file(world: &World, name: &str, id: u32, made: bool) -> Option<File> {
    let path = file_on_host(world, name, id)?;
    Some(file_at(world, name, path, file_in_container(id), made))
}

/// The file `path` of this server, which is `there` in a container of `name`.
pub(super) fn file_at(world: &World, name: &str, path: PathBuf, there: String, made: bool) -> File {
    let database = world.data.databases.get(name);
    let is_elsewhere = database.is_some_and(|database| database.node != world.setting.node);
    File {
        path,
        made,
        carried: is_elsewhere.then_some(there),
    }
}

/// Where backup `id` is inside the database's container.
pub(super) fn file_in_container(id: u32) -> String {
    format!("{BACKUPS}/{}", file_name(id))
}

fn file_name(id: u32) -> String {
    format!("{id}.dump")
}

pub(super) fn back_up(world: &mut World, name: &str) -> Outcome {
    let database = find(world, name)?;
    database.may_back_up(&world.data)?;
    begin(world, name, Work::BackingUp);
    Ok(Receipt::silent())
}

pub(super) fn download(world: &mut World, name: &str, id: u32) -> Outcome {
    find(world, name)?.may_download(id)?;
    // Why the last try of a moment ago did not work is what they want to know.
    let lately = world.now().minus(dumps::SAID_FOR);
    let path = match dumps::bring(world, &Of::Database(name.to_owned()), id, lately) {
        Here::Yes(path) => path,
        Here::Coming => {
            return Ok(Receipt::note(format!(
                "Backup {id} of {name} is being fetched from the backup target. Press Download again in a moment."
            )));
        }
        Here::No(why) => {
            return Refusal::err(
                Why::Missing,
                format!("There is nothing to download of backup {id}: {why}."),
            );
        }
    };
    let file = world.offer(
        &format!("{name}-{id}.dump"),
        "application/octet-stream",
        Contents::File(path),
    );
    Ok(Receipt::file(
        format!(
            "A download link for backup {id} of {name} was made. It works once, for 2 minutes."
        ),
        file,
    ))
}

/// Starts a dump of `name` into a new backup record, and returns its id
/// and the ticket of the dump. A nightly one is seen to here; any other is
/// a step of the database's operation. `None` when there is nowhere to put
/// it, or the database's secrets cannot be opened.
pub(super) fn take(world: &mut World, name: &str, kind: BackupKind) -> Option<(u32, u64)> {
    let id = next_id(world);
    let file = file(world, name, id, true)?;
    let exec = containers::command(world, name, |plugin, instance| {
        Some(plugin.dump(instance, &file_in_container(id)))
    })?;
    world.save_now = true;
    record(world, name, id, kind, BackupState::Running);
    let purpose = match kind {
        BackupKind::Nightly => Purpose::Nightly { backup: id },
        _ => Purpose::Step,
    };
    let ticket = containers::run(
        world,
        name,
        Target::Own,
        exec,
        containers::COPY_LIMIT,
        vec![file],
        purpose,
    );
    Some((id, ticket))
}

fn next_id(world: &mut World) -> u32 {
    world.databases.last_backup += 1;
    world.databases.last_backup
}

/// This Havn was restored from a backup: the next one it takes gets a number
/// after `last` at the least.
pub(crate) fn restored(world: &mut World, last: u32) {
    let given = &mut world.databases.last_backup;
    *given = (*given).max(last);
}

/// Writes down that backup `id` of `name` was begun now, or was due.
fn record(world: &mut World, name: &str, id: u32, kind: BackupKind, state: BackupState) {
    let now = world.now();
    if let Ok(database) = find_mut(world, name) {
        let backup = Backup {
            id,
            at: now,
            kind,
            size: ByteSize(0),
            state,
            tested: None,
            copied: None,
            version: None,
        };
        database.backups.insert(0, backup);
    }
}

/// Writes down how the dump for backup `id` ended.
pub(super) fn settle(
    world: &mut World,
    name: &str,
    id: u32,
    outcome: &Result<Done, Failure>,
) -> Result<(), String> {
    let result =
        containers::checked(world, name, outcome).map(|done| done.bytes.unwrap_or_default());
    world.save_now = true;
    if let Ok(database) = find_mut(world, name)
        && let Some(backup) = database.backups.iter_mut().find(|backup| backup.id == id)
    {
        match &result {
            Ok(bytes) => {
                backup.state = BackupState::Done;
                backup.size = ByteSize(*bytes);
            }
            Err(reason) => backup.state = BackupState::Failed(reason.clone()),
        }
    }
    if result.is_err() {
        discard_file(world, name, id);
    }
    result.map(drop)
}

/// A backup that was being taken when Havn stopped never finished.
pub(super) fn cut_off(world: &mut World, name: &str, id: u32) {
    if let Ok(database) = find_mut(world, name)
        && let Some(backup) = database.backups.iter_mut().find(|backup| backup.id == id)
        && backup.state == BackupState::Running
    {
        backup.state = BackupState::Failed("Havn restarted while it was being taken".to_owned());
        discard_file(world, name, id);
    }
}

pub(super) fn discard_file(world: &mut World, name: &str, id: u32) {
    let file = file_on_host(world, name, id);
    discard(world, name, file);
}

/// Removes every backup of a database that is gone.
pub(super) fn discard_all(world: &mut World, name: &str) {
    let dir = dir_of(world, name);
    discard(world, name, dir);
}

fn discard(world: &mut World, name: &str, path: Option<PathBuf>) {
    if let Some(path) = path {
        containers::ask(
            world,
            name,
            Target::Own,
            Purpose::Chore,
            Action::Discard { path },
        );
    }
}

/// The server's clock was ahead and was set right. The backups would wait for
/// the nights it showed. When it was `far` ahead, those backups were not
/// taken at night: the next ones are due at once. A backup from a time that
/// is still to come is from now, or it could not be restored; several stay a
/// minute apart, because a moment to go back to is chosen by the minute.
pub(super) fn clock_set_back(world: &mut World, far: bool) {
    let night = backup_night(world.clock().zone, world.now());
    let latest = if far { night - 1 } else { night + 1 };
    let last = &mut world.databases.last_backup_night;
    *last = (*last).min(latest);
    let now = world.now();
    for database in &mut world.data.databases.list {
        not_ahead(&mut database.backups, now);
    }
}

/// Brings those of `backups`, newest first, that are from after `now` back.
pub(crate) fn not_ahead(backups: &mut [Backup], now: Timestamp) {
    let ahead = backups.iter_mut().filter(|backup| backup.at > now);
    for (minutes, backup) in (0..).zip(ahead) {
        backup.at = now.minus(Duration::from_secs(60 * minutes));
    }
}

/// Runs the nightly backups once a new night has begun.
pub(super) fn nightly_if_due(world: &mut World) {
    let night = backup_night(world.clock().zone, world.now());
    let last = world.databases.last_backup_night;
    if last == 0 {
        // A new installation starts counting from tonight.
        world.databases.last_backup_night = night;
        return;
    }
    // A dump in a container that is being made again would break off: the
    // night's work starts once that is over, which takes minutes at most. On
    // a silent server it may take for ever, and no dump begins there.
    let restarting = world.data.databases.list.iter().any(|database| {
        let is_resized = matches!(database.work(), Some(Work::Resizing { .. }));
        is_resized && !database.is_silent(&world.data)
    });
    if night > last && !restarting {
        world.databases.last_backup_night = night;
        nightly(world);
    }
}

/// Takes tonight's backup of `name`, or notes why it was missed.
fn take_nightly(world: &mut World, name: &str) {
    let Ok(database) = find(world, name) else {
        return;
    };
    let taken = if database.is_left_behind(&world.data) {
        Err(format!("{} was removed", database.node))
    } else if database.is_silent(&world.data) {
        Err(format!("{} was not reporting", database.node))
    } else if database.lost {
        Err(format!("{} does not have its data", database.node))
    } else if world.data.databases.target.is_none() {
        Err("no backup target is set up".to_owned())
    } else {
        take(world, name, BackupKind::Nightly)
            .ok_or_else(|| "Havn could not read its password".to_owned())
    };
    if let Err(reason) = taken {
        let id = next_id(world);
        record(
            world,
            name,
            id,
            BackupKind::Nightly,
            BackupState::Missed(reason),
        );
    }
}

/// Everything that is due every night at 03:10, buckets and volumes included.
fn nightly(world: &mut World) {
    if world.data.system.holds_back() {
        return;
    }
    let now = world.now();
    let names: Vec<String> = world
        .data
        .databases
        .list
        .iter()
        .map(|database| database.name.clone())
        .collect();
    for name in names {
        let Ok(database) = find(world, &name) else {
            continue;
        };
        if database.is_being_filled() {
            continue;
        }
        if database.nightly {
            take_nightly(world, &name);
        }
        forget_old(world, &name);
    }
    let gone: Vec<String> = world
        .data
        .databases
        .kept
        .iter()
        .filter(|kept| kept.until <= now)
        .map(|kept| kept.name.clone())
        .collect();
    world.data.databases.kept.retain(|kept| kept.until > now);
    for name in gone {
        discard_all(world, &name);
    }
    storage::nightly(world);
    volumes::nightly(world);
    if world.clock().civil(now).weekday == SUNDAY {
        test_every_newest(world);
    }
}

/// Monday is 0.
const SUNDAY: u32 = 6;

/// Starts a restore test of each idle database that has a finished backup.
fn test_every_newest(world: &mut World) {
    let due: Vec<String> = world
        .data
        .databases
        .list
        .iter()
        .filter(|database| {
            database.operation.is_none()
                && !database.lost
                && database.newest_backup().is_some()
                && !database.is_silent(&world.data)
        })
        .map(|database| database.name.clone())
        .collect();
    for name in due {
        restores::test_newest(world, &name);
    }
}

/// Backups kept long enough go, with their files.
fn forget_old(world: &mut World, name: &str) {
    let now = world.now();
    let Ok(database) = find_mut(world, name) else {
        return;
    };
    let old = expired_backups(&database.backups, now);
    let (old, kept) = std::mem::take(&mut database.backups)
        .into_iter()
        .partition::<Vec<_>, _>(|backup| old.contains(&backup.id));
    database.backups = kept;
    dumps::leave(world, &Of::Database(name.to_owned()), &old, now);
    for backup in old {
        discard_file(world, name, backup.id);
    }
}

//! Backups, by hand and every night at 03:10.

use havn_types::ByteSize;
use havn_ui_core::clock::Zone;
use havn_ui_core::data::databases::{
    Backup, BackupKind, BackupState, Data, backup_night, expired_backups,
};

use super::{find, find_mut};
use crate::World;

pub(super) fn next_id(world: &mut World) -> u32 {
    world.databases.last_backup += 1;
    world.databases.last_backup
}

/// Writes down a backup of `name`, and returns its id.
pub(super) fn record(world: &mut World, name: &str, kind: BackupKind, state: BackupState) -> u32 {
    let (id, now) = (next_id(world), world.now());
    if let Ok(database) = find_mut(world, name) {
        let backup = Backup {
            id,
            at: now,
            kind,
            size: if state.is_done() {
                ByteSize(database.used.bytes() * 2 / 5)
            } else {
                ByteSize(0)
            },
            state,
            tested: None,
            copied: None,
            version: None,
        };
        database.backups.insert(0, backup);
    }
    id
}

/// Why a backup that was made to fail did.
const DUMP_FAILED: &str = "the database closed the connection half way";

/// Takes a backup and returns its number, or why it failed: then a failed
/// one is written down.
pub(super) fn take(world: &mut World, name: &str, kind: BackupKind) -> Result<u32, &'static str> {
    if std::mem::take(&mut world.databases.fail_next_backup) {
        record(
            world,
            name,
            kind,
            BackupState::Failed(DUMP_FAILED.to_owned()),
        );
        return Err(DUMP_FAILED);
    }
    Ok(record(world, name, kind, BackupState::Done))
}

/// Says on the page where backups are kept, unless they are copied elsewhere.
pub(crate) fn show_target(world: &mut World) {
    if world.data.databases.elsewhere().is_none() {
        let dir = &world.data.system.installation.data_dir;
        world.data.databases.target = Some(format!("this server, {dir}/backups"));
    }
}

/// The first backup that waits to be copied: whose it is, and which.
fn waiting<'a>(data: &Data, all: impl Iterator<Item = &'a Vec<Backup>>) -> Option<(usize, usize)> {
    all.enumerate().find_map(|(nth, backups)| {
        let place = backups.iter().position(|backup| data.awaits_copy(backup))?;
        Some((nth, place))
    })
}

/// Copies the finished backups to the target, one a second, or says why
/// that cannot be done.
pub(super) fn copy(world: &mut World) {
    if world.data.system.holds_back() {
        world.data.databases.copy_failing = None;
        return;
    }
    let now = world.now();
    let (databases, volumes) = (&world.data.databases, &world.data.volumes);
    let of_databases = databases.list.iter().map(|database| &database.backups);
    let of_database = waiting(databases, of_databases);
    let of_volume = waiting(databases, volumes.list.iter().map(|held| &held.backups));
    let site = databases.site();
    if of_database.or(of_volume).is_none() {
        world.data.databases.copy_failing = None;
    } else if world.databases.target_down {
        let why = "it did not answer".to_owned();
        let failing = &mut world.data.databases.copy_failing;
        failing.get_or_insert((now, why));
    } else {
        world.data.databases.copy_failing = None;
        if let Some((nth, place)) = of_database {
            world.data.databases.list[nth].backups[place].copied = site;
        } else if let Some((nth, place)) = of_volume {
            let held = &mut world.data.volumes.list[nth];
            held.backups[place].copied = site;
            let volume = held.name().to_owned();
            crate::volumes::drop_spare(world, &volume);
        }
    }
    let data = &mut world.data.databases;
    // Every night something is no longer kept.
    let failing = (world.databases.keeps_all && data.elsewhere().is_some()).then(|| {
        let why = "it does not let this key delete files".to_owned();
        data.tidying_failing.take().unwrap_or((now, why))
    });
    data.tidying_failing.clone_from(&failing);
    world.data.storage.tidying_failing = failing;
}

/// Tonight's backup of `name`, or why there is none.
fn take_nightly(world: &mut World, name: &str) {
    let Ok(database) = find(world, name) else {
        return;
    };
    let state = if database.is_silent(&world.data) {
        BackupState::Missed(format!("{} was not reporting", database.node))
    } else if database.lost {
        BackupState::Missed(format!("{} does not have its data", database.node))
    } else {
        BackupState::Done
    };
    record(world, name, BackupKind::Nightly, state);
}

/// Everything that is due every night at 03:10, buckets and volumes included.
pub(super) fn nightly(world: &mut World) {
    if world.data.system.holds_back() {
        return;
    }
    let now = world.now();
    let names: Vec<String> = world
        .data
        .databases
        .list
        .iter()
        .filter(|database| !database.is_being_filled())
        .map(|database| database.name.clone())
        .collect();
    for name in names {
        if find(world, &name).is_ok_and(|database| database.nightly) {
            take_nightly(world, &name);
        }
        if let Ok(database) = find_mut(world, &name) {
            let old = expired_backups(&database.backups, now);
            database.backups.retain(|backup| !old.contains(&backup.id));
        }
    }
    world.data.databases.kept.retain(|kept| kept.until > now);
    crate::storage::nightly(world);
    crate::volumes::nightly(world);
}

/// Runs the nightly backups once a new night has begun.
pub(super) fn nightly_if_due(world: &mut World) {
    let night = backup_night(Zone::Faroe, world.now());
    if night > world.databases.last_backup_night {
        world.databases.last_backup_night = night;
        nightly(world);
    }
}

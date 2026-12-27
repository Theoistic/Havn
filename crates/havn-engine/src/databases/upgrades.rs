//! Upgrades to a newer version: the look before one, where the files of a
//! database are, and what becomes of those it leaves behind.
//!
//! Within a series (PostgreSQL 17, MySQL 8.4, Redis 7.4) the new version runs
//! on the same files. From one series to the next they are never converted:
//! a server of the new version is made beside the old one, on a volume of
//! its own, takes over everything the old one holds, and then its place. The
//! old volume is not touched, so there is a way back at every step, and it
//! is kept for a while after. The steps are in `steps::upgrading`.

use std::collections::BTreeSet;
use std::time::Duration;

use havn_services::BACKUPS;
use havn_types::Timestamp;
use havn_ui_contract::data::databases::{BackupKind, OLD_FILES_DAYS, Work};
use havn_ui_contract::data::{Outcome, Receipt};
use serde::{Deserialize, Serialize};

use super::containers::{self, Place, Purpose, Target};
use super::{backups, begin, find, find_mut, plugin, stamp, steps};
use crate::services::{Action, Done, Failure, File};
use crate::world::World;

/// How long after old files could not be removed that is tried again.
const AGAIN_SECS: i64 = 3_600;

/// The folder in a database's directory of backups that its old server
/// writes everything to and its new one reads it from.
pub(super) const HANDED_OVER_DIR: &str = "upgrade";

/// The file in it, inside a container. What does not fit in one goes beside
/// it, see [`handed_over_files`]. Havn's backup of its own data leaves out
/// files with this ending.
pub(super) fn handed_over() -> String {
    format!("{BACKUPS}/{HANDED_OVER_DIR}/all.partial")
}

/// The files of a database from before an upgrade.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct OldFiles {
    database: String,
    volume: String,
    /// When the database left them behind.
    since: Timestamp,
    /// When they go at the latest.
    until: Timestamp,
    /// When Havn last asked for their removal.
    #[serde(skip)]
    tried: Option<Timestamp>,
}

/// Looks at what an upgrade of `name` to version `to` would run into: at
/// once where that is plain, and otherwise with a server of that version.
pub(super) fn check(world: &mut World, name: &str, to: String) -> Outcome {
    let database = find(world, name)?;
    database.may_check_upgrade(&world.data)?;
    let check = database.check_upgrade(&world.data, &to);
    let clear = check.problems.is_empty();
    find_mut(world, name)?.precheck = (!clear).then_some(check);
    if clear {
        begin_beside(world, name, Work::CheckingUpgrade { to });
    }
    Ok(Receipt::silent())
}

/// Upgrades `name` to version `to`.
pub(super) fn upgrade(world: &mut World, name: &str, to: &str) -> Outcome {
    let work = find(world, name)?.may_upgrade(&world.data, to)?;
    begin_beside(world, name, work);
    Ok(Receipt::silent())
}

/// Begins `work`, for which a server of another version is made beside
/// `name`.
fn begin_beside(world: &mut World, name: &str, work: Work) {
    let volume = new_volume(world, name, work.new_version().unwrap_or_default());
    begin(world, name, work);
    steps::start_beside(world, name, volume);
}

/// The name of a new volume, for the files that `version` makes for `name`.
/// It says when: a volume that is there already is never taken for it, and so
/// never removed with it. After a restore of Havn that may be the one that
/// holds the data, and on a server that was away one of a deleted database.
pub(super) fn new_volume(world: &World, name: &str, version: &str) -> String {
    let secs = world.now().as_millis() / 1_000;
    format!("havn-db-{name}_{version}_{secs}")
}

/// The volume the data of `name` is on. An earlier Havn named the first one
/// after the database alone, and did not write it down.
pub(crate) fn volume_of(world: &World, name: &str) -> String {
    let volume = world.databases.volumes.get(name).cloned();
    volume.unwrap_or_else(|| format!("havn-db-{name}"))
}

/// Every volume on `server` that is a database's, or was before an upgrade.
pub(crate) fn volumes(world: &World, server: &str) -> BTreeSet<String> {
    let keep = &world.databases;
    let databases = world.data.databases.list.iter();
    let there = databases.filter(|database| database.node == server);
    let of_one = |name: &str| {
        let old = keep.old_files.iter().filter(|old| old.database == name);
        let progress = keep.progress.get(name);
        let beside = progress.and_then(|progress| progress.volume());
        let mut all: Vec<String> = old.map(|old| old.volume.clone()).collect();
        all.extend(beside.map(str::to_owned));
        all.push(volume_of(world, name));
        all
    };
    there.flat_map(|database| of_one(&database.name)).collect()
}

/// The data of `name` is on the volume `volume` from now on. Returns what is
/// said of the one it leaves behind.
pub(super) fn move_to(world: &mut World, name: &str, volume: String) -> String {
    let now = world.now();
    let until = now.plus(Duration::from_secs(OLD_FILES_DAYS * 86_400));
    let left = volume_of(world, name);
    world.databases.volumes.insert(name.to_owned(), volume);
    let until_words = stamp(world, until);
    let says = find(world, name).map(|database| database.old_files_kept(&left, &until_words));
    world.databases.old_files.push(OldFiles {
        database: name.to_owned(),
        volume: left,
        since: now,
        until,
        tried: None,
    });
    says.unwrap_or_default()
}

/// Removes the files whose time is over: a nightly backup of the new version
/// has worked, or they were kept long enough.
pub(super) fn end_old_files(world: &mut World) {
    let now = world.now();
    let due: Vec<(String, String)> = world
        .databases
        .old_files
        .iter()
        .filter(|old| {
            let Some(database) = world.data.databases.get(&old.database) else {
                return false;
            };
            let backed_up = database.backups.iter().any(|backup| {
                backup.kind == BackupKind::Nightly
                    && backup.state.is_done()
                    && backup.at > old.since
            });
            let waits = old.tried.is_some_and(|at| world.since(at) < AGAIN_SECS);
            (backed_up || old.until <= now) && !waits && world.answers(&database.node)
        })
        .map(|old| (old.database.clone(), old.volume.clone()))
        .collect();
    for (name, volume) in due {
        for old in &mut world.databases.old_files {
            if old.volume == volume {
                old.tried = Some(now);
            }
        }
        let purpose = Purpose::OldFiles {
            volume: volume.clone(),
        };
        let action = Action::DestroyVolume { volume };
        containers::ask(world, &name, Target::Own, purpose, action);
    }
}

/// What came of removing the old files on `volume`.
pub(super) fn old_files_tried(world: &mut World, volume: &str, outcome: &Result<Done, Failure>) {
    match outcome {
        Ok(_) => world.databases.old_files.retain(|old| old.volume != volume),
        Err(failure) => {
            tracing::warn!(%volume, reason = %failure.words(), "could not remove the files from before an upgrade");
        }
    }
}

/// `name` is deleted, and its files from before upgrades with it, unless they
/// `stay_there` on a server that was removed.
pub(super) fn forget_old_files(world: &mut World, name: &str, stay_there: bool) {
    let old_files = std::mem::take(&mut world.databases.old_files);
    let (gone, kept) = old_files.into_iter().partition(|old| old.database == name);
    world.databases.old_files = kept;
    let gone: Vec<OldFiles> = gone;
    if stay_there {
        return;
    }
    for OldFiles { volume, .. } in gone {
        let action = Action::DestroyVolume { volume };
        containers::ask(world, name, Target::Own, Purpose::Chore, action);
    }
}

/// The container of `name` says that it stands at `label`, and Havn has no
/// reason to expect it there: what is written down is older than it, as after
/// a restore of Havn from before an upgrade. The apps use what runs, so the
/// record follows it. Made again by the record, it would be on files from
/// before, or on none.
pub(super) fn found_at(world: &mut World, name: &str, label: &str) {
    let Ok(database) = find(world, name) else {
        return;
    };
    let old = containers::on_record(world, database);
    let kind = database.kind.label();
    let ended = |world: &mut World, text| steps::overtaken(world, name, text);
    match Place::read(label, database.kind) {
        // Only that an upgrade was taken back is not written down.
        Some(found) if found == old => {
            let why = "Havn stopped before it could write down the rest";
            let to = database.work().and_then(Work::new_version);
            let text = database.upgrade_undone(to.unwrap_or_default(), why);
            containers::destroy_target(world, name, Target::Next);
            ended(world, text);
        }
        Some(found) => {
            let mut text = format!(
                "{name} runs {kind} {}, and what Havn had written down was older: {}. That is so after a restore of Havn's own data. Havn goes by what runs now, on the volume {}.",
                found.version, old.version, found.volume
            );
            if found.volume != old.volume {
                text.push_str(&format!(
                    " The files in the volume {} are from before. Remove it on the page of its server when nobody needs them.",
                    old.volume
                ));
            }
            let volumes = &mut world.databases.volumes;
            volumes.insert(name.to_owned(), found.volume);
            if let Ok(database) = find_mut(world, name)
                && found.version != old.version
            {
                database.now_runs(&found.version);
            }
            ended(world, text);
        }
        None => {
            let text = format!(
                "The container of {name} is not the one Havn has written down. It runs {label}, and Havn has {kind} {} on the volume {}. Havn leaves it alone. Remove it by hand if nobody needs it; then Havn makes its own.",
                old.version, old.volume
            );
            if database
                .finished
                .as_ref()
                .is_none_or(|last| last.text != text)
            {
                ended(world, text);
            }
        }
    }
}

/// [`handed_over`] and what goes beside it, for the command in a container of
/// `name` that makes them or reads them. Between two containers on another
/// server they go by way of this one, as backups do.
pub(super) fn handed_over_files(world: &World, name: &str, made: bool) -> Vec<File> {
    let (Ok(database), Some(dir)) = (find(world, name), backups::dir_of(world, name)) else {
        return Vec::new();
    };
    let files = plugin(database.kind).handed_over(&handed_over());
    files
        .into_iter()
        .filter_map(|there| {
            let within = there.strip_prefix(BACKUPS)?.trim_start_matches('/');
            let path = dir.join(within);
            Some(backups::file_at(world, name, path, there, made))
        })
        .collect()
}

/// Asks for what the old server of `name` wrote out to be deleted.
pub(super) fn discard_handed_over(world: &mut World, name: &str) -> Option<u64> {
    let path = backups::dir_of(world, name)?.join(HANDED_OVER_DIR);
    let action = Action::Discard { path };
    Some(containers::ask(
        world,
        name,
        Target::Own,
        Purpose::Step,
        action,
    ))
}

/// The server's clock was ahead: old files are not kept until the time it
/// showed.
pub(super) fn clock_set_back(world: &mut World) {
    let now = world.now();
    let latest = now.plus(Duration::from_secs(OLD_FILES_DAYS * 86_400));
    for old in &mut world.databases.old_files {
        old.since = old.since.min(now);
        old.until = old.until.min(latest);
        old.tried = None;
    }
}

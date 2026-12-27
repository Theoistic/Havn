//! What a step of an operation changes when it has had its time.

use std::time::Duration;

use havn_types::Timestamp;
use havn_ui_core::clock::Clock;
use havn_ui_core::data::Refusal;
use havn_ui_core::data::apps::Restart;
use havn_ui_core::data::databases::{
    BackupKind, Database, Finished, OLD_FILES_DAYS, OLD_PASSWORD_SECS, RestoreTest, Way, Work,
};
use havn_ui_core::format;

use super::{STEP_SECS, backups, find, find_mut, linked, restart};
use crate::World;

/// Ends each step that has run for [`STEP_SECS`].
pub(super) fn advance(world: &mut World) {
    let now = world.now();
    let over: Vec<(String, Work, usize)> = world
        .data
        .databases
        .list
        .iter()
        // A server that says nothing does nothing we can see: wait.
        .filter(|database| !database.is_silent(&world.data))
        .filter_map(|database| {
            let operation = database.operation.as_ref()?;
            let started = *world.databases.step_started.get(&database.name)?;
            (world.since(started) >= STEP_SECS).then(|| {
                (
                    database.name.clone(),
                    operation.work.clone(),
                    operation.step,
                )
            })
        })
        .collect();
    for (name, work, step) in over {
        step_done(world, &name, work, step);
        // The step may have ended the operation, or the database.
        if let Ok(database) = find_mut(world, &name)
            && let Some(operation) = &mut database.operation
            && operation.step == step
        {
            operation.step += 1;
            world.databases.step_started.insert(name, now);
        }
    }
}

fn finish(world: &mut World, name: &str, ok: bool, text: impl Into<String>) {
    let now = world.now();
    if let Ok(database) = find_mut(world, name) {
        database.operation = None;
        database.finished = Some(Finished {
            at: now,
            ok,
            text: text.into(),
        });
    }
}

/// Ends what was under way on the databases that are lost on `server`.
pub(crate) fn end_lost(world: &mut World, server: &str) {
    for (name, why) in world.data.databases.lost_at_work(server) {
        let work = find(world, &name).ok().and_then(Database::work).cloned();
        if let Some(paused) = work.as_ref().and_then(Work::paused) {
            unpause(world, &name, paused);
        }
        finish(world, &name, false, why);
    }
}

/// `step` is an index into [`Work::steps`].
fn step_done(world: &mut World, name: &str, work: Work, step: usize) {
    let last = step + 1 == work.steps().len();
    match work {
        Work::Creating { link, backup } => {
            if step == 3 && backup {
                let _ = backups::take(world, name, BackupKind::Manual);
            }
            if last {
                created(world, name, link, backup);
            }
        }
        Work::Rotating => {
            if step == 0 {
                password_set(world, name);
            }
            if last {
                password_changed(world, name);
            }
        }
        Work::Resizing { to, .. } => {
            if last {
                let memory = format::bytes(to);
                let text = format!("{name} was restarted and has {memory} of memory now.");
                finish(world, name, true, text);
            }
        }
        Work::CheckingUpgrade { to } => {
            if last {
                checked(world, name, &to);
            }
        }
        Work::Upgrading { to, way, paused } => match step {
            0 => compared(world, name, &to),
            1 => backed_up_first(world, name, &to),
            2 if way.pauses() => pause(world, name),
            _ if last => upgraded(world, name, &to, way, &paused),
            _ => {}
        },
        Work::RestoringOver { to, paused } => restoring_over(world, name, to, &paused, step),
        Work::RestoringFrom { from, to } => restoring_beside(world, name, &from, to, step),
        Work::BackingUp => {
            if last {
                backed_up(world, name);
            }
        }
        Work::TestingRestore => {
            if last {
                tested(world, name);
            }
        }
    }
}

fn created(world: &mut World, name: &str, link: Option<String>, backup: bool) {
    let mut text = match link {
        None => format!("{name} is ready."),
        Some(app) if world.data.app(&app).is_none() => {
            format!("{name} is ready. {app} was deleted meanwhile, so nothing was linked.")
        }
        Some(app) if let Err(refusal) = linkable(world, name, &app) => {
            format!("{name} is ready, but not linked. {}", refusal.message)
        }
        Some(app) => {
            if let Ok(database) = find_mut(world, name) {
                database.apps.push(app.clone());
            }
            let restart = restart(world, &app).says("with its address");
            format!("{name} is ready, and {app} {restart}")
        }
    };
    if !backup {
        text.push_str(" It has no backup yet.");
    }
    finish(world, name, true, text);
}

/// Whether `app` can be linked to the new database `name`: it may have got
/// another one while this one was being created.
fn linkable(world: &World, name: &str, app: &str) -> Result<(), Refusal> {
    let database = find(world, name)?;
    world.data.can_link(app, database)
}

fn password_set(world: &mut World, name: &str) {
    let until = world.now().plus(Duration::from_secs(OLD_PASSWORD_SECS));
    if let Ok(database) = find_mut(world, name) {
        database.password = None;
        database.old_password_until = database.kind.keeps_old_password().then_some(until);
    }
    *world
        .databases
        .password_changes
        .entry(name.to_owned())
        .or_default() += 1;
    for app in linked(world, name) {
        restart(world, &app);
    }
}

fn password_changed(world: &mut World, name: &str) {
    let Ok(database) = find(world, name) else {
        return;
    };
    let (apps, idle): (Vec<_>, Vec<_>) = linked(world, name)
        .into_iter()
        .partition(|app| world.data.cluster.of_app(app).next().is_some());
    let mut text = if apps.is_empty() {
        "The password was changed.".to_owned()
    } else {
        format!(
            "The password was changed and {} restarted with it.",
            apps.join(" and ")
        )
    };
    for app in idle {
        text.push_str(&format!(" {app} {}", Restart::NotRunning.says("with it")));
    }
    match database.old_password_until {
        Some(until) => text.push_str(&format!(
            " The old one works until {}.",
            Clock::default().time(until)
        )),
        None => text.push_str(&format!(
            " The old one stopped working at once: {} keeps one password per user.",
            database.kind.label()
        )),
    }
    if let Some(outside) = &database.outside_use {
        text.push_str(&format!(
            " Havn could not tell {outside}: give it the new password."
        ));
    }
    finish(world, name, true, text);
}

fn backed_up(world: &mut World, name: &str) {
    match backups::take(world, name, BackupKind::Manual) {
        Ok(id) => {
            let text = world.data.backup_done(id);
            finish(world, name, true, text);
        }
        Err(why) => finish(
            world,
            name,
            false,
            format!("The backup failed: {why}. The database itself is fine."),
        ),
    }
}

/// The newest backup of `name` that was taken for `kind`.
fn newest_of(world: &World, name: &str, kind: BackupKind) -> u32 {
    find(world, name)
        .ok()
        .and_then(|database| database.backups.iter().find(|backup| backup.kind == kind))
        .map_or(0, |backup| backup.id)
}

// ---- upgrades ----

/// The extensions of the demo's databases that the images Havn offers have.
const IN_THE_IMAGES: [&str; 2] = ["pg_trgm", "pgcrypto"];

/// What an empty server of version `to` cannot give `name`.
fn missing_in(world: &World, name: &str, to: &str) -> Option<String> {
    let database = find(world, name).ok()?;
    let installed = database.extensions.iter();
    let used: Vec<(&str, &str)> = installed
        .filter_map(|extension| extension.split(' ').next())
        .map(|name| (name, database.user.as_str()))
        .collect();
    database.extensions_missing(to, &used, &IN_THE_IMAGES)
}

fn checked(world: &mut World, name: &str, to: &str) {
    let missing = missing_in(world, name, to);
    // The room that the server beside it takes is free again.
    if let Ok(database) = find_mut(world, name) {
        database.operation = None;
    }
    let Ok(database) = find(world, name) else {
        return;
    };
    let mut check = database.check_upgrade(&world.data, to);
    let problem = missing.map(|reason| database.cannot_upgrade(to, &reason));
    check.problems.extend(problem);
    if let Ok(database) = find_mut(world, name) {
        database.precheck = Some(check);
    }
}

fn compared(world: &mut World, name: &str, to: &str) {
    if let Some(why) = missing_in(world, name, to) {
        not_begun(world, name, to, &why);
    }
}

fn backed_up_first(world: &mut World, name: &str, to: &str) {
    if let Err(why) = backups::take(world, name, BackupKind::BeforeUpgrade) {
        not_begun(
            world,
            name,
            to,
            &format!("the backup before it failed: {why}"),
        );
    }
}

fn not_begun(world: &mut World, name: &str, to: &str, why: &str) {
    if let Ok(database) = find(world, name) {
        let text = database.upgrade_not_begun(to, why);
        finish(world, name, false, text);
    }
}

/// The end of an upgrade: it runs `to`, or what was there before again.
fn upgraded(world: &mut World, name: &str, to: &str, way: Way, paused: &[String]) {
    let until = world
        .now()
        .plus(Duration::from_secs(OLD_FILES_DAYS * 86_400));
    let ok = !std::mem::take(&mut world.databases.fail_next_upgrade);
    let Ok(database) = find_mut(world, name) else {
        return;
    };
    let mut text = if ok {
        let steps_down = if way == Way::Copy { 4 } else { 2 };
        database.upgraded(to, STEP_SECS.unsigned_abs() * steps_down)
    } else {
        database.upgrade_undone(to, "it did not answer within 5 minutes")
    };
    if ok && way == Way::Copy {
        let volume = format!("havn-db-{name}_{to}");
        let left = world.databases.volumes.insert(name.to_owned(), volume);
        let left = left.unwrap_or_else(|| format!("havn-db-{name}"));
        if let Ok(database) = find(world, name) {
            let until = Clock::default().stamp(until);
            text.push_str(&format!(" {}", database.old_files_kept(&left, &until)));
        }
    }
    if !paused.is_empty() {
        unpause(world, name, paused);
        text.push_str(" Its apps are out of maintenance.");
    }
    finish(world, name, ok, text);
}

fn tested(world: &mut World, name: &str) {
    let now = world.now();
    let Ok(database) = find_mut(world, name) else {
        return;
    };
    let newest = database
        .backups
        .iter_mut()
        .find(|backup| backup.state.is_done());
    let Some(backup) = newest else {
        return finish(world, name, false, "There was no finished backup to test.");
    };
    // A backup that failed its test before fails it again.
    let ok = backup.tested != Some(false);
    backup.tested = Some(ok);
    let (id, at) = (backup.id, backup.at);
    let note = if ok {
        "The restored copy matched and answered a query."
    } else {
        "A checksum did not match in the restored copy."
    };
    database.restore_test = Some(RestoreTest {
        at: now,
        backup: id,
        ok,
        note: note.to_owned(),
    });
    let text = if ok {
        format!(
            "Backup {id} from {} restores cleanly. Backups from then on can be relied on.",
            Clock::default().stamp(at)
        )
    } else {
        format!("Backup {id} could not be restored cleanly.")
    };
    finish(world, name, ok, text);
}

// ---- restores ----

const PIECE_MISSING: &str = "a piece of the change log is missing";
const BAD_BACKUP: &str =
    "the backup it starts from has a checksum that does not match, as its restore test said";

/// Why the restore of what `name` held at `to` breaks off now, if it does.
fn breaks_off(world: &mut World, name: &str, to: Timestamp) -> Option<&'static str> {
    if std::mem::take(&mut world.databases.fail_next_restore) {
        return Some(PIECE_MISSING);
    }
    let base = find(world, name).ok()?.base_for(to)?;
    (base.tested == Some(false)).then_some(BAD_BACKUP)
}

fn restoring_beside(world: &mut World, name: &str, from: &str, to: Timestamp, step: usize) {
    match step {
        2 => {
            let Some(why) = breaks_off(world, from, to) else {
                return;
            };
            // The half-made copy goes; the original was never touched.
            let list = &mut world.data.databases.list;
            list.retain(|database| database.name != name);
            let text = format!(
                "The restore into {name} broke off: {why}. The half-made copy was removed. {from} itself was never touched."
            );
            let now = world.now();
            if let Ok(source) = find_mut(world, from) {
                source.finished = Some(Finished {
                    at: now,
                    ok: false,
                    text,
                });
            }
        }
        3 => {
            let used = find(world, from).ok().map(|source| source.used);
            if let Ok(copy) = find_mut(world, name)
                && let Some(used) = used
            {
                copy.used = used;
            }
            let text = format!(
                "{name} holds what {from} held on {}. Nothing uses it yet.",
                Clock::default().stamp(to)
            );
            finish(world, name, true, text);
        }
        _ => {}
    }
}

fn restoring_over(world: &mut World, name: &str, to: Timestamp, paused: &[String], step: usize) {
    match step {
        1 => pause(world, name),
        2 => {
            if let Err(why) = backups::take(world, name, BackupKind::Safety) {
                unpause(world, name, paused);
                let text = format!(
                    "The safety backup failed: {why}. Nothing was changed, and its apps are out of maintenance."
                );
                finish(world, name, false, text);
            }
        }
        3 => {
            let Some(why) = breaks_off(world, name, to) else {
                return;
            };
            let when = if why == PIECE_MISSING {
                " while replaying changes"
            } else {
                ""
            };
            unpause(world, name, paused);
            let text = format!(
                "The restore broke off{when}: {why}. {name} was put back from the safety backup taken just before, so it holds what it held then. Its apps are out of maintenance."
            );
            finish(world, name, false, text);
        }
        4 => {
            unpause(world, name, paused);
            let text = format!(
                "{name} now holds what it held on {}. What was in it before is in safety backup {}.",
                Clock::default().stamp(to),
                newest_of(world, name, BackupKind::Safety)
            );
            finish(world, name, true, text);
        }
        _ => {}
    }
}

/// Puts the linked apps in maintenance, and writes down which were not.
fn pause(world: &mut World, name: &str) {
    let mut newly = Vec::new();
    for app in linked(world, name) {
        if let Ok(found) = world.app_mut(&app)
            && !found.maintenance
        {
            found.maintenance = true;
            newly.push(app);
        }
    }
    if let Ok(Database {
        operation: Some(operation),
        ..
    }) = find_mut(world, name)
        && let Some(paused) = operation.work.paused_mut()
    {
        paused.extend(newly);
    }
}

/// Takes the apps that the work on `name` paused out of maintenance again.
fn unpause(world: &mut World, name: &str, paused: &[String]) {
    for app in paused {
        if world.data.databases.leave_to_another(name, app) {
            continue;
        }
        if let Ok(found) = world.app_mut(app) {
            found.maintenance = false;
        }
    }
}

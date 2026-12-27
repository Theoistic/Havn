//! What a step changes when it has ended: well ([`step_done`]) or not
//! ([`failed`]). The words an operation leaves on the page are here too.

use havn_types::{ByteSize, Timestamp};
use havn_ui_contract::data::Refusal;
use havn_ui_contract::data::apps::Restart;
use havn_ui_contract::data::databases::{Finished, RestoreTest, Work};
use havn_ui_contract::data::deploys::DeployState;
use havn_ui_contract::format;

use super::{Progress, Target, go_to, keeps_old, keeps_old_password, progress_of, upgrading};
use crate::databases::links::relink;
use crate::databases::{
    backups, begin, containers, find, find_mut, linked, passwords, plugin, stamp, take_away,
};
use crate::deploys;
use crate::world::World;

/// Ends the operation of `name`, with `text` about how it went.
pub(super) fn finish(world: &mut World, name: &str, ok: bool, text: String) {
    let now = world.now();
    if let Ok(database) = find_mut(world, name) {
        database.operation = None;
        database.finished = Some(Finished { at: now, ok, text });
    }
    world.databases.progress.remove(name);
    // A restore done over after a crash would undo what its apps wrote since.
    world.save_now = true;
}

/// On to the next step.
fn next_step(world: &mut World, name: &str) {
    if let Ok(database) = find_mut(world, name)
        && let Some(operation) = &mut database.operation
    {
        operation.step += 1;
    }
    go_to(world, name, 0);
}

/// Every ask of the step was answered well: what it changes happens now.
pub(super) fn step_done(world: &mut World, name: &str, work: &Work, step: usize) {
    let progress = progress_of(world, name);
    match work {
        Work::CheckingUpgrade { to } | Work::Upgrading { to, .. } if progress.goes_back() => {
            return upgrading::undone(world, name, to, work, step, &progress);
        }
        Work::Rotating if step == 0 => password_set(world, name),
        Work::RestoringOver { paused, .. } if step == 3 => {
            match (&progress.putting_back, &progress.gave_up) {
                (Some(why), Some(reason)) => {
                    return not_put_back(world, name, paused, &progress, (why, reason));
                }
                (Some(why), None) => return put_back(world, name, paused, &progress, why),
                (None, _) => {}
            }
        }
        _ => {}
    }
    if step + 1 < work.steps().len() {
        return next_step(world, name);
    }
    match work {
        Work::Creating { link, backup } => {
            created(world, name, link.as_deref(), *backup, &progress);
        }
        Work::Rotating => password_changed(world, name, &progress),
        Work::Resizing { from, to } => resized(world, name, *from, *to, &progress),
        Work::BackingUp => {
            let id = progress.backup.unwrap_or_default();
            let text = world.data.backup_done(id);
            finish(world, name, true, text);
        }
        Work::TestingRestore => tested(world, name, &progress, Ok(())),
        Work::RestoringFrom { from, to } => restored_beside(world, name, from, *to, &progress),
        Work::RestoringOver { to, paused } => {
            restored_over(world, name, *to, paused, &progress);
        }
        Work::CheckingUpgrade { to } => upgrading::checked(world, name, to, None),
        Work::Upgrading { to, way, paused } => {
            upgrading::upgraded(world, name, to, *way, paused, &progress);
        }
    }
}

/// An ask of the step failed: the operation ends, and leaves things as
/// they were before the step.
pub(super) fn failed(world: &mut World, name: &str, work: &Work, step: usize, reason: String) {
    let progress = progress_of(world, name);
    match work {
        Work::Creating { .. } if step == 3 => {
            // A first backup that did not work does not undo the database.
            if let Some(progress) = world.databases.progress.get_mut(name) {
                progress.first_backup_failed = Some(reason);
            }
            step_done(world, name, work, step);
        }
        Work::Creating { .. } => finish(
            world,
            name,
            false,
            format!(
                "{name} could not be made: {reason}. Havn keeps trying to start it; delete it to stop that."
            ),
        ),
        Work::Rotating => {
            passwords::next_failed(world, name);
            let old = if keeps_old_password(world, name) {
                "The old one still works."
            } else {
                "If the old one no longer works, change it again."
            };
            let text = format!("The password could not be changed: {reason}. {old}");
            finish(world, name, false, text);
        }
        Work::Resizing { from, to } => {
            resize_failed(world, name, *from, *to, progress.putting_back, reason);
        }
        Work::BackingUp => finish(
            world,
            name,
            false,
            format!("The backup failed: {reason}. The database itself is fine."),
        ),
        Work::TestingRestore => tested(world, name, &progress, Err(reason)),
        Work::RestoringFrom { from, .. } => restore_beside_failed(world, name, from, &reason),
        Work::RestoringOver { paused, .. } => {
            restore_over_failed(world, name, step, paused, reason);
        }
        Work::CheckingUpgrade { to } | Work::Upgrading { to, .. } => {
            upgrading::broke_off(world, name, to, reason);
        }
    }
}

// ---- a new database ----

fn created(world: &mut World, name: &str, link: Option<&str>, backup: bool, progress: &Progress) {
    let mut text = match link {
        None => format!("{name} is ready."),
        Some(app) if world.data.app(app).is_none() => {
            format!("{name} is ready. {app} was deleted meanwhile, so nothing was linked.")
        }
        Some(app) => match linkable(world, name, app) {
            Err(refusal) => format!("{name} is ready, but not linked. {}", refusal.message),
            Ok(()) => {
                if let Ok(database) = find_mut(world, name) {
                    database.apps.push(app.to_owned());
                }
                let restart = relink(world, app, &format!("Linked to the database {name}"));
                format!(
                    "{name} is ready, and {app} {}",
                    restart.says("with its address")
                )
            }
        },
    };
    if let Some(why) = &progress.first_backup_failed {
        text.push_str(&format!(" Its first backup failed: {why}."));
    } else if !backup {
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

// ---- a new password ----

/// The linked apps start with the password that was just set.
fn password_set(world: &mut World, name: &str) {
    passwords::next_is_set(world, name);
    let next_deploy = world.next_deploy;
    if let Some(progress) = world.databases.progress.get_mut(name) {
        progress.deploys_from = next_deploy;
    }
    for app in linked(world, name) {
        let restart = relink(world, &app, &format!("The password of {name} was changed"));
        if matches!(restart, Restart::NotRunning | Restart::Refused(_))
            && let Some(progress) = world.databases.progress.get_mut(name)
        {
            progress.not_restarted.insert(app, restart.says("with it"));
        }
    }
}

/// What is said of `app` if its restart with the new password did not work.
/// Any deploy from number `first` on has brought it that password.
fn still_without(world: &World, app: &str, first: u32) -> Option<String> {
    let deploys = world.data.deploys.iter();
    let since = deploys.filter(|deploy| deploy.app == app && deploy.id >= first);
    if since.clone().any(|one| one.state == DeployState::Succeeded) {
        return None;
    }
    let newest = since.max_by_key(|deploy| deploy.id);
    if newest.is_some_and(|deploy| deploy.state.is_active()) {
        return Some("is still restarting with it.".to_owned());
    }
    let why = newest
        .and_then(|deploy| deploy.state.failure())
        .map_or_else(String::new, |why| {
            format!(": {}", why.trim_end_matches('.'))
        });
    Some(format!(
        "was not restarted with it{why}. It has the old password until it is deployed again, or stopped and started."
    ))
}

fn password_changed(world: &mut World, name: &str, progress: &Progress) {
    let Ok(database) = find(world, name) else {
        return;
    };
    let (mut restarted, mut others) = (Vec::new(), String::new());
    let not_running = Restart::NotRunning.says("with it");
    let mut ok = true;
    for app in linked(world, name) {
        let says = progress.not_restarted.get(&app).cloned();
        match says.or_else(|| still_without(world, &app, progress.deploys_from)) {
            Some(says) => {
                ok &= says == not_running;
                others.push_str(&format!(" {app} {says}"));
            }
            None => restarted.push(app),
        }
    }
    let mut text = if restarted.is_empty() {
        "The password was changed.".to_owned()
    } else {
        format!(
            "The password was changed and {} restarted with it.",
            restarted.join(" and ")
        )
    };
    text.push_str(&others);
    match database.old_password_until {
        Some(until) => text.push_str(&format!(
            " The old one works until {}.",
            world.clock().time(until)
        )),
        None => text.push_str(&format!(
            " The old one stopped working at once: {} keeps one password per user.",
            database.kind.label()
        )),
    }
    finish(world, name, ok, text);
}

// ---- a new memory limit ----

fn resized(world: &mut World, name: &str, from: ByteSize, to: ByteSize, progress: &Progress) {
    let (from, to) = (format::bytes(from), format::bytes(to));
    let text = match &progress.putting_back {
        None => format!("{name} was restarted and has {to} of memory now."),
        Some(why) => format!(
            "{name} did not run with {from} of memory: {why}. It was put back and runs with {to} again."
        ),
    };
    finish(world, name, progress.putting_back.is_none(), text);
}

/// `putting_back`: why the first try failed, when this was the way back.
fn resize_failed(
    world: &mut World,
    name: &str,
    from: ByteSize,
    to: ByteSize,
    putting_back: Option<String>,
    reason: String,
) {
    if let Some(why) = putting_back {
        let text = format!(
            "{name} did not run with {} of memory: {why}. Going back to {} failed too: {reason}. Havn keeps trying to start it.",
            format::bytes(from),
            format::bytes(to)
        );
        return finish(world, name, false, text);
    }
    // The same again, back to the memory it ran with.
    if let Ok(database) = find_mut(world, name) {
        database.memory = from;
    }
    begin(world, name, Work::Resizing { from: to, to: from });
    if let Some(progress) = world.databases.progress.get_mut(name) {
        progress.putting_back = Some(reason);
    }
}

// ---- a restore test ----

/// Writes down how a restore test went, and lets the throwaway copy go.
fn tested(world: &mut World, name: &str, progress: &Progress, result: Result<(), String>) {
    containers::destroy_target(world, name, Target::Throwaway);
    let now = world.now();
    let Some(id) = progress.backup else {
        return finish(
            world,
            name,
            false,
            "There was no finished backup to test.".to_owned(),
        );
    };
    let ok = result.is_ok();
    let counted = find(world, name).map_or("", |database| plugin(database.kind).counted());
    let note = match &result {
        Ok(()) => format!(
            "The restored copy answered a query: it holds {} {counted}.",
            progress.held.unwrap_or(0)
        ),
        Err(why) => format!("The restore into a throwaway copy failed: {why}."),
    };
    let Ok(database) = find_mut(world, name) else {
        return;
    };
    let at = database
        .backups
        .iter_mut()
        .find(|backup| backup.id == id)
        .map(|backup| {
            backup.tested = Some(ok);
            backup.at
        });
    database.restore_test = Some(RestoreTest {
        at: now,
        backup: id,
        ok,
        note: note.clone(),
    });
    let from = at.map_or_else(String::new, |at| format!(" from {}", stamp(world, at)));
    finish(
        world,
        name,
        ok,
        if ok {
            format!(
                "Backup {id}{from} restores cleanly. {note} Backups from then on can be relied on."
            )
        } else {
            format!("Backup {id}{from} could not be restored cleanly. {note}")
        },
    );
}

// ---- a restore into a copy ----

fn restored_beside(world: &mut World, name: &str, from: &str, to: Timestamp, progress: &Progress) {
    let used = world.data.databases.get(from).map(|source| source.used);
    if let Ok(copy) = find_mut(world, name)
        && let Some(used) = used
    {
        copy.used = used;
    }
    // The copied dump has done its work.
    if let Some(id) = progress.backup {
        backups::discard_file(world, name, id);
    }
    let text = format!(
        "{name} holds what {from} held on {}. Nothing uses it yet.",
        stamp(world, to)
    );
    finish(world, name, true, text);
}

/// The half-made copy goes; the original was never touched.
fn restore_beside_failed(world: &mut World, name: &str, from: &str, reason: &str) {
    containers::destroy(world, name);
    backups::discard_all(world, name);
    take_away(world, name);
    let now = world.now();
    if let Ok(source) = find_mut(world, from) {
        source.finished = Some(Finished {
            at: now,
            ok: false,
            text: format!(
                "The restore into {name} broke off: {reason}. The half-made copy was removed. {from} itself was never touched."
            ),
        });
    }
}

// ---- a restore over the live data ----

fn restored_over(
    world: &mut World,
    name: &str,
    to: Timestamp,
    paused: &[String],
    progress: &Progress,
) {
    let mut paused = paused.to_vec();
    paused.extend(
        world
            .databases
            .left_stopped
            .remove(name)
            .unwrap_or_default(),
    );
    let apps = unpause(world, name, &paused, "restore");
    let mut text = format!(
        "{name} now holds what it held on {}. What was in it before is in safety backup {}.",
        stamp(world, to),
        progress.safety.unwrap_or_default()
    );
    if !paused.is_empty() {
        text.push(' ');
        text.push_str(&apps);
    }
    finish(world, name, true, text);
}

/// The restore broke off, and the database holds what it held before.
fn put_back(world: &mut World, name: &str, paused: &[String], progress: &Progress, why: &str) {
    let apps = unpause(world, name, paused, "restore");
    let safety = progress.safety.unwrap_or_default();
    let how = if keeps_old(world, name, safety) {
        format!(
            "What was there is kept until all of a restore is done, so {name} still holds what it held before."
        )
    } else {
        format!(
            "{name} was put back from the safety backup taken just before, so it holds what it held then."
        )
    };
    let text = format!("The restore broke off: {why}. {how} {apps}");
    finish(world, name, false, text);
}

fn restore_over_failed(
    world: &mut World,
    name: &str,
    step: usize,
    paused: &[String],
    reason: String,
) {
    if step != 3 {
        let apps = unpause(world, name, paused, "restore");
        let why = match step {
            0 => format!("The restore did not begin: {reason}."),
            1 => format!("The linked apps could not be stopped: {reason}."),
            _ => format!("The safety backup failed: {reason}."),
        };
        let text = format!("{why} Nothing was changed. {apps}");
        return finish(world, name, false, text);
    }
    // The step starts over, with the safety backup. If that is what failed,
    // all that is left to do is to write it down.
    if let Some(progress) = world.databases.progress.get_mut(name) {
        if progress.putting_back.is_none() {
            progress.putting_back = Some(reason);
        } else {
            progress.gave_up = Some(reason);
        }
        progress.go_to(0);
    }
}

/// The restore broke off because of `why`, and putting back what was there
/// because of `reason`.
fn not_put_back(
    world: &mut World,
    name: &str,
    paused: &[String],
    progress: &Progress,
    (why, reason): (&str, &str),
) {
    let text = format!(
        "The restore broke off: {why}, and putting back safety backup {} failed too: {reason}. Its apps stay stopped. Restore that backup over {name} once the cause is fixed, and they start again.",
        progress.safety.unwrap_or_default()
    );
    end_waiting_deploys(world, name);
    let left = &mut world.databases.left_stopped;
    left.entry(name.to_owned())
        .or_default()
        .extend_from_slice(paused);
    finish(world, name, false, text);
}

/// Ends the deploys that waited for the restore over `name`. They would
/// start its apps on a database that is not as it should be.
fn end_waiting_deploys(world: &mut World, name: &str) {
    let reason = format!(
        "The restore over {name}, which it waited for, failed, and {name} could not be put back as it was"
    );
    deploys::end_waiting(world, &linked(world, name), &reason);
}

/// Lets the apps that `work` on `name` stopped run again, and says which.
pub(super) fn unpause(world: &mut World, name: &str, paused: &[String], work: &str) -> String {
    if paused.is_empty() {
        return "No app had to be stopped for it.".to_owned();
    }
    let (mut started, mut waiting) = (Vec::new(), Vec::new());
    for app in paused {
        if world.data.databases.leave_to_another(name, app) {
            waiting.push(app.as_str());
        } else if let Ok(found) = world.app_mut(app) {
            found.stopped = false;
            started.push(app.as_str());
        }
    }
    let mut said = Vec::new();
    if !started.is_empty() {
        let were = if started.len() == 1 { "was" } else { "were" };
        said.push(format!(
            "{} {were} stopped during the {work} and started again after.",
            started.join(" and ")
        ));
    }
    if !waiting.is_empty() {
        said.push(format!(
            "{} waits for the work on another database.",
            waiting.join(" and ")
        ));
    }
    said.join(" ")
}

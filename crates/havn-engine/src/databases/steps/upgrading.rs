//! The steps of an upgrade and of the look before one, and how they end.
//!
//! Until the new version has answered as the database itself, and holds what
//! the old one held, any failure, and a restart of Havn at a moment it cannot
//! go on from, puts back what was there: the old version on the old files,
//! with its apps. Havn goes on trying that until it works, and the apps wait.

use std::time::Duration;

use havn_ui_contract::data::databases::{BackupKind, Database, Way, Work};

use super::endings::{finish, unpause};
use super::{Ask, Next, Progress, Target, progress_of, set_trouble};
use crate::databases::{backups, containers, find, find_mut, plugin, upgrades};
use crate::services::{Done, Failure};
use crate::world::World;

/// How long after the old version did not start that is tried again.
const AGAIN: Duration = Duration::from_secs(30);
/// How many indexes that could not be built are named at most.
const NAMED: usize = 5;

/// An empty server of the next version comes up beside the database. Before
/// anything is removed, the database is looked at: where it runs elsewhere
/// than is written down, that may be on the very volume to remove.
const TRIAL: [Ask; 4] = [
    Ask::Ensure(Target::Own),
    Ask::Clear(Target::Next),
    Ask::Ensure(Target::Next),
    Ask::Ready(Target::Next),
];
/// It has what the database uses.
const COMPARE: [Ask; 2] = [Ask::Extensions, Ask::ExtensionsThere];

/// The database was not touched, and the server beside it goes.
const LET_BE: [Ask; 3] = [
    Ask::Ensure(Target::Own),
    Ask::Discard,
    Ask::Remove(Target::Next),
];

pub(super) fn plan_check(step: usize, progress: &Progress) -> Vec<Ask> {
    match step {
        _ if progress.goes_back() => LET_BE.to_vec(),
        0 => TRIAL.to_vec(),
        1 => [COMPARE.as_slice(), &[Ask::Clear(Target::Next)]].concat(),
        _ => Vec::new(),
    }
}

/// The step at which an upgrade first touches the database's own container.
fn first_touch(way: Way) -> usize {
    match way {
        Way::Restart => 2,
        Way::Rebuild | Way::Copy => 3,
    }
}

pub(super) fn plan(way: Way, step: usize, progress: &Progress) -> Vec<Ask> {
    use Target::{Alone, Next, Own};
    if progress.goes_back() {
        return plan_back(way, step, progress);
    }
    match (way, step) {
        (Way::Copy, 0) => [TRIAL.as_slice(), &COMPARE].concat(),
        // Nothing will be loaded into it.
        (_, 0) => [TRIAL.as_slice(), &COMPARE, &[Ask::Clear(Next)]].concat(),
        (_, 1) => vec![Ask::Dump(BackupKind::BeforeUpgrade)],

        (Way::Restart, 2) => vec![Ask::TakePlace, Ask::Replace(Own)],
        (Way::Restart, 3) => vec![Ask::Ready(Own), Ask::Prepare(Own)],

        (Way::Rebuild, 2) => vec![Ask::Pause, Ask::WaitStopped, Ask::TakePlace],
        // Through an index in the wrong order an app would miss rows, and
        // write some a second time. So none reaches it before.
        (Way::Rebuild, 3) => vec![Ask::Replace(Alone), Ask::Ready(Alone), Ask::Refit(Alone)],
        (Way::Rebuild, 4) => {
            let mut asks = vec![Ask::Replace(Own), Ask::Ready(Own), Ask::Prepare(Own)];
            // Nothing is left to do, unless the old version was on the files
            // again meanwhile, and that was lost in a crash.
            if progress.not_rebuilt.is_empty() {
                asks.push(Ask::Refit(Own));
            }
            asks
        }

        (Way::Copy, 2) => vec![Ask::Pause, Ask::WaitStopped],
        (Way::Copy, 3) => vec![
            Ask::Replace(Alone),
            Ask::Ready(Alone),
            Ask::Weigh(Alone),
            Ask::HandOver,
        ],
        // It starts again with all of that, as it will in the old one's place.
        (Way::Copy, 4) => vec![Ask::TakeOver, Ask::Replace(Next), Ask::Ready(Next)],
        // What was written out takes as much room as the rest, and is not
        // needed any more.
        (Way::Copy, 5) => vec![Ask::Prepare(Next), Ask::Weigh(Next), Ask::Discard],
        (Way::Copy, 6) => vec![
            Ask::Remove(Next),
            Ask::TakePlace,
            Ask::Replace(Own),
            Ask::Ready(Own),
            Ask::Prepare(Own),
            Ask::Weigh(Own),
        ],
        _ => Vec::new(),
    }
}

/// What puts back what was there before. New files stay until that is done
/// and written down, see [`undone`]: until then they may be all that a crash
/// leaves.
fn plan_back(way: Way, step: usize, progress: &Progress) -> Vec<Ask> {
    use Target::{Alone, Next, Own};
    if step < first_touch(way) {
        return LET_BE.to_vec();
    }
    // One that took too long to answer may only need more time.
    let started = |target| {
        if progress.stuck {
            Ask::Ensure(target)
        } else {
            Ask::Replace(target)
        }
    };
    match way {
        Way::Restart => vec![started(Own), Ask::Ready(Own)],
        // Some indexes may suit the new version already.
        Way::Rebuild => vec![
            started(Alone),
            Ask::Ready(Alone),
            Ask::Refit(Alone),
            Ask::Replace(Own),
            Ask::Ready(Own),
        ],
        // Room first: a full disk may be what broke it off, and the old
        // version has to start on it.
        Way::Copy => vec![
            Ask::Discard,
            Ask::Remove(Next),
            started(Own),
            Ask::Ready(Own),
        ],
    }
}

/// Whether an answer to one of an upgrade's own asks is what it waited for.
pub(super) fn judge(
    world: &mut World,
    name: &str,
    ask: Ask,
    progress: &Progress,
    outcome: &Result<Done, Failure>,
) -> Next {
    let checked = containers::checked(world, name, outcome);
    let lines = |done: &Done| {
        let lines = done.stdout.lines().filter(|line| !line.trim().is_empty());
        lines.map(str::to_owned).collect::<Vec<_>>()
    };
    let Ok(database) = find(world, name) else {
        return Next::Ok;
    };
    let mut kept = progress.clone();
    match (ask, checked) {
        // The database runs, and what is wrong is said with that.
        (Ask::Refit(_), Err(why)) => kept.not_rebuilt = vec![format!("{}: {why}", database.user)],
        (Ask::Refit(_), Ok(done)) => kept.not_rebuilt = lines(done),
        (_, Err(why)) => return Next::Fail(why),
        (Ask::TakeOver, Ok(done)) => kept.left_out = lines(done),
        (Ask::Extensions, Ok(done)) => {
            let used = done.stdout.lines().filter_map(|line| line.split_once('\t'));
            kept.extensions = used
                .map(|(name, within)| (name.to_owned(), within.to_owned()))
                .collect();
        }
        (Ask::ExtensionsThere, Ok(done)) => {
            let there: Vec<&str> = done.stdout.lines().map(str::trim).collect();
            let used = progress.extensions.iter();
            let used: Vec<(&str, &str)> = used
                .map(|(name, within)| (name.as_str(), within.as_str()))
                .collect();
            let to = database.work().and_then(Work::new_version);
            let missing = database.extensions_missing(to.unwrap_or_default(), &used, &there);
            return missing.map_or(Next::Ok, Next::Fail);
        }
        (Ask::Weigh(target), Ok(done)) => match weighed(database, target, progress, done) {
            Ok(holds) => kept.held = Some(holds),
            Err(why) => return Next::Fail(why),
        },
        (_, Ok(_)) => {}
    }
    world.databases.progress.insert(name.to_owned(), kept);
    Next::Ok
}

/// How much `target` holds, by what it printed. The new version is held to
/// what the old one held, beside it and in its place.
fn weighed(
    database: &Database,
    target: Target,
    progress: &Progress,
    done: &Done,
) -> Result<u64, String> {
    let holds = done.stdout.trim().parse::<u64>();
    let holds = holds.map_err(|_| "it did not say how much it holds".to_owned())?;
    match progress.held {
        Some(held) if target != Target::Alone && held != holds => Err(format!(
            "the new version holds {holds} {} after it took over {held}",
            plugin(database.kind).counted()
        )),
        _ => Ok(holds),
    }
}

/// Writes down what a look at an upgrade to `to` found. `reason`: what the
/// server of that version stood in the way with.
pub(super) fn checked(world: &mut World, name: &str, to: &str, reason: Option<&str>) {
    // The room that the server beside it took is free again.
    if let Ok(database) = find_mut(world, name) {
        database.operation = None;
    }
    world.databases.progress.remove(name);
    let Ok(database) = find(world, name) else {
        return;
    };
    let mut check = database.check_upgrade(&world.data, to);
    check
        .problems
        .extend(reason.map(|reason| database.cannot_upgrade(to, reason)));
    if let Ok(database) = find_mut(world, name) {
        database.precheck = Some(check);
    }
}

/// Something failed: what was there before is put back, and `undone` says
/// so. Where that fails as well, it is tried again until it works. The apps
/// are not started before: the container that is there may be the new
/// version's, and what they wrote to it would be lost.
pub(super) fn broke_off(world: &mut World, name: &str, to: &str, reason: String) {
    world.save_now = true;
    let again_at = world.now().plus(AGAIN);
    let Some(progress) = world.databases.progress.get_mut(name) else {
        return;
    };
    progress.go_to(0);
    let Some(why) = progress.putting_back.clone() else {
        progress.putting_back = Some(reason);
        progress.left_place = std::mem::take(&mut progress.taken_place);
        return;
    };
    progress.stuck = true;
    progress.again_at = Some(again_at);
    let backup = progress.backup.unwrap_or_default();
    if let Ok(database) = find_mut(world, name) {
        let trouble = database.upgrade_stuck(to, &why, &reason, backup);
        set_trouble(world, name, Some(trouble));
    }
}

/// What was there before an upgrade, or before a look at one, is back.
pub(super) fn undone(
    world: &mut World,
    name: &str,
    to: &str,
    work: &Work,
    step: usize,
    progress: &Progress,
) {
    let why = progress.putting_back.as_deref().unwrap_or_default();
    containers::destroy_target(world, name, Target::Next);
    let Work::Upgrading { way, .. } = work else {
        return checked(world, name, to, Some(why));
    };
    let apps = started_again(world, name, work);
    let Ok(database) = find(world, name) else {
        return;
    };
    let mut text = if step == 1 {
        database.upgrade_not_begun(to, &format!("the backup before it failed: {why}"))
    } else if step < first_touch(*way) {
        database.upgrade_not_begun(to, why)
    } else {
        database.upgrade_undone(to, why)
    };
    text.push_str(&not_rebuilt(database, &progress.not_rebuilt));
    text.push_str(&apps);
    finish(world, name, false, text);
}

/// The database runs `to`.
pub(super) fn upgraded(
    world: &mut World,
    name: &str,
    to: &str,
    way: Way,
    paused: &[String],
    progress: &Progress,
) {
    let down = progress.down_since.map_or(0, |since| world.since(since));
    let Ok(database) = find_mut(world, name) else {
        return;
    };
    let mut text = database.upgraded(to, down.unsigned_abs());
    if !progress.left_out.is_empty() {
        let names = progress.left_out.join(" and ");
        text.push_str(&format!(
            " It does not take what was set for {names}, which was left out."
        ));
    }
    text.push_str(&not_rebuilt(database, &progress.not_rebuilt));
    if way == Way::Copy
        && let Some(volume) = &progress.volume
    {
        text.push(' ');
        text.push_str(&upgrades::move_to(world, name, volume.clone()));
    }
    if !paused.is_empty() {
        text.push(' ');
        text.push_str(&unpause(world, name, paused, "upgrade"));
    }
    finish(world, name, true, text);
}

/// What is said, after a space, of indexes that could not be built again:
/// `failed` has the database inside and the reason for each.
fn not_rebuilt(database: &Database, failed: &[String]) -> String {
    let mut within: Vec<&str> = failed
        .iter()
        .filter_map(|line| Some(line.split_once(": ")?.0))
        .collect();
    within.dedup();
    let Some((first, others)) = within.split_first() else {
        return String::new();
    };
    let named: Vec<&str> = failed.iter().take(NAMED).map(String::as_str).collect();
    let mut named = named.join("; ");
    if failed.len() > NAMED {
        named.push_str(&format!("; and {} more", failed.len() - NAMED));
    }
    let run = format!(
        "docker exec {}",
        containers::runtime_name(&database.name, Target::Own)
    );
    let user = &database.user;
    let mut text = format!(
        " Not all its indexes could be built again for the way this version sorts text, and until they are it may miss rows: {named}. If a row is there twice that must not be, remove one of the two first. Then run {run} reindexdb -U {user} -d \"{first}\" and {run} psql -U {user} -d \"{first}\" -c 'alter database \"{first}\" refresh collation version'."
    );
    if !others.is_empty() {
        text.push_str(&format!(" Do the same for {}.", others.join(" and ")));
    }
    text
}

/// The operation of `name` is over, because the record of it is older than
/// what runs, or its data is lost, as `text` says.
pub(crate) fn overtaken(world: &mut World, name: &str, mut text: String) {
    let work = find(world, name).ok().and_then(Database::work).cloned();
    if let Some(work) = work {
        text.push_str(&started_again(world, name, &work));
    }
    let progress = progress_of(world, name);
    for id in progress.backup.into_iter().chain(progress.safety) {
        backups::cut_off(world, name, id);
    }
    finish(world, name, false, text);
}

/// `name` is deleted. Its upgrade may still try to take it back. On a server
/// that was removed, what that made `stays_there`.
pub(crate) fn abandon(world: &mut World, name: &str, stays_there: bool) {
    let work = find(world, name).ok().and_then(Database::work).cloned();
    if let Some(work) = work {
        started_again(world, name, &work);
        if !stays_there {
            containers::destroy_target(world, name, Target::Next);
        }
    }
}

/// Lets the apps that an upgrade or a restore stopped run again, and says so
/// after a space, if there are any.
fn started_again(world: &mut World, name: &str, work: &Work) -> String {
    let during = match work {
        Work::RestoringOver { .. } => "restore",
        _ => "upgrade",
    };
    match work.paused() {
        Some(paused) if !paused.is_empty() => {
            format!(" {}", unpause(world, name, paused, during))
        }
        _ => String::new(),
    }
}

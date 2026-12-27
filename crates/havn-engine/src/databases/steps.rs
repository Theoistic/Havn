//! The things that take a while and that a database does one of at a
//! time: being made, a new password, a new memory limit, a backup, a
//! restore, a restore test, an upgrade.
//!
//! Each step of an operation (the steps the page lists, from
//! [`Work::steps`]) is a short list of [`Ask`]s carried out in order: make
//! sure a container runs, wait until it answers, run a command in it. A
//! step ends when the last of its asks has been answered well; what the
//! step changes in the record happens then ([`step_done`]), so a failure
//! leaves everything as it was before that step ([`failed`]). Both are in
//! `endings`, and those of an upgrade in `upgrading`.
//!
//! How far an operation has got is kept on disk. Requests to the runtime
//! are not, so after a restart a step whose request was out is recognised:
//! one that can safely be asked again is. Any other may still be carried
//! out in the container. A step that begins by making that container again
//! is done over; any other ends the operation as failed, saying that Havn
//! restarted during it.

mod endings;
mod upgrading;

use std::collections::BTreeMap;
use std::time::Duration;

use havn_services::{Exec, Instance, ServicePlugin};
use havn_types::Timestamp;
use havn_ui_contract::data::cluster::ContainerState;
use havn_ui_contract::data::databases::{BackupKind, BackupState, Work};
use serde::{Deserialize, Serialize};

use self::endings::{failed, step_done};
pub(super) use self::upgrading::{abandon, overtaken};
use super::backups::{self, file_in_container, file_on_host};
use super::containers::{self, Purpose, Target};
use super::{find, find_mut, linked, passwords, plugin, upgrades};
use crate::copies::dumps::{self, Here, Of};
use crate::services::{Action, Done, Failure, File, Report};
use crate::world::World;

/// How long a database's server has to start answering, image pull aside.
const START_TIMEOUT_SECS: i64 = 300;
/// How long the apps of a restore over the live data have to stop.
const STOP_TIMEOUT_SECS: i64 = 120;
/// How long a step waits for the state to be saved before what must not go
/// out until then. After that it says so, or is given up.
const SAVE_TIMEOUT_SECS: i64 = 60;
const NOT_SAVED: &str =
    "Havn could not write down how far it is, as when the disk of its data directory is full";
/// How long a change of password waits for its apps to restart.
const DEPLOYS_TIMEOUT_SECS: i64 = 900;

/// How far an operation has got, kept on disk.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct Progress {
    /// When the current ask was first put, for those that do not wait for
    /// ever.
    #[serde(default)]
    ask_started: Option<Timestamp>,
    /// Which of the step's asks is next.
    sub: usize,
    /// The current ask went to the runtime and has not been answered.
    asked: bool,
    /// The ticket of that request. Not kept: a restart loses it.
    #[serde(skip)]
    ticket: Option<u64>,
    /// When to ask again, for an ask that waits for something.
    #[serde(skip)]
    again_at: Option<Timestamp>,
    /// The volume of the server that an upgrade, or a look at one, makes
    /// beside the database.
    #[serde(default)]
    volume: Option<String>,
    /// The backup this operation took, or restores from.
    backup: Option<u32>,
    /// The safety backup of a restore over the live data.
    safety: Option<u32>,
    /// How much a restored copy holds: tables, or keys.
    #[serde(default)]
    held: Option<u64>,
    /// Why the first backup of a new database did not work.
    first_backup_failed: Option<String>,
    /// Why a restore over the live data, a new memory limit or an upgrade did
    /// not work, while what was there before is put back.
    putting_back: Option<String>,
    /// That did not work either, at least once.
    #[serde(default)]
    stuck: bool,
    /// Why what a restore over the live data replaced cannot be put back:
    /// that is how it ends.
    #[serde(default)]
    gave_up: Option<String>,
    /// The database itself runs the version it is upgraded to.
    #[serde(default)]
    taken_place: bool,
    /// It did when the upgrade began to be taken back, so its container may
    /// still be there.
    #[serde(default)]
    left_place: bool,
    /// Since when nothing can use the database, during an upgrade.
    #[serde(default)]
    down_since: Option<Timestamp>,
    /// The extensions that are installed, each with the database inside that
    /// has it.
    #[serde(default)]
    extensions: Vec<(String, String)>,
    /// The settings that the next version does not take.
    #[serde(default)]
    left_out: Vec<String>,
    /// The databases inside whose indexes could not all be built again, each
    /// with the reason.
    #[serde(default)]
    not_rebuilt: Vec<String>,
    /// The apps a new password did not restart, and what is said of each.
    #[serde(default)]
    not_restarted: BTreeMap<String, String>,
    /// The number of the first deploy whose containers get the new password.
    #[serde(default)]
    deploys_from: u32,
}

impl Progress {
    /// Goes to the ask number `sub` of the step, which has yet to be put.
    fn go_to(&mut self, sub: usize) {
        self.sub = sub;
        self.asked = false;
        self.ask_started = None;
        self.again_at = None;
    }

    /// The server's clock was ahead: the step began now at the latest, and
    /// waits for nothing before its next try.
    pub(super) fn clock_set_back(&mut self, now: Timestamp) {
        self.ask_started = self.ask_started.min(Some(now));
        self.again_at = None;
    }

    /// The backup this operation took, or restores from.
    pub(super) fn backup(&self) -> Option<u32> {
        self.backup
    }

    /// The volume of the server that is made beside the database.
    pub(super) fn volume(&self) -> Option<&str> {
        self.volume.as_deref()
    }

    pub(super) fn has_taken_place(&self) -> bool {
        self.taken_place
    }

    pub(super) fn has_left_place(&self) -> bool {
        self.left_place
    }

    pub(super) fn goes_back(&self) -> bool {
        self.putting_back.is_some()
    }

    /// The backup a dump of `kind` was asked to fill.
    fn dumped(&self, kind: BackupKind) -> Option<u32> {
        if kind == BackupKind::Safety {
            self.safety
        } else {
            self.backup
        }
    }
}

/// One thing a step asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ask {
    /// The container runs.
    Ensure(Target),
    /// The container is made again, so that a changed limit or a restored
    /// dump takes effect and no command an earlier ask left behind in it
    /// goes on.
    Replace(Target),
    /// The server in it answers. Asked again until it does.
    Ready(Target),
    /// The database and its user are there.
    Prepare(Target),
    Dump(BackupKind),
    /// The backup of [`Progress::backup`] is restored into it.
    Restore(Target),
    /// The database gets back what it held before the restore: what that kept
    /// of it, or the safety backup.
    PutBack,
    /// What the restore kept for that is deleted.
    Settle,
    /// The state on disk says that the operation has got this far, so a Havn
    /// that starts again does not do over what came before.
    WriteDown,
    /// It answers a query: how much it holds.
    Count(Target),
    /// The backup it restores from is on this server: it may be at the
    /// backup target only, after a restore of Havn on a new server.
    Bring,
    /// The backup a copy starts from is copied into the copy's directory.
    Fetch,
    SetPassword,
    /// The linked apps are stopped.
    Pause,
    /// Their containers are gone.
    WaitStopped,
    /// The linked apps' deploys with the new password are over.
    WaitDeploys,
    /// The container is gone, and its volume stays.
    Remove(Target),
    /// The container is gone, and its volume with it.
    Clear(Target),
    /// Which extensions the database has, at this moment.
    Extensions,
    /// The server of the next version could install all of those.
    ExtensionsThere,
    /// How much it holds that lasts. What the database held is written down,
    /// and the next one must hold as much.
    Weigh(Target),
    /// Everything the database holds is written out for the next version.
    HandOver,
    /// The next version takes that in.
    TakeOver,
    /// What was written out is deleted.
    Discard,
    /// The container of the database is the next version's from here on.
    TakePlace,
    /// The server in it has seen to files that another version left.
    Refit(Target),
}

impl Ask {
    /// Whether it can be asked again after a restart cut its answer off.
    fn repeatable(self) -> bool {
        !matches!(
            self,
            Ask::Dump(_)
                | Ask::Restore(_)
                | Ask::PutBack
                | Ask::HandOver
                | Ask::TakeOver
                | Ask::Refit(_)
        )
    }

    /// How long its command may take before it counts as stuck.
    fn limit(self) -> Duration {
        match self {
            Ask::Dump(_)
            | Ask::Restore(_)
            | Ask::PutBack
            | Ask::HandOver
            | Ask::TakeOver
            | Ask::Refit(_) => containers::COPY_LIMIT,
            _ => Duration::from_secs(START_TIMEOUT_SECS.unsigned_abs()),
        }
    }
}

/// What a step asks for, in order. `at_start`: a restored dump is taken up
/// when the server starts again.
fn plan(work: &Work, step: usize, progress: &Progress, at_start: bool) -> Vec<Ask> {
    use Target::{Own, Throwaway};
    let taken_up = |target| {
        let asks = [Ask::Replace(target), Ask::Ready(target)];
        asks.into_iter().filter(move |_| at_start)
    };
    match (work, step) {
        (Work::CheckingUpgrade { .. }, _) => upgrading::plan_check(step, progress),
        (Work::Upgrading { way, .. }, _) => upgrading::plan(*way, step, progress),
        (Work::Creating { .. }, 1) => vec![Ask::Ensure(Own), Ask::Ready(Own)],
        (Work::Creating { .. }, 2) => vec![Ask::Prepare(Own)],
        (Work::Creating { backup: true, .. }, 3) => vec![Ask::Dump(BackupKind::Manual)],
        (Work::Rotating, 0) => vec![Ask::SetPassword],
        (Work::Rotating, 1) => vec![Ask::WaitDeploys],
        (Work::Resizing { .. }, 0) => vec![Ask::Replace(Own)],
        (Work::Resizing { .. }, 1) => vec![Ask::Ready(Own)],
        (Work::BackingUp, 0) => vec![Ask::Dump(BackupKind::Manual)],
        // The apps run on until the backup is here, however long that takes.
        (Work::TestingRestore | Work::RestoringOver { .. }, 0) => vec![Ask::Bring],
        (Work::TestingRestore, 1) => [
            Ask::Ensure(Throwaway),
            Ask::Ready(Throwaway),
            Ask::Restore(Throwaway),
        ]
        .into_iter()
        .chain(taken_up(Throwaway))
        .collect(),
        (Work::TestingRestore, 2) => vec![Ask::Count(Throwaway)],
        (Work::RestoringFrom { .. }, 1) => vec![Ask::Bring, Ask::Fetch],
        (Work::RestoringFrom { .. }, 2) => [
            Ask::Ensure(Own),
            Ask::Ready(Own),
            Ask::Prepare(Own),
            Ask::Restore(Own),
        ]
        .into_iter()
        .chain(taken_up(Own))
        .collect(),
        (Work::RestoringFrom { .. }, 3) => vec![Ask::Count(Own)],
        (Work::RestoringOver { .. }, 1) => vec![Ask::Pause, Ask::WaitStopped],
        // Nothing is changed before the safety backup is on record. However
        // the restore ends after that, the apps do not write to what a restart
        // would restore over once more.
        (Work::RestoringOver { .. }, 2) => vec![Ask::Dump(BackupKind::Safety), Ask::WriteDown],
        (Work::RestoringOver { .. }, 3) if progress.gave_up.is_some() => vec![Ask::WriteDown],
        (Work::RestoringOver { .. }, 3) => {
            let put_in = match progress.putting_back {
                Some(_) => Ask::PutBack,
                None => Ask::Restore(Own),
            };
            let asks = [Ask::Replace(Own), Ask::Ready(Own), put_in];
            let asks = asks.into_iter().chain(taken_up(Own));
            asks.chain([Ask::WriteDown]).collect()
        }
        (Work::RestoringOver { .. }, 4) => vec![Ask::Settle],
        _ => Vec::new(),
    }
}

/// What came of asking.
enum Next {
    /// A request went to the runtime; its answer is awaited.
    Asked(u64),
    /// Done already.
    Ok,
    /// Not yet: look again in a second.
    Again,
    Fail(String),
}

/// Moves the operation of `name` on as far as it can go now.
pub(super) fn advance(world: &mut World, name: &str) {
    // A server that says nothing does nothing we can see, and nobody would
    // answer for one that was removed: wait. Nor does that time count.
    let gave_up = progress_of(world, name).gave_up.is_some();
    if !gave_up && !find(world, name).is_ok_and(|database| world.answers(&database.node)) {
        if let Some(progress) = world.databases.progress.get_mut(name) {
            progress.ask_started = None;
        }
        return;
    }
    loop {
        let Some((work, step, started)) = current(world, name) else {
            return;
        };
        let progress = world
            .databases
            .progress
            .entry(name.to_owned())
            .or_default()
            .clone();
        if let Some(ticket) = progress.ticket {
            if world.since(started) >= SAVE_TIMEOUT_SECS && world.is_unsaved_request(ticket) {
                cannot_write_down(world, name, &work, ticket);
            }
            return;
        }
        if progress.again_at.is_some_and(|at| at > world.now()) {
            return;
        }
        let asks = plan(&work, step, &progress, at_start(world, name));
        let Some(&ask) = asks.get(progress.sub) else {
            step_done(world, name, &work, step);
            continue;
        };
        if progress.asked && !ask.repeatable() {
            // Its answer was lost when Havn restarted.
            if matches!(asks[0], Ask::Replace(_)) {
                go_to(world, name, 0);
                continue;
            }
            if let Ask::Dump(kind) = ask
                && let Some(id) = progress.dumped(kind)
            {
                backups::cut_off(world, name, id);
            }
            failed(
                world,
                name,
                &work,
                step,
                "Havn restarted during this step".to_owned(),
            );
            return;
        }
        let next = issue(world, name, &work, ask, started);
        let again = world.now().plus(Duration::from_secs(1));
        let progress = world.databases.progress.entry(name.to_owned()).or_default();
        progress.again_at = None;
        match next {
            Next::Asked(ticket) => {
                progress.ticket = Some(ticket);
                progress.asked = true;
                return;
            }
            Next::Ok => progress.go_to(progress.sub + 1),
            Next::Again => {
                progress.again_at = Some(again);
                return;
            }
            Next::Fail(reason) => {
                failed(world, name, &work, step, reason);
                return;
            }
        }
    }
}

/// The request `ticket` of `name` still waits for the state to be on disk.
fn cannot_write_down(world: &mut World, name: &str, work: &Work, ticket: u64) {
    if matches!(work, Work::RestoringOver { .. }) {
        // For as long as it takes: the state on disk may be from any moment
        // of the restore, and a restart goes on from there.
        let trouble = format!(
            "The restore over {name} waits: {NOT_SAVED}. It goes on as soon as that works. The linked apps stay stopped until then, because a restart of Havn could undo what they write."
        );
        return set_trouble(world, name, Some(trouble));
    }
    // The apps may be stopped meanwhile: it does not wait for ever.
    world.forget_unsaved_request(ticket);
    let outcome = Err(Failure::Broke(NOT_SAVED.to_owned()));
    containers::heard(world, &Report { ticket, outcome });
}

fn set_trouble(world: &mut World, name: &str, trouble: Option<String>) {
    if let Ok(database) = find_mut(world, name)
        && let Some(operation) = &mut database.operation
    {
        operation.trouble = trouble;
    }
}

/// The operation of `name` goes on with the ask number `sub` of its step.
fn go_to(world: &mut World, name: &str, sub: usize) {
    if let Some(progress) = world.databases.progress.get_mut(name) {
        progress.go_to(sub);
    }
}

/// How far the operation of `name` has got.
fn progress_of(world: &World, name: &str) -> Progress {
    let progress = world.databases.progress.get(name);
    progress.cloned().unwrap_or_default()
}

/// The operation of `name`: its work, its step and when the current ask was
/// first put.
fn current(world: &mut World, name: &str) -> Option<(Work, usize, Timestamp)> {
    let now = world.now();
    let operation = world.data.databases.get(name)?.operation.as_ref()?;
    let progress = world.databases.progress.entry(name.to_owned()).or_default();
    let started = *progress.ask_started.get_or_insert(now);
    Some((operation.work.clone(), operation.step, started))
}

fn issue(world: &mut World, name: &str, work: &Work, ask: Ask, started: Timestamp) -> Next {
    let progress = progress_of(world, name);
    match ask {
        Ask::Ensure(target) => ensure(world, name, target, false),
        Ask::Replace(target) => ensure(world, name, target, true),
        Ask::Remove(target) => Next::Asked(containers::remove(
            world,
            name,
            target,
            false,
            Purpose::Step,
        )),
        Ask::Clear(target) => {
            Next::Asked(containers::remove(world, name, target, true, Purpose::Step))
        }
        Ask::Extensions => if_any(world, name, Target::Own, ask, |plugin, instance| {
            plugin.extensions_used(instance)
        }),
        Ask::ExtensionsThere => if_any(world, name, Target::Next, ask, |plugin, instance| {
            plugin.extensions_there(instance)
        }),
        Ask::Weigh(target) => command(world, name, target, ask, |plugin, instance| {
            Some(plugin.count_lasting(instance))
        }),
        Ask::HandOver => {
            let files = upgrades::handed_over_files(world, name, true);
            command_with(
                world,
                name,
                Target::Alone,
                ask,
                files,
                |plugin, instance| Some(plugin.hand_over(instance, &upgrades::handed_over())),
            )
        }
        Ask::TakeOver => {
            world.save_now = true;
            let files = upgrades::handed_over_files(world, name, false);
            command_with(world, name, Target::Next, ask, files, |plugin, instance| {
                Some(plugin.take_over(instance, &upgrades::handed_over()))
            })
        }
        Ask::Discard => match upgrades::discard_handed_over(world, name) {
            Some(ticket) => Next::Asked(ticket),
            None => Next::Ok,
        },
        Ask::TakePlace => take_place(world, name),
        Ask::Refit(target) => if_any(world, name, target, ask, |plugin, instance| {
            plugin.refit(instance)
        }),
        Ask::Ready(target) => command(world, name, target, ask, |plugin, instance| {
            Some(plugin.ready(instance))
        }),
        Ask::Prepare(target) => command(world, name, target, ask, |plugin, instance| {
            Some(plugin.prepare(instance))
        }),
        Ask::Count(target) => command(world, name, target, ask, |plugin, instance| {
            Some(plugin.count(instance))
        }),
        Ask::Restore(target) => match progress.backup {
            Some(id) => put_in(world, name, target, ask, id, progress.safety),
            None => Next::Fail("there is no backup to restore from".to_owned()),
        },
        Ask::PutBack => match progress.safety {
            Some(id) if keeps_old(world, name, id) => {
                command(world, name, Target::Own, ask, |plugin, instance| {
                    plugin.put_back(instance, id)
                })
            }
            Some(id) => put_in(world, name, Target::Own, ask, id, None),
            None => Next::Fail("there is no safety backup".to_owned()),
        },
        Ask::Settle => if_any(world, name, Target::Own, ask, |plugin, instance| {
            plugin.settle(instance)
        }),
        Ask::WriteDown => Next::Asked(containers::ask(
            world,
            name,
            Target::Own,
            Purpose::Step,
            Action::WriteDown,
        )),
        Ask::Dump(kind) => dump(world, name, kind),
        Ask::Bring => bring(world, name, work, progress.backup, started),
        Ask::Fetch => fetch(world, name, work, progress.backup),
        Ask::SetPassword => match passwords::next(world, name) {
            Some(new) => command(world, name, Target::Own, ask, |plugin, instance| {
                Some(plugin.set_password(instance, &new))
            }),
            None => Next::Fail(cannot_open(name)),
        },
        Ask::Pause => pause(world, name),
        Ask::WaitStopped => wait_stopped(world, work, started),
        Ask::WaitDeploys => {
            let busy = linked(world, name)
                .iter()
                .any(|app| world.data.active_deploy(app).is_some());
            if busy && world.since(started) < DEPLOYS_TIMEOUT_SECS {
                Next::Again
            } else {
                Next::Ok
            }
        }
    }
}

/// Whether a restore over `name` keeps what it held. It began with the safety
/// backup `over`.
fn keeps_old(world: &World, name: &str, over: u32) -> bool {
    let command = containers::command_in(world, name, Target::Own, |plugin, instance| {
        plugin.put_back(instance, over)
    });
    command.is_some()
}

/// Whether the server of `name` takes a restored dump up when it starts.
fn at_start(world: &World, name: &str) -> bool {
    find(world, name).is_ok_and(|database| plugin(database.kind).restores_at_start())
}

/// Whether the password of `name` before a change goes on working.
fn keeps_old_password(world: &World, name: &str) -> bool {
    find(world, name).is_ok_and(|database| database.kind.keeps_old_password())
}

/// Asks for backup `id` to be restored into `target`, `over` what is in that
/// safety backup.
fn put_in(
    world: &mut World,
    name: &str,
    target: Target,
    ask: Ask,
    id: u32,
    over: Option<u32>,
) -> Next {
    world.save_now = true;
    let file = backups::file(world, name, id, false);
    let files = file.into_iter().collect();
    command_with(world, name, target, ask, files, |plugin, instance| {
        Some(plugin.restore(instance, &file_in_container(id), over))
    })
}

fn dump(world: &mut World, name: &str, kind: BackupKind) -> Next {
    let Some((id, ticket)) = backups::take(world, name, kind) else {
        return Next::Fail("there is nowhere to put it".to_owned());
    };
    let progress = world.databases.progress.entry(name.to_owned()).or_default();
    if kind == BackupKind::Safety {
        progress.safety = Some(id);
    } else {
        progress.backup = Some(id);
    }
    Next::Asked(ticket)
}

/// Has the backup to restore from on this server. This was asked for at
/// `started` first.
fn bring(
    world: &mut World,
    name: &str,
    work: &Work,
    backup: Option<u32>,
    started: Timestamp,
) -> Next {
    let of = match work {
        Work::RestoringFrom { from, .. } => from,
        _ => name,
    };
    // Whatever restores says itself that there is no backup.
    let Some(id) = backup else {
        return Next::Ok;
    };
    match dumps::bring(world, &Of::Database(of.to_owned()), id, started) {
        Here::Yes(_) => Next::Ok,
        Here::Coming => Next::Again,
        Here::No(why) => Next::Fail(format!("backup {id} could not be fetched: {why}")),
    }
}

/// Asks for the backup a copy starts from to be copied into its directory.
fn fetch(world: &mut World, name: &str, work: &Work, backup: Option<u32>) -> Next {
    let (Work::RestoringFrom { from, .. }, Some(id)) = (work, backup) else {
        return Next::Fail("there is no backup to start from".to_owned());
    };
    let (Some(from), Some(to)) = (file_on_host(world, from, id), file_on_host(world, name, id))
    else {
        return Next::Fail("there is no backup target".to_owned());
    };
    Next::Asked(containers::ask(
        world,
        name,
        Target::Own,
        Purpose::Step,
        Action::Copy { from, to },
    ))
}

/// From here on the database's own container is the next version's.
fn take_place(world: &mut World, name: &str) -> Next {
    let now = world.now();
    if let Some(progress) = world.databases.progress.get_mut(name) {
        progress.taken_place = true;
        progress.down_since.get_or_insert(now);
    }
    Next::Ok
}

/// Stops the linked apps that run, and writes down which.
fn pause(world: &mut World, name: &str) -> Next {
    let now = world.now();
    if let Some(progress) = world.databases.progress.get_mut(name) {
        progress.down_since.get_or_insert(now);
    }
    let mut paused = Vec::new();
    for app in linked(world, name) {
        if let Ok(found) = world.app_mut(&app)
            && !found.stopped
        {
            found.stopped = true;
            paused.push(app);
        }
    }
    if let Ok(database) = find_mut(world, name)
        && let Some(operation) = &mut database.operation
        && let Some(kept) = operation.work.paused_mut()
    {
        kept.extend(paused);
    }
    Next::Ok
}

fn wait_stopped(world: &World, work: &Work, started: Timestamp) -> Next {
    let Some(paused) = work.paused() else {
        return Next::Ok;
    };
    let running: Vec<&str> = paused
        .iter()
        .map(String::as_str)
        .filter(|app| {
            world
                .data
                .cluster
                .of_app(app)
                .any(|container| container.state != ContainerState::Exited)
        })
        .collect();
    if running.is_empty() {
        Next::Ok
    } else if world.since(started) >= STOP_TIMEOUT_SECS {
        Next::Fail(format!(
            "{} did not stop within {} minutes",
            running.join(" and "),
            STOP_TIMEOUT_SECS / 60
        ))
    } else {
        Next::Again
    }
}

/// Asks for the container to run, as the step.
fn ensure(world: &mut World, name: &str, target: Target, replace: bool) -> Next {
    match containers::ensure(world, name, target, replace, Purpose::Step) {
        Some(ticket) => Next::Asked(ticket),
        None => Next::Fail(cannot_open(name)),
    }
}

/// Asks for the command `make` gives for `ask` to run in `target`, as the
/// step.
fn command(
    world: &mut World,
    name: &str,
    target: Target,
    ask: Ask,
    make: impl FnOnce(&dyn ServicePlugin, Instance<'_>) -> Option<Exec>,
) -> Next {
    command_with(world, name, target, ask, Vec::new(), make)
}

/// [`command`], for one that is about `files`.
fn command_with(
    world: &mut World,
    name: &str,
    target: Target,
    ask: Ask,
    files: Vec<File>,
    make: impl FnOnce(&dyn ServicePlugin, Instance<'_>) -> Option<Exec>,
) -> Next {
    match containers::command_in(world, name, target, make) {
        Some(exec) => Next::Asked(containers::run(
            world,
            name,
            target,
            exec,
            ask.limit(),
            files,
            Purpose::Step,
        )),
        None => Next::Fail(cannot_open(name)),
    }
}

/// The same for a command that not every kind has. An earlier ask of the step
/// has shown that the password can be opened.
fn if_any(
    world: &mut World,
    name: &str,
    target: Target,
    ask: Ask,
    make: impl Fn(&dyn ServicePlugin, Instance<'_>) -> Option<Exec>,
) -> Next {
    if containers::command_in(world, name, target, &make).is_none() {
        return Next::Ok;
    }
    command(world, name, target, ask, make)
}

fn cannot_open(name: &str) -> String {
    format!("the installation key does not open the password of {name}")
}

/// An answer from the runtime to the current step of `name`.
pub(super) fn heard(world: &mut World, name: &str, ticket: u64, outcome: &Result<Done, Failure>) {
    let Some((work, step, started)) = current(world, name) else {
        return;
    };
    let Some(progress) = world.databases.progress.get_mut(name) else {
        return;
    };
    if progress.ticket != Some(ticket) {
        return;
    }
    progress.ticket = None;
    progress.asked = false;
    let progress = progress.clone();
    let asks = plan(&work, step, &progress, at_start(world, name));
    let Some(&ask) = asks.get(progress.sub) else {
        return;
    };
    match judge(world, name, ask, &progress, started, outcome) {
        Next::Ok | Next::Asked(_) => {
            go_to(world, name, progress.sub + 1);
            advance(world, name);
        }
        Next::Again => {
            let again = world.now().plus(Duration::from_secs(1));
            if let Some(progress) = world.databases.progress.get_mut(name) {
                progress.again_at = Some(again);
            }
        }
        Next::Fail(reason) => failed(world, name, &work, step, reason),
    }
}

/// Whether an answer is what `ask` was waiting for.
fn judge(
    world: &mut World,
    name: &str,
    ask: Ask,
    progress: &Progress,
    started: Timestamp,
    outcome: &Result<Done, Failure>,
) -> Next {
    match ask {
        Ask::Ensure(_) | Ask::Replace(_) | Ask::Fetch => match outcome {
            Ok(_) => Next::Ok,
            Err(failure) => Next::Fail(failure.words()),
        },
        Ask::Ready(_) => match (containers::checked(world, name, outcome), outcome) {
            (Ok(_), _) => Next::Ok,
            (Err(why), Err(Failure::Elsewhere(_))) => Next::Fail(why),
            (Err(why), _) if world.since(started) >= START_TIMEOUT_SECS => Next::Fail(format!(
                "it did not answer within {} minutes: {why}",
                START_TIMEOUT_SECS / 60
            )),
            (Err(_), _) => Next::Again,
        },
        Ask::SetPassword => match containers::checked(world, name, outcome) {
            Ok(_) => Next::Ok,
            // It may have been set, now or by a try before this one, and then
            // the old one works no more: the same one is set again.
            Err(_)
                if !keeps_old_password(world, name)
                    && world.since(started) < START_TIMEOUT_SECS =>
            {
                Next::Again
            }
            Err(why) => Next::Fail(why),
        },
        Ask::Prepare(_) | Ask::Restore(_) | Ask::PutBack | Ask::HandOver => {
            match containers::checked(world, name, outcome) {
                Ok(_) => Next::Ok,
                Err(why) => Next::Fail(why),
            }
        }
        Ask::WriteDown => match outcome {
            Ok(_) => {
                set_trouble(world, name, None);
                Next::Ok
            }
            Err(failure) => Next::Fail(failure.words()),
        },
        Ask::Settle => {
            if let Err(why) = containers::checked(world, name, outcome) {
                // The next restore over it sees to that.
                tracing::warn!(database = %name, reason = %why, "could not delete what a restore took the place of");
            }
            Next::Ok
        }
        Ask::Remove(_) | Ask::Clear(_) | Ask::Discard => match outcome {
            Err(failure) if ask == Ask::Discard || progress.goes_back() => {
                // The database is what matters now, not what is left over.
                tracing::warn!(database = %name, reason = %failure.words(), "could not clear up after an upgrade");
                Next::Ok
            }
            Err(failure) => Next::Fail(failure.words()),
            Ok(_) => Next::Ok,
        },
        Ask::Extensions | Ask::ExtensionsThere | Ask::Weigh(_) | Ask::TakeOver | Ask::Refit(_) => {
            upgrading::judge(world, name, ask, progress, outcome)
        }
        Ask::Count(_) => match containers::checked(world, name, outcome) {
            Ok(done) => {
                let held = done.stdout.trim().parse().ok();
                if let Some(progress) = world.databases.progress.get_mut(name) {
                    progress.held = held;
                }
                Next::Ok
            }
            Err(why) => Next::Fail(why),
        },
        Ask::Dump(kind) => {
            let id = progress.dumped(kind).unwrap_or_default();
            match backups::settle(world, name, id, outcome) {
                Ok(()) => Next::Ok,
                Err(why) => Next::Fail(why),
            }
        }
        Ask::Bring | Ask::Pause | Ask::WaitStopped | Ask::WaitDeploys | Ask::TakePlace => Next::Ok,
    }
}

/// The operation of `name` makes a server beside it, with `volume`.
pub(super) fn start_beside(world: &mut World, name: &str, volume: String) {
    if let Some(progress) = world.databases.progress.get_mut(name) {
        progress.volume = Some(volume);
    }
}

/// The operation of `name` restores backup `id`.
pub(super) fn start_from(world: &mut World, name: &str, id: u32) {
    if let Some(progress) = world.databases.progress.get_mut(name) {
        progress.backup = Some(id);
    }
}

/// After a restart, backups that were being taken outside any operation
/// (the nightly ones) lost their dump with it. What an operation waits for
/// gets its full time again: nobody looked while Havn was away.
pub(super) fn wake(world: &mut World) {
    for progress in world.databases.progress.values_mut() {
        progress.ask_started = None;
    }
    for database in &mut world.data.databases.list {
        if let Some(operation) = &mut database.operation
            && matches!(operation.work, Work::RestoringOver { .. })
        {
            // The disk was in its way, and Havn has just written to it.
            operation.trouble = None;
        }
    }
    let running: Vec<(String, u32)> = world
        .data
        .databases
        .list
        .iter()
        .flat_map(|database| {
            let progress = world.databases.progress.get(&database.name);
            database
                .backups
                .iter()
                .filter(move |backup| {
                    backup.state == BackupState::Running
                        && progress.is_none_or(|progress| {
                            progress.backup != Some(backup.id) && progress.safety != Some(backup.id)
                        })
                })
                .map(|backup| (database.name.clone(), backup.id))
        })
        .collect();
    for (name, id) in running {
        backups::cut_off(world, &name, id);
    }
}

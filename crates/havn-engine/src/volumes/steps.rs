//! What a volume does one of at a time: a backup, a restore over it, being
//! made of a backup.
//!
//! The steps are those the page lists ([`Work::steps`]). Each waits for
//! something, or asks for one [`Job`], and how far an operation has got is
//! kept on disk. A job can always be done again, so after a restart of Havn
//! the step it was in is simply taken again. What must not be forgotten is
//! whether a restore may have touched the volume already, and that it has
//! ended: the first is on disk before the job is handed out, the second
//! before the app runs again ([`Job::once_saved`]).

use std::path::PathBuf;
use std::time::Duration;

use havn_runtime_api::ImageRef;
use havn_types::{ByteSize, Timestamp};
use havn_ui_contract::data::databases::{Backup, BackupKind, BackupState};
use havn_ui_contract::data::volumes::{Operation, Work};
use serde::{Deserialize, Serialize};

use super::jobs::{Chore, Done, Helper, Job};
use super::{file_on_host, tidy};
use crate::builds::is_built;
use crate::config::volumes::{in_use, runtime_name};
use crate::copies::dumps::{self, Here, Of};
use crate::deploys;
use crate::world::World;

/// The step of a restore over a volume that changes what is on it, and the
/// one after it, in which the app is let run again.
const PUT: usize = 3;
const LET_RUN: usize = 4;
/// How long after the container engine did not answer it is asked again, and
/// how many times: it may be restarting.
const AGAIN: Duration = Duration::from_secs(30);
const TRIES: u32 = 10;

/// How far an operation has got, kept on disk.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct Progress {
    /// The backup it takes: of a restore, the safety backup.
    backup: Option<u32>,
    /// What was on the volume before may be there no more.
    touched: bool,
    /// Why a restore over the volume broke off, while what was on it before
    /// is put back.
    putting_back: Option<String>,
    /// Whether the restore worked, and what is said of it. Only the app is
    /// yet to run again.
    #[serde(default)]
    ended: Option<(bool, String)>,
    /// A job was handed out. A restart loses it.
    #[serde(skip)]
    asked: bool,
    /// Whether the volume was touched when the job was handed out.
    #[serde(skip)]
    touched_before: bool,
    /// How often the engine did not answer.
    #[serde(skip)]
    tries: u32,
    #[serde(skip)]
    again_at: Option<Timestamp>,
    /// When this step began.
    #[serde(skip)]
    since: Option<Timestamp>,
}

impl Progress {
    /// Goes on to something else, from its beginning.
    fn afresh(&mut self) {
        *self = Self {
            backup: self.backup,
            touched: self.touched,
            putting_back: self.putting_back.take(),
            ..Self::default()
        };
    }

    pub(super) fn clock_set_back(&mut self) {
        self.again_at = None;
        self.since = None;
    }
}

/// Where a step stands.
enum Next {
    Done,
    Wait,
    Ask(Job),
    /// It cannot be done, for this reason.
    Fail(String),
}

/// Moves the operation of `volume` on as far as it can go now.
pub(super) fn advance(world: &mut World, volume: &str) {
    while let Some(operation) = operation_of(world, volume) {
        if waits_for_server(world, volume, &operation) {
            return;
        }
        let now = world.now();
        let progress = progress_of(world, volume);
        if progress.asked || progress.again_at.is_some_and(|at| at > now) {
            return;
        }
        progress.since.get_or_insert(now);
        match look(world, volume, &operation) {
            Next::Wait => return,
            Next::Done => step_done(world, volume, &operation),
            Next::Ask(job) => {
                let held = world.data.volumes.get(volume);
                let server = held
                    .map(|held| held.volume.node.clone())
                    .unwrap_or_default();
                let progress = progress_of(world, volume);
                progress.asked = true;
                progress.touched_before = progress.touched;
                progress.touched |= matches!(job, Job::Put { .. });
                world.save_now = true;
                let keep = &mut world.volumes;
                let chores = if job.once_saved() {
                    &mut keep.once_saved
                } else {
                    &mut keep.chores
                };
                return chores.push(Chore::Step {
                    volume: volume.to_owned(),
                    server,
                    job: Box::new(job),
                });
            }
            Next::Fail(why) => failed(world, volume, &operation, why),
        }
    }
}

/// Whether a restore that may have touched `volume` waits for its server to
/// answer. Given up, it would leave the app stopped for a server that restarts.
/// One that was removed is not waited for.
fn waits_for_server(world: &World, volume: &str, operation: &Operation) -> bool {
    let progress = world.volumes.progress.get(volume);
    let is_touched = operation.step == PUT && progress.is_some_and(|progress| progress.touched);
    let held = world.data.volumes.get(volume).filter(|_| is_touched);
    held.is_some_and(|held| {
        let node = &held.volume.node;
        !world.answers(node) && !world.data.was_removed(node)
    })
}

fn operation_of(world: &World, volume: &str) -> Option<Operation> {
    world.data.volumes.get(volume)?.operation.clone()
}

fn progress_of<'a>(world: &'a mut World, volume: &str) -> &'a mut Progress {
    let progress = &mut world.volumes.progress;
    progress.entry(volume.to_owned()).or_default()
}

/// What the step that `operation` is in waits for or asks for.
fn look(world: &mut World, volume: &str, operation: &Operation) -> Next {
    if progress_of(world, volume).ended.is_some() {
        return Next::Ask(Job::WriteDown);
    }
    match (&operation.work, operation.step) {
        (Work::BackingUp { pauses: true, .. }, 0) | (Work::RestoringOver { .. }, 1) => {
            stop_app(world, volume, operation)
        }
        (Work::BackingUp { kind, pauses }, step) if step == usize::from(*pauses) => {
            take(world, volume, *kind)
        }
        (Work::RestoringOver { from, backup } | Work::Filling { from, backup }, 0) => {
            with_file(world, volume, from, *backup, |_, file| {
                Next::Ask(Job::Check { file })
            })
        }
        (Work::RestoringOver { .. }, 2) => {
            let held = world.data.volumes.get(volume);
            let Some(held) = held.filter(|held| !held.is_whole()) else {
                return take(world, volume, BackupKind::Safety);
            };
            // Of a lost one no backup holds what was on it at the end.
            let before = held.broken;
            progress_of(world, volume).backup = before;
            Next::Done
        }
        (Work::RestoringOver { from, backup }, PUT) => {
            let progress = progress_of(world, volume);
            match (&progress.putting_back, progress.backup) {
                (Some(_), Some(safety)) => put(world, volume, volume, safety),
                _ => put(world, volume, from, *backup),
            }
        }
        (Work::Filling { from, backup }, 1) => put(world, volume, from, *backup),
        _ => Next::Done,
    }
}

/// Stops the app if it runs, and waits until nothing has the volume open.
fn stop_app(world: &mut World, volume: &str, operation: &Operation) -> Next {
    let Some(app) = app_of(world, volume) else {
        return Next::Done;
    };
    if !operation.paused
        && let Ok(found) = world.app_mut(&app)
        && found.runs()
    {
        found.stopped = true;
        set_paused(world, volume, true);
        world.save_now = true;
        return Next::Wait;
    }
    if !in_use(world, &app, volume) {
        return Next::Done;
    }
    let (since, patience) = (
        progress_of(world, volume).since,
        deploys::stop_patience(world, &app),
    );
    if since.is_some_and(|since| world.since(since) >= patience) {
        return Next::Fail(format!(
            "{app} did not stop within {} minutes",
            patience / 60
        ));
    }
    Next::Wait
}

fn app_of(world: &World, volume: &str) -> Option<String> {
    Some(world.data.volumes.get(volume)?.app.clone())
}

/// Whether the operation of `volume` is to let its app run again.
fn set_paused(world: &mut World, volume: &str, paused: bool) {
    if let Some(held) = world.data.volumes.get_mut(volume)
        && let Some(operation) = &mut held.operation
    {
        operation.paused = paused;
    }
}

/// Asks for a backup of `volume`, writing down that it was begun.
fn take(world: &mut World, volume: &str, kind: BackupKind) -> Next {
    let id = match progress_of(world, volume).backup {
        Some(id) => id,
        None => {
            let (id, now) = (world.volumes.next_id(), world.now());
            if let Some(held) = world.data.volumes.get_mut(volume) {
                held.record(id, kind, BackupState::Running, now);
            }
            progress_of(world, volume).backup = Some(id);
            id
        }
    };
    let data_dir = world.system.data_dir().map(PathBuf::from);
    let (Some(data_dir), Some(file)) = (data_dir, file_on_host(world, volume, id)) else {
        return Next::Fail("there is nowhere to put it".to_owned());
    };
    match helper(world, volume) {
        Ok(helper) => Next::Ask(Job::Take {
            helper,
            file,
            data_dir,
            // A restore over it is how one that is gone comes back.
            must_be_there: kind != BackupKind::Safety,
        }),
        Err(why) => Next::Fail(why),
    }
}

/// Asks for `volume` to hold backup `id` of `from`.
fn put(world: &mut World, volume: &str, from: &str, id: u32) -> Next {
    with_file(world, volume, from, id, |world, file| {
        match helper(world, volume) {
            Ok(helper) => Next::Ask(Job::Put { helper, file }),
            Err(why) => Next::Fail(why),
        }
    })
}

/// What `then` says once the file of backup `id` of `from` is on this server.
/// It is fetched from the backup target if it has to be.
fn with_file(
    world: &mut World,
    volume: &str,
    from: &str,
    id: u32,
    then: impl FnOnce(&World, PathBuf) -> Next,
) -> Next {
    let since = progress_of(world, volume).since.unwrap_or_default();
    match dumps::bring(world, &Of::Volume(from.to_owned()), id, since) {
        Here::Yes(file) => then(world, file),
        Here::Coming => Next::Wait,
        Here::No(why) => Next::Fail(format!("backup {id} could not be fetched: {why}")),
    }
}

/// What `volume` is copied through: a container of the image its app runs,
/// which is on the server the volume is on.
fn helper(world: &World, volume: &str) -> Result<Helper, String> {
    let held = world.data.volumes.get(volume).ok_or("it is gone")?;
    let app = world.data.app(&held.app);
    let app = app.ok_or_else(|| format!("{} was deleted meanwhile", held.app))?;
    let live = app.live_release();
    let live = live.ok_or_else(|| format!("{} was never deployed", held.app))?;
    // An image Havn built may have gone with the server. A deploy builds it
    // anew, and gets no further while the volume is lost.
    let built = app.releases.iter().find(|one| is_built(&one.image));
    let release = match built {
        Some(newest) if held.volume.lost && is_built(&live.image) => newest,
        _ => live,
    };
    Ok(Helper {
        volume: runtime_name(volume),
        app: held.app.clone(),
        release: release.version,
        image: ImageRef::parse(&release.image).map_err(|error| error.to_string())?,
        auth: crate::system::pull_auth(world, &release.image),
    })
}

/// Ends what `volume` does, for `why`, if a backup of it is being taken.
pub(super) fn end_backup(world: &mut World, volume: &str, why: &str) {
    let Some(held) = world.data.volumes.get(volume) else {
        return;
    };
    let is_running = |backup: &Backup| backup.state == BackupState::Running;
    let safety = held.backups.iter().any(is_running);
    let operation = held.operation.clone();
    if let Some(operation) =
        operation.filter(|now| safety || matches!(now.work, Work::BackingUp { .. }))
    {
        failed(world, volume, &operation, why.to_owned());
    }
}

/// Takes in how a job went.
pub(super) fn settle(world: &mut World, done: Done) {
    let Done::Step(volume, came) = done else {
        return;
    };
    let Some(operation) = operation_of(world, &volume) else {
        return;
    };
    let now = world.now();
    let progress = progress_of(world, &volume);
    progress.asked = false;
    if let Some((ok, text)) = progress.ended.take() {
        return end(world, &volume, ok, text);
    }
    match came {
        Ok(size) => {
            if let Some(size) = size {
                let taken = progress.backup;
                taken_as(world, &volume, taken, BackupState::Done, ByteSize(size));
            }
            step_done(world, &volume, &operation);
        }
        Err(failure) => {
            progress.touched = progress.touched_before || failure.touched;
            if failure.again && progress.tries < TRIES {
                progress.tries += 1;
                progress.again_at = Some(now.plus(AGAIN));
                return;
            }
            failed(world, &volume, &operation, failure.why);
        }
    }
    advance(world, &volume);
}

/// Writes down how backup `id` of `volume` ended.
fn taken_as(world: &mut World, volume: &str, id: Option<u32>, state: BackupState, size: ByteSize) {
    if let Some(held) = world.data.volumes.get_mut(volume)
        && let Some(id) = id
    {
        held.taken(id, state, size);
    }
}

/// The backup the operation was to take was not taken.
fn not_taken(world: &mut World, volume: &str, kind: BackupKind, why: &str) {
    let state = BackupState::Failed(why.to_owned());
    match progress_of(world, volume).backup {
        Some(id) => taken_as(world, volume, Some(id), state, ByteSize(0)),
        None => {
            let (id, now) = (world.volumes.next_id(), world.now());
            if let Some(held) = world.data.volumes.get_mut(volume) {
                held.record(id, kind, state, now);
            }
        }
    }
}

/// The step `operation` was in is done.
fn step_done(world: &mut World, volume: &str, operation: &Operation) {
    let progress = progress_of(world, volume);
    progress.afresh();
    let progress = progress.clone();
    if matches!(operation.work, Work::RestoringOver { .. }) && operation.step == PUT {
        world.data.volume_is_whole(volume);
    }
    let Some(held) = world.data.volumes.get_mut(volume) else {
        return;
    };
    if operation.step + 1 < operation.work.steps(&held.app).len() {
        if let Some(operation) = &mut held.operation {
            operation.step += 1;
        }
        return;
    }
    let (volumes, clock) = (&world.data.volumes, world.clock());
    let Some(held) = volumes.get(volume) else {
        return;
    };
    let id = progress.backup.unwrap_or_default();
    match (&operation.work, &progress.putting_back) {
        (Work::BackingUp { .. }, _) => {
            let text = held.backed_up(&world.data.backup_done(id));
            finish(world, volume, true, text);
        }
        (Work::RestoringOver { .. }, Some(why)) => {
            let text = held.put_back(why, id);
            finish(world, volume, false, text);
        }
        (Work::RestoringOver { from, backup }, None) => {
            let text = volumes.restored_over(held, from, *backup, progress.backup, clock);
            finish(world, volume, true, text);
        }
        (Work::Filling { from, backup }, _) => {
            let text = volumes.filled(held, from, *backup, clock);
            match world.data.volume_is_filled(volume) {
                Ok(()) => finish(world, volume, true, text),
                Err(why) => not_filled(world, volume, from, &why),
            }
        }
    }
}

/// The step `operation` was in cannot be done: things stay or go back as they
/// were before it.
fn failed(world: &mut World, volume: &str, operation: &Operation, why: String) {
    let Some(held) = world.data.volumes.get(volume) else {
        return;
    };
    match (&operation.work, operation.step) {
        (Work::BackingUp { kind, .. }, _) => {
            let text = held.not_backed_up(&why);
            not_taken(world, volume, *kind, &why);
            finish(world, volume, false, text);
        }
        (Work::Filling { from, .. }, _) => not_filled(world, volume, from, &why),
        (Work::RestoringOver { .. }, step) if step < PUT => {
            let text = held.nothing_changed(&why);
            if step == 2 {
                not_taken(world, volume, BackupKind::Safety, &why);
            }
            finish(world, volume, false, text);
        }
        (Work::RestoringOver { .. }, _) => put_failed(world, volume, why),
    }
}

/// The files of a backup, or those that were there before it, could not be
/// put on `volume`.
fn put_failed(world: &mut World, volume: &str, why: String) {
    let progress = progress_of(world, volume);
    // With no backup of what was on it, it was lost before, and still is.
    let Some(safety) = progress.backup.filter(|_| progress.touched) else {
        let Some(held) = world.data.volumes.get(volume) else {
            return;
        };
        let text = held.nothing_changed(&why);
        return finish(world, volume, false, text);
    };
    let Some(first) = progress.putting_back.clone() else {
        // The step starts over, with the safety backup.
        progress.putting_back = Some(why);
        return progress.afresh();
    };
    let Some(held) = world.data.volumes.get_mut(volume) else {
        return;
    };
    held.broken = Some(safety);
    let (app, text) = (held.app.clone(), held.left_broken(&first, safety, &why));
    // It must not start on half of its files.
    set_paused(world, volume, false);
    let reason = format!(
        "The restore over its volume {volume}, which it waited for, broke off, and what is on the volume is not whole"
    );
    deploys::end_waiting(world, &[app], &reason);
    finish(world, volume, false, text);
}

/// Nothing new came of a backup of `from`: what there is of `volume` goes.
fn not_filled(world: &mut World, volume: &str, from: &str, why: &str) {
    world.data.volume_not_filled(volume, why);
    world.volumes.progress.remove(volume);
    world.save_now = true;
    tidy(world, from);
}

/// What was to be done to `volume` is over, with `text` about how it went.
fn finish(world: &mut World, volume: &str, ok: bool, text: String) {
    let held = world.data.volumes.get_mut(volume);
    let operation = held.and_then(|held| held.operation.as_mut());
    // Done over after a crash, a restore would undo what the app wrote since.
    if let Some(operation) = operation
        && matches!(operation.work, Work::RestoringOver { .. })
        && operation.step >= PUT
    {
        operation.step = LET_RUN;
        let progress = progress_of(world, volume);
        progress.afresh();
        progress.ended = Some((ok, text));
        return;
    }
    end(world, volume, ok, text);
}

/// Ends the operation of `volume`. If it stopped the app, that runs again.
fn end(world: &mut World, volume: &str, ok: bool, text: String) {
    let now = world.now();
    let Some(held) = world.data.volumes.get_mut(volume) else {
        return;
    };
    let (app, operation) = (held.app.clone(), held.operation.take());
    held.finish(ok, text, now);
    world.volumes.progress.remove(volume);
    world.save_now = true;
    let Some(operation) = operation else {
        return;
    };
    if operation.paused
        && let Ok(found) = world.app_mut(&app)
    {
        found.stopped = false;
    }
    // What was fetched back for this has done its work.
    if let Work::RestoringOver { from, .. } | Work::Filling { from, .. } = &operation.work {
        tidy(world, from);
    }
    tidy(world, volume);
}

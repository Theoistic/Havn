//! Scheduled jobs: made, changed, paused, run now, deleted; and their runs,
//! which start when a job comes due and end as their fate says.

use havn_types::Timestamp;
use havn_ui_core::data::work::{Job, JobSpec, Overlap, Run, RunState, Trigger};
use havn_ui_core::data::{Outcome, Receipt, Refusal, Why};

use super::{Fate, fate, next_id, no_room, room_for};
use crate::World;

/// Records a run that did not start.
fn did_not_run(
    world: &mut World,
    app: &str,
    job: &str,
    command: &str,
    trigger: Trigger,
    state: RunState,
) {
    let now = world.now();
    let work = &mut world.data.work;
    if work.happened_again((app, job), &state, 1, now) {
        return;
    }
    let id = next_id(world);
    world.data.work.runs.insert(
        0,
        Run {
            id,
            app: app.to_owned(),
            job: job.to_owned(),
            command: command.to_owned(),
            trigger,
            by: String::new(),
            started: now,
            ended: Some(now),
            state,
            attempt: 1,
            node: String::new(),
            times: 1,
        },
    );
}

/// What happened when a job was asked to run.
enum Fired {
    Started,
    /// It will start when the run before it ends.
    Waiting,
    /// It did not start; the reason is ready to show.
    Not(Why, String),
}

/// Starts a run of the job, or records why it did not start.
fn fire(
    world: &mut World,
    app_name: &str,
    name: &str,
    trigger: Trigger,
    by: &str,
    attempt: u32,
) -> Fired {
    let Some(job) = world.data.work.job(app_name, name).cloned() else {
        return Fired::Not(Why::Missing, format!("There is no job called {name}."));
    };
    let Some(app) = world.data.app(app_name).cloned() else {
        return Fired::Not(Why::Missing, format!("There is no app called {app_name}."));
    };
    let command = job.spec.command.clone();
    let skip = |world: &mut World, why: &str| {
        did_not_run(
            world,
            app_name,
            name,
            &command,
            trigger,
            RunState::Skipped {
                why: why.to_owned(),
            },
        );
    };
    if app.live.is_none() {
        skip(world, "nothing is deployed yet");
        return Fired::Not(
            Why::Refused,
            format!("{app_name} has nothing deployed, so there is no release to run it in."),
        );
    }
    if app.stopped {
        skip(world, "the app is stopped");
        return Fired::Not(
            Why::Refused,
            format!("{app_name} is stopped, and its jobs do not run while it is."),
        );
    }
    let going = world
        .data
        .work
        .runs_of(app_name, name)
        .find(|run| run.state.is_running())
        .map(|run| run.started);
    if let Some(since) = going.filter(|_| trigger != Trigger::Retry) {
        let since = world.data.session.clock.time(since);
        match job.spec.overlap {
            Overlap::Alongside => {}
            Overlap::Wait if job.waiting => {
                skip(
                    world,
                    "the run before was still going, and one was already waiting",
                );
                return Fired::Not(
                    Why::Conflict,
                    format!("A run of {name} is going and another already waits for it."),
                );
            }
            Overlap::Wait => {
                if let Ok(job) = world.data.work.known_job_mut(app_name, name) {
                    job.waiting = true;
                }
                return Fired::Waiting;
            }
            Overlap::Skip => {
                skip(world, "the run before was still going");
                return Fired::Not(
                    Why::Conflict,
                    format!(
                        "{name} is still running, since {since}. Wait for it or stop it first."
                    ),
                );
            }
        }
    }
    let node = match room_for(world, &app) {
        Ok(node) => node,
        Err(reasons) => {
            let why = no_room(&reasons);
            did_not_run(
                world,
                app_name,
                name,
                &command,
                trigger,
                RunState::Missed { why: why.clone() },
            );
            if job.spec.catch_up
                && let Ok(job) = world.data.work.known_job_mut(app_name, name)
            {
                job.owed = true;
            }
            return Fired::Not(Why::NoRoom, format!("{name} did not start: {why}."));
        }
    };
    let fate = match name {
        // Two of the seeded jobs behave badly on purpose.
        "rebuild-search" => Fate {
            takes_secs: 420,
            ends_with: 0,
        },
        "nightly-export" => Fate {
            takes_secs: 12,
            ends_with: 1,
        },
        _ => fate(&command, name),
    };
    let id = next_id(world);
    world.work.fates.insert(id, fate);
    let now = world.now();
    world.data.work.runs.insert(
        0,
        Run {
            id,
            app: app_name.to_owned(),
            job: name.to_owned(),
            command,
            trigger,
            by: by.to_owned(),
            started: now,
            ended: None,
            state: RunState::Running,
            attempt,
            node,
            times: 1,
        },
    );
    Fired::Started
}

/// A run that ended: its app, its job, its number, which try it was, and
/// whether another is due where one is allowed.
type Ended = (String, String, u64, u32, bool);

/// `run` ends now, as `state`.
fn finish(run: &mut Run, state: RunState, now: Timestamp) -> Ended {
    run.state = state;
    run.ended = Some(now);
    (
        run.app.clone(),
        run.job.clone(),
        run.id,
        run.attempt,
        run.state.can_be_retried(),
    )
}

/// Ends the runs that have had their time: well, badly, or by running out
/// of it. How one on a silent server ends is not known.
pub fn end(world: &mut World) {
    let now = world.now();
    let silent = super::silent(world);
    let work = &mut world.data.work;
    let mut ended = Vec::new();
    for run in work.runs.iter_mut().filter(|run| run.state.is_running()) {
        let Some(fate) = world.work.fates.get(&run.id) else {
            continue;
        };
        let elapsed = (now.as_millis() - run.started.as_millis()) / 1_000;
        let job = work
            .jobs
            .iter()
            .find(|job| job.app == run.app && job.spec.name == run.job);
        let timeout = job.map_or(i64::MAX, |job| i64::from(job.spec.timeout_minutes) * 60);
        let state = match silent.get(&run.node) {
            Some(true) if elapsed >= timeout => RunState::lost_with(&run.node),
            Some(_) => continue,
            None if elapsed >= timeout && fate.takes_secs > timeout => RunState::TimedOut,
            None if elapsed < fate.takes_secs => continue,
            None if fate.ends_with == 0 => RunState::Succeeded,
            None => RunState::Failed {
                exit: fate.ends_with,
            },
        };
        ended.push(finish(run, state, now));
    }
    follow_up(world, ended);
}

/// Ends the runs on the server `node`, which nobody waits for any longer.
pub fn lose(world: &mut World, node: &str) {
    let now = world.now();
    let runs = world.data.work.runs.iter_mut();
    let there = runs.filter(|run| run.state.is_running() && run.node == node);
    let ended = there
        .map(|run| finish(run, RunState::lost_with(node), now))
        .collect();
    follow_up(world, ended);
}

/// One that went wrong may be tried again, and one that waited for it to end
/// starts.
fn follow_up(world: &mut World, ended: Vec<Ended>) {
    for (app, name, run, attempt, may_retry) in ended {
        let Ok(job) = world.data.work.known_job(&app, &name) else {
            continue;
        };
        // A job made since under the name of the one that ran owes no retry.
        let again = may_retry && job.owns(run) && attempt <= job.spec.retries;
        let retry = |world| fire(world, &app, &name, Trigger::Retry, "", attempt + 1);
        if !again || matches!(retry(world), Fired::Not(..)) {
            start_waiting(world, &app, &name);
        }
    }
}

/// Starts the run of the job that was waiting for the one before it, if any.
fn start_waiting(world: &mut World, app: &str, name: &str) {
    if let Some(trigger) = world.data.work.take_waiting(app, name) {
        fire(world, app, name, trigger, "", 1);
    }
}

/// Starts the runs of the jobs that come due, and those that are owed.
pub fn begin(world: &mut World) {
    let now = world.now();
    let on_time = |job: &Job| job.next.is_some_and(|next| next <= now);
    let jobs = world.data.work.jobs.iter();
    let due: Vec<(String, String, bool)> = jobs
        .filter(|job| !job.paused && (job.owed || on_time(job)))
        .map(|job| (job.app.clone(), job.spec.name.clone(), on_time(job)))
        .collect();
    for (app, name, on_time) in due {
        if on_time {
            let fired = fire(world, &app, &name, Trigger::Schedule, "", 1);
            if let Ok(job) = world.data.work.known_job_mut(&app, &name) {
                // A run that starts on time settles one that was owed:
                // the job is not then run a second time to catch up.
                if matches!(fired, Fired::Started | Fired::Waiting) {
                    job.owed = false;
                }
                job.schedule_next(now);
            }
        } else if world
            .data
            .app(&app)
            .is_some_and(|found| room_for(world, found).is_ok())
        {
            // A server can take the run that was missed.
            if let Ok(job) = world.data.work.known_job_mut(&app, &name) {
                job.owed = false;
            }
            fire(world, &app, &name, Trigger::CatchUp, "", 1);
        }
    }
}

pub fn save(world: &mut World, app: String, original: Option<String>, spec: JobSpec) -> Outcome {
    world.app(&app)?;
    let (by, now) = (world.actor.name.clone(), world.now());
    let first_run = world.work.last_id + 1;
    let work = &mut world.data.work;
    work.check_job(&app, original.as_deref(), &spec)?;
    let name = spec.name.clone();
    let Some(old) = original else {
        let mut job = Job {
            app,
            spec,
            paused: false,
            by,
            changed: now,
            first_run,
            next: None,
            served: None,
            owed: false,
            waiting: false,
        };
        job.schedule_next(now);
        work.jobs.push(job);
        return Ok(Receipt::note(format!("Created {name}.")));
    };
    for run in &mut work.runs {
        if run.app == app && run.job == old {
            run.job.clone_from(&name);
        }
    }
    if let Ok(job) = work.known_job_mut(&app, &old) {
        job.spec = spec;
        job.by = by;
        job.changed = now;
        job.schedule_next(now);
    }
    Ok(Receipt::note(format!(
        "Saved {name}. A run that is going now finishes as it started."
    )))
}

pub fn pause(world: &mut World, app: &str, job: &str, paused: bool) -> Outcome {
    let (by, now) = (world.actor.name.clone(), world.now());
    let found = world.data.work.known_job_mut(app, job)?;
    found.paused = paused;
    found.owed = false;
    found.waiting = false;
    found.by = by;
    found.changed = now;
    found.schedule_next(now);
    Ok(Receipt::note(if paused {
        format!("Paused {job}. A run that is going now is not stopped.")
    } else {
        format!("Resumed {job}. Runs that were due while it was paused are not made up.")
    }))
}

pub fn run_now(world: &mut World, app: &str, job: &str) -> Outcome {
    world.app(app)?;
    world.data.work.known_job(app, job)?;
    let me = world.actor.name.clone();
    match fire(world, app, job, Trigger::Manual, &me, 1) {
        Fired::Started => Ok(Receipt::note(format!("Started {job}."))),
        Fired::Waiting => Ok(Receipt::note(format!(
            "{job} is still running. This run starts when that one ends."
        ))),
        Fired::Not(why, message) => Err(Refusal::new(why, message)),
    }
}

pub fn delete(world: &mut World, app: &str, job: &str) -> Outcome {
    let work = &mut world.data.work;
    if work.job(app, job).is_none() {
        return Err(Refusal::new(
            Why::Missing,
            format!("{app} has no job called {job}. It may already be deleted."),
        ));
    }
    work.jobs
        .retain(|known| !(known.app == app && known.spec.name == job));
    Ok(Receipt::note(format!(
        "Deleted {job}. Its past runs stay in the list."
    )))
}

pub fn stop(world: &mut World, id: u64) -> Outcome {
    let (by, now) = (world.actor.name.clone(), world.now());
    let run = world.data.work.going_run_mut(id)?;
    run.state = RunState::Stopped { by };
    run.ended = Some(now);
    let (app, name) = (run.app.clone(), run.job.clone());
    start_waiting(world, &app, &name);
    Ok(Receipt::note(format!(
        "Stopped the run of {name}. Whatever it had done stays done."
    )))
}

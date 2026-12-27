//! Scheduled jobs: made, changed, paused, run now, deleted; and the
//! scheduler, which runs each job at the times its schedule names, read in
//! the job's zone.
//!
//! A run is a fresh container of the live release ([`super::once`]); it
//! ends when that container exits, and its exit code is its result. The
//! rest is the simulation's: the overlap rule, timeouts, retries straight
//! away, catching up on a run that was missed, and one entry that counts
//! for the same skip or miss again and again.
//!
//! A job that came due while Havn was not running is not run late as if on
//! time: the times it missed are recorded as one missed entry, and a job
//! that catches up runs once, as soon as Havn is back.

use std::time::Duration;

use havn_types::Timestamp;
use havn_ui_contract::clock::Zone;
use havn_ui_contract::data::work::{Data, Job, JobSpec, Overlap, Run, RunState, Schedule, Trigger};
use havn_ui_contract::data::{Outcome, Receipt, Refusal, Why};

use super::next_id;
use super::once::{self, Ending, Purpose, Task};
use crate::world::World;

/// A due time noticed later than this was missed while Havn was not
/// running.
const LATE_AFTER_SECS: i64 = 60;
/// The most missed times counted after a long stop.
const MOST_COUNTED: u32 = 10_000;

/// Records a run that did not start.
fn did_not_run(
    world: &mut World,
    (app, job, command): (&str, &str, &str),
    trigger: Trigger,
    state: RunState,
    times: u32,
) {
    let now = world.now();
    let work = &mut world.data.work;
    if work.happened_again((app, job), &state, times, now) {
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
            times,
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
    (app_name, name): (&str, &str),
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
    let what = (app_name, name, command.as_str());
    let skip = |world: &mut World, why: &str| {
        let state = RunState::Skipped {
            why: why.to_owned(),
        };
        did_not_run(world, what, trigger, state, 1);
    };
    let Some(live) = app.live_release() else {
        skip(world, "nothing is deployed yet");
        return Fired::Not(
            Why::Refused,
            format!("{app_name} has nothing deployed, so there is no release to run it in."),
        );
    };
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
    let node = match once::room_for(world, &app) {
        Ok(node) => node,
        Err(reasons) => {
            let why = once::no_room(&reasons);
            let state = RunState::Missed { why: why.clone() };
            did_not_run(world, what, trigger, state, 1);
            if job.spec.catch_up
                && let Ok(job) = world.data.work.known_job_mut(app_name, name)
            {
                job.owed = true;
            }
            return Fired::Not(Why::NoRoom, format!("{name} did not start: {why}."));
        }
    };
    let run = Run {
        id: next_id(world),
        app: app_name.to_owned(),
        job: name.to_owned(),
        command,
        trigger,
        by: by.to_owned(),
        started: world.now(),
        ended: None,
        state: RunState::Running,
        attempt,
        node: node.clone(),
        times: 1,
    };
    once::start(
        world,
        node,
        &app,
        live,
        Task {
            key: run.container(),
            purpose: Purpose::Run(run.id),
            command: &run.command,
            longest_secs: i64::from(job.spec.timeout_minutes) * 60,
        },
    );
    world.data.work.runs.insert(0, run);
    Fired::Started
}

/// Starts the run of the job that was waiting for the one before it, if any.
fn start_waiting(world: &mut World, app: &str, name: &str) {
    if let Some(trigger) = world.data.work.take_waiting(app, name) {
        fire(world, (app, name), trigger, "", 1);
    }
}

/// Records how runs ended, tries again those that went wrong, and starts a
/// run that was waiting for one of them.
pub fn ended(world: &mut World, endings: &[(Purpose, Ending)]) {
    let now = world.now();
    for (purpose, ending) in endings {
        let Purpose::Run(id) = *purpose else {
            continue;
        };
        let Some(run) = world.data.work.runs.iter_mut().find(|run| run.id == id) else {
            continue;
        };
        if !run.state.is_running() {
            // Stopped by a person meanwhile; that stands.
            continue;
        }
        run.state = match ending {
            Ending::Exited(0) => RunState::Succeeded,
            Ending::Exited(code) => RunState::Failed {
                exit: i32::try_from(*code).unwrap_or(i32::MAX),
            },
            Ending::TimedOut => RunState::TimedOut,
            Ending::DidNotStart(why) => RunState::Missed {
                why: format!("it did not start: {why}"),
            },
            Ending::Vanished { by } => RunState::Stopped {
                by: (*by).to_owned(),
            },
            Ending::Lost { server } => RunState::lost_with(server),
        };
        run.ended = Some(now);
        let (app, name, attempt) = (run.app.clone(), run.job.clone(), run.attempt);
        let may_retry = run.state.can_be_retried();
        let Some(job) = world.data.work.job(&app, &name).cloned() else {
            continue;
        };
        // A job made since under the name of the one that ran owes no retry.
        let again = may_retry && job.owns(id) && attempt <= job.spec.retries;
        let retry = |world| fire(world, (&app, &name), Trigger::Retry, "", attempt + 1);
        if !again || matches!(retry(world), Fired::Not(..)) {
            start_waiting(world, &app, &name);
        }
    }
}

/// Puts right what was noted while the server's clock was ahead. When it was
/// `far` ahead, no time it showed counts as served.
pub fn clock_set_back(work: &mut Data, now: Timestamp, far: bool) {
    for run in &mut work.runs {
        run.started = run.started.min(now);
        run.ended = run.ended.map(|ended| ended.min(now));
    }
    for job in &mut work.jobs {
        if far {
            job.served = None;
        }
        if job.next.is_some_and(|next| next > now) {
            job.schedule_next(now);
        }
    }
}

/// Jobs come due.
pub fn tick(world: &mut World) {
    let now = world.now();
    let due: Vec<(String, String, Option<Timestamp>)> = world
        .data
        .work
        .jobs
        .iter()
        .filter(|job| !job.paused)
        .filter(|job| job.owed || job.next.is_some_and(|next| next <= now))
        .map(|job| {
            (
                job.app.clone(),
                job.spec.name.clone(),
                job.next.filter(|next| *next <= now),
            )
        })
        .collect();
    for (app, name, due_at) in due {
        match due_at {
            Some(due_at) if (now.as_millis() - due_at.as_millis()) / 1_000 > LATE_AFTER_SECS => {
                missed_while_away(world, &app, &name, due_at);
            }
            Some(due_at) => {
                let fired = fire(world, (&app, &name), Trigger::Schedule, "", 1);
                if let Ok(job) = world.data.work.known_job_mut(&app, &name) {
                    // A run that starts on time settles one that was owed:
                    // the job is not then run a second time to catch up.
                    if matches!(fired, Fired::Started | Fired::Waiting) {
                        job.owed = false;
                        job.served = job.served.max(Some(due_at));
                    }
                    job.schedule_next(now);
                }
            }
            None => {
                let room = world
                    .data
                    .app(&app)
                    .is_some_and(|found| once::room_for(world, found).is_ok());
                if room {
                    // A server can take the run that was missed.
                    if let Ok(job) = world.data.work.known_job_mut(&app, &name) {
                        job.owed = false;
                    }
                    fire(world, (&app, &name), Trigger::CatchUp, "", 1);
                }
            }
        }
    }
    world.data.work.trim_runs();
}

/// The job was due at `due_at` and later while Havn was not running.
fn missed_while_away(world: &mut World, app: &str, name: &str, due_at: Timestamp) {
    let now = world.now();
    let Some(job) = world.data.work.job(app, name).cloned() else {
        return;
    };
    let late = now.minus(Duration::from_secs(LATE_AFTER_SECS as u64));
    let (times, last_due) = count_due(&job.spec, due_at, late);
    did_not_run(
        world,
        (app, name, &job.spec.command),
        Trigger::Schedule,
        RunState::Missed {
            why: "Havn was not running when it was due".to_owned(),
        },
        times,
    );
    if let Ok(job) = world.data.work.known_job_mut(app, name) {
        if job.spec.catch_up {
            job.served = job.served.max(Some(last_due));
        }
        job.schedule_next(now);
    }
    if job.spec.catch_up {
        fire(world, (app, name), Trigger::CatchUp, "", 1);
    }
}

/// How many times the job was due from `first` to `until`, and when last.
fn count_due(spec: &JobSpec, first: Timestamp, until: Timestamp) -> (u32, Timestamp) {
    let mut times = 1;
    let mut at = first;
    let Ok(schedule) = Schedule::parse(&spec.cron) else {
        return (times, at);
    };
    while times < MOST_COUNTED {
        match schedule.next_after(at, spec.zone) {
            Some(next) if next <= until => {
                times += 1;
                at = next;
            }
            _ => break,
        }
    }
    (times, at)
}

pub fn save(world: &mut World, app: &str, original: Option<String>, spec: JobSpec) -> Outcome {
    let me = world.actor.name.clone();
    let now = world.now();
    world.app(app)?;
    let first_run = world.work.last_id + 1;
    let work = &mut world.data.work;
    work.check_job(app, original.as_deref(), &spec)?;
    let name = spec.name.clone();
    let fixed = fixed_offset(spec.zone);
    let note = match original {
        Some(old) => {
            for run in &mut work.runs {
                if run.app == app && run.job == old {
                    run.job.clone_from(&name);
                }
            }
            if let Ok(job) = work.known_job_mut(app, &old) {
                job.spec = spec;
                job.by = me;
                job.changed = now;
                job.schedule_next(now);
            }
            format!("Saved {name}. A run that is going now finishes as it started.")
        }
        None => {
            let mut job = Job {
                app: app.to_owned(),
                spec,
                paused: false,
                by: me,
                changed: now,
                first_run,
                next: None,
                served: None,
                owed: false,
                waiting: false,
            };
            job.schedule_next(now);
            work.jobs.push(job);
            format!("Created {name}.")
        }
    };
    Ok(Receipt::note(format!("{note}{fixed}")))
}

/// What a person should know about a schedule read in the browser's zone:
/// it is a fixed offset, and does not follow daylight saving.
fn fixed_offset(zone: Zone) -> String {
    match zone {
        Zone::Browser(_) => format!(
            " Its times are read in {}, a fixed offset that does not follow daylight saving.",
            zone.label()
        ),
        Zone::Faroe | Zone::Utc | Zone::Named(_) => String::new(),
    }
}

pub fn pause(world: &mut World, app: &str, job: &str, paused: bool) -> Outcome {
    let me = world.actor.name.clone();
    let now = world.now();
    let found = world.data.work.known_job_mut(app, job)?;
    found.paused = paused;
    found.owed = false;
    found.waiting = false;
    found.by = me;
    found.changed = now;
    found.schedule_next(now);
    Ok(Receipt::note(if paused {
        format!("Paused {job}. A run that is going now is not stopped.")
    } else {
        format!("Resumed {job}. Runs that were due while it was paused are not made up.")
    }))
}

pub fn run_now(world: &mut World, app: &str, job: &str) -> Outcome {
    let me = world.actor.name.clone();
    world.app(app)?;
    world.data.work.known_job(app, job)?;
    match fire(world, (app, job), Trigger::Manual, &me, 1) {
        Fired::Started => Ok(Receipt::note(format!("Started {job}."))),
        Fired::Waiting => Ok(Receipt::note(format!(
            "{job} is still running. This run starts when that one ends."
        ))),
        Fired::Not(why, message) => Err(Refusal::new(why, message)),
    }
}

pub fn delete(world: &mut World, app: &str, job: &str) -> Outcome {
    if world.data.work.job(app, job).is_none() {
        return Err(Refusal::new(
            Why::Missing,
            format!("{app} has no job called {job}. It may already be deleted."),
        ));
    }
    world
        .data
        .work
        .jobs
        .retain(|known| !(known.app == app && known.spec.name == job));
    Ok(Receipt::note(format!(
        "Deleted {job}. Its past runs stay in the list."
    )))
}

pub fn stop(world: &mut World, id: u64) -> Outcome {
    let me = world.actor.name.clone();
    let now = world.now();
    let run = world.data.work.going_run_mut(id)?;
    run.state = RunState::Stopped { by: me };
    run.ended = Some(now);
    let (app, name) = (run.app.clone(), run.job.clone());
    once::stop(world, Purpose::Run(id));
    start_waiting(world, &app, &name);
    Ok(Receipt::note(format!(
        "Stopped the run of {name}. Whatever it had done stays done."
    )))
}

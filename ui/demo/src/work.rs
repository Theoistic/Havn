//! Logs, scheduled jobs and one-off commands.
//!
//! Containers write a line every few seconds. Jobs come due by their
//! schedules as time passes and run for a while; what a job or a command
//! does is made up, but by rules a person can use to try things out:
//! `sleep 90` takes ninety seconds, `exit 3` and `false` fail, anything
//! else takes a few seconds and succeeds.

mod commands;
mod jobs;
mod logs;
mod seed;

use std::collections::{BTreeMap, BTreeSet};

use havn_ui_core::data::Outcome;
use havn_ui_core::data::apps::App;
use havn_ui_core::data::cluster::reasons_text;
use havn_ui_core::data::work::{Cmd, Level};

use crate::World;

pub use seed::seed;

/// Moments are counted from here, so the past has numbers too.
const EPOCH: u64 = 10_000_000;

/// What the simulation keeps to itself about logs, jobs and commands.
#[derive(Clone, Debug, Default)]
pub(crate) struct Keep {
    /// The number the last run or command got.
    last_id: u64,
    /// How each run and command that is going will end, by its number.
    fates: BTreeMap<u64, Fate>,
    /// Restarts already written into the logs, by container.
    restarts_seen: BTreeMap<String, u32>,
}

/// How long something runs, and the exit code it ends with.
#[derive(Clone, Copy, Debug)]
struct Fate {
    takes_secs: i64,
    ends_with: i32,
}

/// How long a command takes and how it ends, by rules a person can use:
/// `sleep N` takes N seconds; `exit N` and `false` fail.
fn fate(command: &str, key: &str) -> Fate {
    let words: Vec<&str> = command.split_whitespace().collect();
    let after = |word: &str| {
        words
            .iter()
            .position(|w| *w == word)
            .and_then(|at| words.get(at + 1))
            .and_then(|n| n.parse::<i64>().ok())
    };
    let takes_secs = after("sleep").map_or_else(
        || 4 + (World::noise(key, 3) * 5.0) as i64,
        |secs| secs.clamp(1, 100_000),
    );
    let ends_with = if words.contains(&"false") {
        1
    } else {
        after("exit").map_or(0, |code| code.clamp(0, 255) as i32)
    };
    Fate {
        takes_secs,
        ends_with,
    }
}

/// The server a job run or a one-off command of `app` would start on.
fn room_for(world: &World, app: &App) -> Result<String, Vec<(String, String)>> {
    world.data.place(app, &app.one_off())
}

fn no_room(reasons: &[(String, String)]) -> String {
    format!("no server could take it: {}", reasons_text(reasons))
}

fn next_id(world: &mut World) -> u64 {
    world.work.last_id += 1;
    world.work.last_id
}

pub fn tick(world: &mut World) {
    let (moment, now) = (world.second + EPOCH, world.now());
    logs::write_all(world, moment, now);
    logs::trim(world);
    jobs::end(world);
    jobs::begin(world);
    commands::tick(world);

    // What belongs to an app that is gone goes with it.
    let data = &mut *world.data;
    let work = &mut data.work;
    work.keep_apps(&data.apps);
    work.trim_runs();
    work.trim_commands();
    forget_fates(world);
}

/// The servers that say nothing, and whether they have for so long that what
/// waits for one gives up.
fn silent(world: &World) -> BTreeMap<String, bool> {
    let nodes = world.data.cluster.nodes.iter();
    nodes
        .filter(|node| !node.state.is_reporting())
        .map(|node| (node.name.clone(), world.data.is_out_of_sight(&node.name)))
        .collect()
}

/// Nobody waits any longer for what runs once on the silent server `node`.
/// Answers how many runs and commands that ends.
pub(crate) fn give_up(world: &mut World, node: &str) -> usize {
    let count = world.data.work.going_on(node);
    jobs::lose(world, node);
    commands::lose(world, node);
    count
}

/// What is no longer going has met its fate.
fn forget_fates(world: &mut World) {
    let work = &world.data.work;
    let runs = work.runs.iter().map(|run| (run.id, &run.state));
    let commands = work
        .commands
        .iter()
        .map(|command| (command.id, &command.state));
    let going: BTreeSet<u64> = runs
        .chain(commands)
        .filter(|(_, state)| state.is_running())
        .map(|(id, _)| id)
        .collect();
    world.work.fates.retain(|id, _| going.contains(id));
}

pub fn exec(world: &mut World, command: Cmd) -> Outcome {
    match command {
        Cmd::LoadLogs {
            app,
            range,
            search,
            before,
        } => logs::load(world, &app, range, &search, before),
        Cmd::ExportLogs { app, lines, .. } => logs::export(world, &app, lines),
        Cmd::SaveJob {
            app,
            original,
            spec,
        } => jobs::save(world, app, original, spec),
        Cmd::PauseJob { app, job, paused } => jobs::pause(world, &app, &job, paused),
        Cmd::RunJob { app, job } => jobs::run_now(world, &app, &job),
        Cmd::DeleteJob { app, job } => jobs::delete(world, &app, &job),
        Cmd::StopRun { id } => jobs::stop(world, id),
        Cmd::RunCommand { app, command } => commands::run(world, app, &command),
        Cmd::StopCommand { id } => commands::stop(world, id),
    }
}

/// Things this area can make go wrong on request: a label for the demo
/// panel and what it does to the world.
pub fn scenarios() -> crate::Switches {
    vec![
        ("The nightly export is due now", |world| {
            let now = world.now();
            if let Ok(job) = world
                .data
                .work
                .known_job_mut("booking-api", "nightly-export")
            {
                job.paused = false;
                job.next = Some(now);
            }
        }),
        ("booking-api logs a burst of errors", |world| {
            let now = world.now();
            let writers: Vec<(String, String)> = world
                .data
                .cluster
                .of_process("booking-api", "web")
                .map(|c| (c.process.clone(), c.id.clone()))
                .collect();
            for round in 0..15 {
                for (process, id) in &writers {
                    logs::write(
                        &mut world.data.work,
                        now,
                        ("booking-api", process, id),
                        Level::Error,
                        format!(
                            "POST /api/bookings 500 the database did not answer within 5000ms (request {})",
                            9_000 + round
                        ),
                        None,
                    );
                }
            }
        }),
    ]
}

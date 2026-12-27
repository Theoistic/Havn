//! Logs, scheduled jobs and one-off commands, and how each app is deployed.
//!
//! Ported from `ui/demo/src/work.rs`, whose refusals, notes and rules are
//! the specification. What is real here:
//!
//! - logs: what every container writes is read from the runtime's log
//!   stream ([`collect`]), given a level ([`level`]), kept at hand in the
//!   snapshot (the newest 120 per app, 600 in all) and on disk for
//!   `log_days` ([`store`]), where the log page's longer ranges are
//!   searched. A restart leaves a line saying why. Lines outlive their
//!   containers and go with their app ([`logs`]);
//! - jobs: a scheduler reads each job's cron schedule in its zone, with the
//!   overlap rule, timeout, retries, pause, "run now" and catch-up, and runs
//!   each run as a fresh container of the live release ([`jobs`]);
//! - one-off commands: the same kind of container, its output on the page,
//!   stopped on request or after an hour ([`commands`]). The release command
//!   of a deploy is run by the same mechanism ([`once`]) and is the deploy's;
//! - deploy set-ups: every source can be chosen and is checked and kept;
//!   images and Git repositories can be deployed ([`setup`]).

mod collect;
mod commands;
mod jobs;
mod level;
mod logs;
pub(crate) mod once;
mod setup;
mod store;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use havn_types::Timestamp;
use havn_ui_contract::data::work::{Cmd, Older};
use havn_ui_contract::data::{Outcome, Snapshot};
use serde::{Deserialize, Serialize};

use crate::observe::{Listing, Observation};
use crate::store::StoreError;
use crate::world::World;

pub use collect::{Collector, Heard};
pub(crate) use logs::{Read, Reading};
pub(crate) use setup::{cannot_build, configure};

/// What this area keeps for itself, beside its part of the snapshot.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Work {
    /// The id the last run or command got. Ids are never given twice: the
    /// containers of runs and commands are named after them.
    #[serde(default)]
    pub(crate) last_id: u64,
    /// How many lines of each runtime container have been taken in, by its
    /// server and the runtime's id: lines read again are recognised by
    /// position.
    #[serde(default)]
    pub(crate) cursors: BTreeMap<String, BTreeMap<String, u64>>,
    /// Restarts of each container already marked in its log.
    restarts_marked: BTreeMap<String, u32>,
    /// One-off containers started and not removed yet.
    pub(crate) onces: Vec<once::Once>,
    /// Lines from before this were let go early, for room.
    trimmed_until: Option<Timestamp>,

    // Rebuilt on every start, not kept in the state file.
    /// What each container wrote last, to know a stack trace that goes on.
    #[serde(skip)]
    entries: BTreeMap<String, level::Entry>,
    #[serde(skip)]
    store: store::LogStore,
    /// The apps' shelves as of the last sweep of the store.
    #[serde(skip)]
    shelves: BTreeSet<String>,
    #[serde(skip)]
    swept: Option<Timestamp>,
    /// Whether the store failed last time, so a full disk is reported
    /// once and not every second.
    #[serde(skip)]
    store_failing: bool,
    /// The servers that have said what runs there since the state was
    /// loaded.
    #[serde(skip)]
    looked_at: BTreeSet<String>,
    /// The lines the last command asked for, until the engine takes this.
    #[serde(skip)]
    reading: Option<Reading>,
    /// How many searches were asked for since Havn started.
    #[serde(skip)]
    searches: u64,
    /// What each viewer's last search of older lines found, and which
    /// search that was, by [`crate::identity::viewer_key`].
    #[serde(skip)]
    older: BTreeMap<String, (u64, Older)>,
}

impl Work {
    /// Whether the one-off container `key` is one this area still keeps a
    /// record of.
    pub(crate) fn tracks_once(&self, key: &str) -> bool {
        self.onces.iter().any(|once| once.key == key)
    }

    /// The program of `container` began anew: what it writes does not go on
    /// with what the one before it wrote last.
    pub(crate) fn began_anew(&mut self, container: &str) {
        self.entries.remove(container);
    }

    /// Whether the one-off container `key` is still to run to its end.
    pub(crate) fn wants_once(&self, key: &str) -> bool {
        let mut onces = self.onces.iter();
        onces.any(|once| once.key == key && !once.settled)
    }

    /// Whether a one-off container on `server` is to run to its end still, or
    /// is not removed yet.
    pub(crate) fn runs_on(&self, server: &str) -> bool {
        self.onces.iter().any(|once| once.node == server)
    }

    /// What the last command asked to have read, to be run without the
    /// engine's lock.
    pub(crate) fn take_reading(&mut self) -> Option<Reading> {
        self.reading.take()
    }

    /// Keeps what the search `number` found for the viewer who asked,
    /// unless one they asked for later was faster.
    pub(crate) fn found(&mut self, viewer: String, number: u64, older: Older) {
        let kept = self.older.get(&viewer);
        if kept.is_none_or(|(kept, _)| *kept < number) {
            self.older.insert(viewer, (number, older));
        }
    }

    /// `viewer` is gone, and what they had asked for goes too.
    pub(crate) fn forget_viewer(&mut self, viewer: &str) {
        self.older.remove(viewer);
    }

    /// Keeps log lines under `dir`, the data directory, or in memory
    /// without one.
    pub fn attach(&mut self, dir: Option<&Path>) -> Result<(), StoreError> {
        self.store = match dir {
            Some(dir) => store::LogStore::open(dir).map_err(|source| StoreError::Io {
                path: dir.to_owned(),
                source,
            })?,
            None => store::LogStore::default(),
        };
        Ok(())
    }
}

/// Puts the older lines `viewer` asked for into their view.
pub(crate) fn view(world: &World, viewer: &str, view: &mut Snapshot) {
    let found = world.work.older.get(viewer);
    view.work.older = found.map(|(_, older)| older.clone());
}

pub fn exec(world: &mut World, command: Cmd) -> Outcome {
    match command {
        Cmd::LoadLogs {
            app,
            range,
            search,
            before,
        } => logs::load(world, &app, range, &search, before),
        Cmd::ExportLogs {
            app,
            lines,
            range,
            filter,
            until,
        } => logs::export(world, &app, lines, range, filter, until),
        Cmd::SaveJob {
            app,
            original,
            spec,
        } => jobs::save(world, &app, original, spec),
        Cmd::PauseJob { app, job, paused } => jobs::pause(world, &app, &job, paused),
        Cmd::RunJob { app, job } => jobs::run_now(world, &app, &job),
        Cmd::DeleteJob { app, job } => jobs::delete(world, &app, &job),
        Cmd::StopRun { id } => jobs::stop(world, id),
        Cmd::RunCommand { app, command } => commands::run(world, &app, &command),
        Cmd::StopCommand { id } => commands::stop(world, id),
    }
}

/// The server's clock was ahead, `far` or a little, and was set right.
pub fn clock_set_back(world: &mut World, far: bool) {
    let now = world.now();
    jobs::clock_set_back(&mut world.data.work, now, far);
    for once in &mut world.work.onces {
        once.started = once.started.min(now);
        once.exited = once.exited.map(|(at, code)| (at.min(now), code));
        once.heard = once.heard.map(|at| at.min(now));
    }
    world.work.swept = None;
}

pub fn tick(world: &mut World, observation: &Observation) {
    // What started comes first, so a command's page says so before the
    // lines it wrote; what ended comes after the lines, so they are all in.
    let mut news = once::News::default();
    for (server, reading) in &observation.servers {
        // Of a server that did not answer nothing is known, and nothing is
        // decided.
        if let Listing::Said(listed) = &reading.listing {
            let first_look = world.work.looked_at.insert(server.clone());
            let heard = &reading.heard;
            once::watch(world, server, listed, heard, first_look, &mut news);
        }
    }
    for server in out_of_sight(world) {
        news.ended.extend(once::lose_overdue(world, &server));
    }
    commands::started(world, &news.started);
    crate::deploys::release_command_started(world, &news.started);
    logs::take(world, observation);
    ended(world, &news.ended);
    commands::still_running(world, &news.running);
    jobs::tick(world);
    forget_what_is_gone(world);
    logs::sweep(world);
}

fn out_of_sight(world: &World) -> Vec<String> {
    let nodes = world.data.cluster.nodes.iter();
    nodes
        .filter(|node| world.data.is_out_of_sight(&node.name))
        .map(|node| node.name.clone())
        .collect()
}

/// Records how one-off containers ended, with whatever each was for.
fn ended(world: &mut World, endings: &[(once::Purpose, once::Ending)]) {
    jobs::ended(world, endings);
    commands::ended(world, endings);
    crate::deploys::release_command_ended(world, endings);
}

/// Nobody waits any longer for what runs once on the silent `server`. Answers
/// how many runs and commands that ends.
pub(crate) fn give_up(world: &mut World, server: &str) -> usize {
    let count = world.data.work.going_on(server);
    let lost = once::lose(world, server, |_| true);
    ended(world, &lost);
    count
}

/// `server` was taken out, and with it the one-off containers that ran there.
pub(crate) fn server_removed(world: &mut World, server: &str) {
    give_up(world, server);
    world.work.onces.retain(|once| once.node != server);
    world.work.cursors.remove(server);
    world.work.looked_at.remove(server);
}

/// What belongs to an app that is gone goes with it.
fn forget_what_is_gone(world: &mut World) {
    let apps = &world.data.apps;
    let work = &mut world.data.work;
    work.keep_apps(apps);
    // An earlier version kept one answer here for everybody.
    work.older = None;
    world
        .work
        .older
        .retain(|_, (_, older)| apps.iter().any(|app| app.name == older.app));
}

/// Hands out the next id for a run or a command.
fn next_id(world: &mut World) -> u64 {
    world.work.last_id += 1;
    world.work.last_id
}

#[cfg(test)]
mod tests {
    use havn_ui_contract::data::apps;
    use havn_ui_contract::data::work::LogRange;

    use super::*;

    #[test]
    fn a_slow_search_does_not_replace_one_asked_for_later() {
        let mut world = World::new(Timestamp::from_millis(1_797_695_880_000));
        let name = "shop".to_owned();
        crate::apps::exec(&mut world, apps::Cmd::Create { name }).unwrap();
        let mut ask = |range| {
            let command = Cmd::LoadLogs {
                app: "shop".to_owned(),
                range,
                search: String::new(),
                before: None,
            };
            exec(&mut world, command).unwrap();
            world.work.take_reading().unwrap()
        };
        let (day, hour) = (ask(LogRange::Day), ask(LogRange::Hour));
        for reading in [hour, day] {
            let Read::Page(number, older) = reading.run().unwrap() else {
                panic!("a page was asked for")
            };
            world.work.found("ann".to_owned(), number, older);
        }
        assert_eq!(world.work.older["ann"].1.range, LogRange::Hour);
    }
}

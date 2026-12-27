//! One-off containers: a fresh container of a release of an app that runs
//! one command and ends. Job runs, one-off commands and the release command
//! of a deploy are all run this way; this module starts them, watches them,
//! stops them, and removes them once their end is on record.
//!
//! Each one has a key, which is its label in the runtime and the name its
//! lines are filed under: `shop-nightly-export-run-17` for a run of a job,
//! `shop-command-18` for a command, `shop-release-19` for the release
//! command of deploy 19.

use std::collections::BTreeSet;

use havn_types::Timestamp;
use havn_ui_contract::data::apps::{App, Release};
use havn_ui_contract::data::cluster::reasons_text;
use serde::{Deserialize, Serialize};

use crate::observe::{Listed, Seen};
use crate::ops::{OnceSpec, Op};
use crate::work::Heard;
use crate::world::{Place, World};

/// How long after a container exited its last lines are waited for, if
/// the runtime has not said its log is complete: so long without another
/// line, and in all.
const LAST_LINES_SECS: i64 = 5;
const LAST_LINES_MOST_SECS: i64 = 600;

/// What a one-off container is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Purpose {
    /// The run of a job with this id.
    Run(u64),
    /// The one-off command with this id.
    Command(u64),
    /// The release command of the deploy with this id.
    Release(u32),
}

impl Purpose {
    /// What the container is told it runs as, where a process gets its name.
    const fn process(self) -> &'static str {
        match self {
            Self::Run(_) => "job",
            Self::Command(_) => "command",
            Self::Release(_) => "release",
        }
    }
}

/// A one-off container Havn started and has not removed yet.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Once {
    pub key: String,
    pub app: String,
    /// The server it is on.
    #[serde(default)]
    pub node: String,
    pub purpose: Purpose,
    pub release: u32,
    pub started: Timestamp,
    /// It is stopped once it has run this long.
    pub longest_secs: i64,
    /// The runtime has shown it running or ended.
    pub seen: bool,
    /// When it was first seen to have exited, and with what code.
    pub exited: Option<(Timestamp, i64)>,
    /// When a line of it was last taken in after that.
    #[serde(default)]
    pub heard: Option<Timestamp>,
    /// Its end is on record; the container only has to go.
    pub settled: bool,
}

impl Once {
    fn ran_too_long(&self, now: Timestamp) -> bool {
        (now.as_millis() - self.started.as_millis()) / 1_000 >= self.longest_secs
    }
}

/// How a one-off container ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ending {
    Exited(i64),
    /// It ran past its time and was stopped.
    TimedOut,
    /// It never ran: the runtime could not create or start it.
    DidNotStart(String),
    /// The container went away before it ended, taken by `by`.
    Vanished {
        by: &'static str,
    },
    /// This server went away before it ended. It may still run there.
    Lost {
        server: String,
    },
}

/// What happened to the one-off containers in a tick.
#[derive(Debug, Default)]
pub struct News {
    /// Seen for the first time: it started. That can be one whose end is on
    /// record already, since it was called off as it began.
    pub started: Vec<Purpose>,
    pub ended: Vec<(Purpose, Ending)>,
    /// Still running, and running for this many whole seconds.
    pub running: Vec<(Purpose, i64)>,
}

/// The server a one-off container of `app` would start on, or for each
/// server why it cannot.
pub fn room_for(world: &World, app: &App) -> Result<String, Vec<(String, String)>> {
    world.data.place(app, &app.one_off())
}

/// The reasons no server could take it, as a person reads them.
pub fn no_room(reasons: &[(String, String)]) -> String {
    format!("no server could take it: {}", reasons_text(reasons))
}

/// What a one-off container is started for.
pub struct Task<'a> {
    pub key: String,
    pub purpose: Purpose,
    pub command: &'a str,
    /// It is stopped once it has run this long.
    pub longest_secs: i64,
}

/// Starts a one-off container of `app` at `release` for `task`. The caller
/// has checked that there is room on the server `node`.
pub fn start(world: &mut World, node: String, app: &App, release: &Release, task: Task<'_>) {
    let Task {
        key,
        purpose,
        command,
        longest_secs,
    } = task;
    let limits = match purpose {
        Purpose::Release(_) => app.release_one_off(),
        Purpose::Run(_) | Purpose::Command(_) => app.one_off(),
    };
    // The environment the app's processes get, linked databases included.
    let env = crate::config::environment(world, &app.name, purpose.process(), release.version);
    let spec = OnceSpec {
        networks: world.networks(&app.name, &node),
        key: key.clone(),
        app: app.name.clone(),
        release: release.version,
        image: release.image.clone(),
        windows: app.windows,
        command: command.to_owned(),
        cpu: limits.cpu,
        memory: limits.memory,
        env,
        auth: crate::system::pull_auth(world, &release.image),
    };
    world.work.onces.push(Once {
        key,
        app: app.name.clone(),
        node: node.clone(),
        purpose,
        release: release.version,
        started: world.now(),
        longest_secs,
        seen: false,
        exited: None,
        heard: None,
        settled: false,
    });
    match purpose {
        // Never twice, whatever happens to Havn.
        Purpose::Release(_) => world.op_once_saved(&node, Op::RunOnce(spec)),
        Purpose::Run(_) | Purpose::Command(_) => world.op(&node, Op::RunOnce(spec)),
    }
}

/// Stops the one-off container for `purpose`, whose end is already on
/// record. One that has ended or never was is left alone.
pub fn stop(world: &mut World, purpose: Purpose) {
    let mut onces = world.work.onces.iter_mut();
    let Some(once) = onces.find(|once| once.purpose == purpose && !once.settled) else {
        return;
    };
    once.settled = true;
    let (key, app, node) = (once.key.clone(), once.app.clone(), once.node.clone());
    // A silent server is asked once it is back.
    if world.answers(&node) {
        remove(world, &node, key, &app);
    }
}

/// Asks `server` for the container `key` to go, which has as long to stop as
/// those of the processes of `app`.
fn remove(world: &mut World, server: &str, key: String, app: &str) {
    let grace = crate::config::stop_grace(world, app);
    world.op(server, Op::RemoveOnce { key, grace });
}

/// Those on the silent `server` that `are_over` are not waited for any longer.
/// Their containers stay on record, to be removed should it come back.
pub fn lose(
    world: &mut World,
    server: &str,
    are_over: impl Fn(&Once) -> bool,
) -> Vec<(Purpose, Ending)> {
    let onces = world.work.onces.iter_mut();
    let going = onces.filter(|once| once.node == server && !once.settled);
    let mut lost = Vec::new();
    for once in going.filter(|once| are_over(once)) {
        once.settled = true;
        let server = server.to_owned();
        lost.push((once.key.clone(), once.purpose, Ending::Lost { server }));
    }
    lost.into_iter()
        .map(|(key, purpose, ending)| {
            // One that never went out must not start when it is back.
            world.forget_unsaved(&key);
            (purpose, ending)
        })
        .collect()
}

/// [`lose`], for those nobody can wait for now that `server` is out of sight:
/// a release command holds up its deploy, and any other has had its time.
pub fn lose_overdue(world: &mut World, server: &str) -> Vec<(Purpose, Ending)> {
    let now = world.now();
    lose(world, server, |once| {
        matches!(once.purpose, Purpose::Release(_)) || once.ran_too_long(now)
    })
}

/// The servers the containers of earlier release commands of `app` are on
/// still.
pub fn release_commands<'a>(world: &'a World, app: &'a str) -> impl Iterator<Item = &'a str> {
    let onces = world.work.onces.iter();
    let of_app = onces.filter(move |once| once.app == app);
    of_app
        .filter(|once| matches!(once.purpose, Purpose::Release(_)))
        .map(|once| once.node.as_str())
}

/// What `key` on `server` is for, while its container is known.
pub fn purpose_of(world: &World, server: &str, key: &str) -> Option<Purpose> {
    let mut onces = world.work.onces.iter();
    let once = onces.find(|once| once.node == server && once.key == key)?;
    Some(once.purpose)
}

/// Compares what the runtime of `server` shows with what was started there:
/// which started, which ended and how, which went on too long. Containers
/// whose end is on record are removed, and so are one-off containers nothing
/// knows of. `first_look` says that Havn started since it last looked.
pub fn watch(
    world: &mut World,
    server: &str,
    listed: &Listed,
    heard: &Heard,
    first_look: bool,
    news: &mut News,
) {
    let seen = &listed.onces;
    let now = world.now();
    let lines = heard.lines.iter();
    let wrote: BTreeSet<&str> = lines.map(|line| line.container.as_str()).collect();
    let mut leaving = Vec::new();
    let mut onces = std::mem::take(&mut world.work.onces);
    let apps: Vec<String> = world.data.apps.iter().map(|app| app.name.clone()).collect();
    onces.retain_mut(|once| {
        if once.node != server {
            return true;
        }
        let place = Place::new(server, &once.key);
        let shown = seen.get(&once.key);
        if shown.is_some_and(|shown| shown.running || shown.exit_code.is_some()) && !once.seen {
            once.seen = true;
            news.started.push(once.purpose);
        }
        if once.settled || !apps.contains(&once.app) {
            // Its end is on record, or its app is gone: it only has to go.
            // A removal that failed is simply asked for again.
            world.forget_unsaved(&once.key);
            world.failures.remove(&place);
            let busy = world.busy.contains_key(&place);
            if shown.is_none() && !busy {
                return false;
            }
            if !busy {
                leaving.push((once.key.clone(), once.app.clone()));
            }
            once.settled = true;
            return true;
        }
        let busy = world.busy.contains_key(&place);
        // One that began all the same is what it is: its server went away
        // before it could say so.
        let began = shown.is_some_and(|shown| !shown.created);
        if let Some(failure) = world.failures.remove(&place).filter(|_| !began) {
            news.ended
                .push((once.purpose, Ending::DidNotStart(failure)));
            once.settled = true;
            leaving.push((once.key.clone(), once.app.clone()));
            return true;
        }
        match shown {
            // Made and never started, with nothing on its way to start it:
            // a restart of Havn came between.
            Some(shown) if shown.created && !busy => {
                let why = "Havn restarted before it began".to_owned();
                news.ended.push((once.purpose, Ending::DidNotStart(why)));
                once.settled = true;
                leaving.push((once.key.clone(), once.app.clone()));
            }
            Some(shown) => {
                if once.exited.is_some() && wrote.contains(once.key.as_str()) {
                    once.heard = Some(now);
                }
                if let Some(ending) = ending(once, shown, heard, now) {
                    news.ended.push((once.purpose, ending));
                    once.settled = true;
                    leaving.push((once.key.clone(), once.app.clone()));
                } else if shown.running {
                    news.running.push((
                        once.purpose,
                        (now.as_millis() - once.started.as_millis()) / 1_000,
                    ));
                }
            }
            // On its way: the op that makes it has not ended yet, which is a
            // pull of its image that may never end, or has not begun, while
            // the state cannot be saved.
            None if busy => {
                if once.ran_too_long(now) {
                    news.ended.push((once.purpose, Ending::TimedOut));
                    once.settled = true;
                }
            }
            None => {
                let by = if first_look {
                    "a restart of Havn"
                } else {
                    "the container engine"
                };
                news.ended.push((once.purpose, Ending::Vanished { by }));
                return false;
            }
        }
        true
    });
    world.work.onces = onces;

    // One-off containers that no record names: left over from records
    // trimmed away or from an older state file. As in `cluster`, one of
    // another server is none of them.
    for (key, _) in seen.iter().filter(|(_, seen)| seen.ours) {
        let mut onces = world.work.onces.iter();
        let known = onces.any(|once| once.key == *key);
        if !known && !world.is_busy(server, key) {
            leaving.push((key.clone(), String::new()));
        }
    }
    for (key, app) in leaving {
        remove(world, server, key, &app);
    }
}

/// How `once` has ended, if it has.
fn ending(once: &mut Once, shown: &Seen, heard: &Heard, now: Timestamp) -> Option<Ending> {
    if shown.running {
        return once.ran_too_long(now).then_some(Ending::TimedOut);
    }
    let code = shown.exit_code?;
    let (exited_at, _) = *once.exited.get_or_insert((now, code));
    let all_read = heard.complete.contains(&once.key);
    let secs_since = |then: Timestamp| (now.as_millis() - then.as_millis()) / 1_000;
    let quiet = secs_since(once.heard.unwrap_or(exited_at)) >= LAST_LINES_SECS;
    let enough = secs_since(exited_at) >= LAST_LINES_MOST_SECS;
    (all_read || quiet || enough).then_some(Ending::Exited(code))
}

//! Servers and what can be asked about one container.
//!
//! Ported from `ui/demo/src/nodes.rs`; what is refused there is refused here
//! ([`check`](havn_ui_contract::data::nodes::check)). Real, for every server:
//! its details from its own operating system ([`crate::host`]) and from what
//! its container engine keeps on disk; closing it for new containers and
//! opening it again; cleaning up unused images, the build cache and stopped
//! containers, also by itself once the disk is nearly full ([`cleaning`]), and
//! deleting an unused volume by name, removing nothing the person was not shown; a container's figures over a longer stretch, from
//! [`crate::container_history`]; and a command run inside a container, with
//! what it printed kept in memory: it can hold secrets, so it never reaches
//! the disk or a token.
//!
//! Its containers can be moved to other servers ([`emptying`]), and a server
//! can be taken out or given up on ([`leaving`]). What it still runs when it
//! is back serves again until the others do without it ([`returned`]). What
//! stayed on the disks of one that was taken out is looked for before anything
//! runs on a server that has its name ([`left_here`]).
//!
//! Refused, with the reason: rebooting and starting operating-system
//! services, which need more than an agent may do. What cannot be read
//! (system services, waiting updates, sensors without a limit) is left empty
//! and said under "Hardware and system".

mod cleaning;
mod commands;
mod describe;
mod emptying;
mod joining;
mod leaving;
mod left_here;
mod leftovers;
mod returned;
mod series;
mod standing_in;

use std::collections::{BTreeMap, BTreeSet};

use havn_runtime_api::{DiskUsage, RuntimeCaps, RuntimeInfo};
use havn_types::{ImageId, Timestamp};
use havn_ui_contract::data::Snapshot;
use havn_ui_contract::data::cluster::{Container, Node, NodeState};
use havn_ui_contract::data::nodes::{Detail, Happened, JoinToken, Junk, Ran, Series, words};
use havn_ui_contract::format;
use serde::{Deserialize, Serialize};

use crate::chores::{self, Chore, Cleaner, Target, Writing, Written};
use crate::config::volumes;
use crate::container_history::ContainerHistory;
use crate::host::HostSurvey;
use crate::observe::{Listing, Observation, Reading};
use crate::world::{Actor, Through, World, bring_back};
pub use commands::{exec, impossible};
use joining::Invitation;
pub(crate) use joining::is_too_old;
pub use joining::{Joined, Joining};
pub(crate) use left_here::is_looked_at;
pub(crate) use returned::take_back;

/// Lines kept in a server's history, and commands kept per installation.
const KEPT: usize = 20;
/// Seconds between two looks at what the engine keeps on disk.
const SURVEY_EVERY_SECS: u32 = 60;

/// Which servers there are beside the one Havn runs on, and which a person
/// closed. Kept apart from what the snapshot says of a server, so that a
/// silence does not open it.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Keep {
    /// Every server that joined, by its name.
    pub(crate) joined: BTreeMap<String, Joined>,
    /// Those that take no new containers, by name.
    pub(crate) closed: BTreeSet<String>,
    /// The containers each server may run still although Havn gave them up, by
    /// their names.
    pub(crate) given_up: BTreeMap<String, BTreeMap<String, Container>>,
    /// The names of servers that were taken out while something on their
    /// disks was on record.
    pub(crate) removed: BTreeSet<String>,
    /// The images on each server that came there for a release, also one that
    /// is forgotten by now. The others are somebody else's.
    images: BTreeMap<String, BTreeSet<ImageId>>,
    /// The token that lets the next server in.
    invitation: Option<Invitation>,
}

/// What this area keeps beside the snapshot. Rebuilt on every start; the
/// figures in `history` are on disk.
#[derive(Debug, Default)]
pub struct Local {
    /// What each server that said something since Havn started is like.
    about: BTreeMap<String, About>,
    /// What is known of one that did not.
    nothing: About,
    pub(crate) history: ContainerHistory,
    /// The figures each viewer asked for last, by
    /// [`crate::identity::viewer_key`].
    pub(crate) series: BTreeMap<String, Series>,
    /// Commands run inside containers, newest first.
    ran: Vec<Ran>,
    /// The join token in clear, for people to see until it is used. A restart
    /// of Havn forgets it, and it goes on working.
    join: Option<JoinToken>,
    /// What each server is asked to do, in order.
    chores: Vec<(String, Chore)>,
    pub(crate) writings: Vec<Writing>,
    /// The start of Havn has been written down.
    started: bool,
}

/// What Havn knows of one server.
#[derive(Debug, Default)]
pub(crate) struct About {
    /// The connection it was read over last, if there was one then.
    pub(crate) connection: Option<u64>,
    /// What its runtime can do.
    pub(crate) caps: RuntimeCaps,
    /// Its container engine, and what containers can use there.
    pub(crate) host: Option<RuntimeInfo>,
    /// What its operating system said last.
    pub(crate) survey: Option<HostSurvey>,
    /// Why it is silent, if it is. `None` until it was first asked.
    silent: Option<Option<String>>,
    /// Since when it answers: from before that nothing is known.
    pub(crate) back: Option<Timestamp>,
    /// What it still had of what was given up, until that is written down.
    came_back: words::CameBack,
    /// It was asked what is there of what stayed on its disks.
    is_looking: bool,
    /// Seconds until the disk is looked at again.
    survey_in: u32,
    /// Seconds until Havn may clean it up by itself again.
    cleans_again_in: u32,
    /// What the engine keeps on disk, as last looked at.
    usage: Option<DiskUsage>,
    /// What each kind of leftover would remove, as the person was shown.
    junk: BTreeMap<JunkKey, Vec<Target>>,
    /// Unused volumes, and since when Havn has seen each unused.
    unused_since: BTreeMap<String, Timestamp>,
    /// Volumes Havn saw mounted since it started.
    seen_mounted: BTreeSet<String>,
}

/// [`Junk`] as a map key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct JunkKey(u8);

impl From<Junk> for JunkKey {
    fn from(kind: Junk) -> Self {
        Self(match kind {
            Junk::Images => 0,
            Junk::BuildCache => 1,
            Junk::Stopped => 2,
        })
    }
}

impl Local {
    /// Asks `server` to do `chore` after those it was asked before.
    pub(crate) fn ask(&mut self, server: &str, chore: Chore) {
        self.chores.push((server.to_owned(), chore));
    }

    pub(crate) fn take_chores(&mut self) -> Vec<(String, Chore)> {
        std::mem::take(&mut self.chores)
    }

    pub(crate) fn take_writings(&mut self) -> Vec<Writing> {
        std::mem::take(&mut self.writings)
    }

    pub(crate) fn about(&self, server: &str) -> &About {
        self.about.get(server).unwrap_or(&self.nothing)
    }

    fn about_mut(&mut self, server: &str) -> &mut About {
        self.about.entry(server.to_owned()).or_default()
    }

    /// Keeps what `server` said of itself.
    pub(crate) fn take_in(&mut self, server: &str, reading: &Reading) {
        let about = self.about_mut(server);
        about.connection = reading.connection;
        // Known since it connected, also while its engine does not answer.
        if reading.connection.is_some() {
            about.caps = reading.caps;
        }
        if let Some(host) = &reading.host {
            about.host = Some(host.clone());
        }
        if let Some(survey) = &reading.report.survey {
            about.survey = Some(survey.clone());
        }
    }
}

/// Adds to `view` what is kept out of the shared state: the figures `actor`
/// asked for, and for a person the join token and what the commands run in
/// containers printed. What can hold secrets is not given to tokens: that,
/// and the command lines of the servers' programs.
pub(crate) fn view(world: &World, actor: &Actor, view: &mut Snapshot) {
    let viewer = crate::identity::viewer_key(actor);
    view.nodes.series = world.nodes.series.get(&viewer).cloned();
    match actor.through {
        Through::Trusted | Through::Session(_) => {
            view.nodes.ran.clone_from(&world.nodes.ran);
            view.nodes.join.clone_from(&world.nodes.join);
        }
        Through::Token | Through::Bootstrap => {
            let details = view.nodes.details.iter_mut();
            for program in details.flat_map(|detail| &mut detail.processes) {
                program.what.clear();
            }
        }
    }
}

fn detail_mut<'a>(world: &'a mut World, node: &str) -> Option<&'a mut Detail> {
    world
        .data
        .nodes
        .details
        .iter_mut()
        .find(|detail| detail.node == node)
}

/// Writes a line into the server's own history, newest first.
fn note(world: &mut World, node: &str, text: impl Into<String>) {
    let at = world.now();
    if let Some(detail) = detail_mut(world, node) {
        detail.log.insert(
            0,
            Happened {
                at,
                text: text.into(),
            },
        );
        detail.log.truncate(KEPT);
    }
}

// ---- time passing ----

pub fn tick(world: &mut World, observation: &Observation) {
    for (server, reading) in &observation.servers {
        for done in reading.chores.clone() {
            settle(world, server, done);
        }
    }
    for done in observation.written.clone() {
        match done {
            Written::Figures { failed } => world.nodes.history.write_again(failed),
            Written::History { ok: true } => {}
            Written::History { ok: false } => world.insight.history.write_again(),
        }
    }
    list_details(world);
    let nodes = world.data.cluster.nodes.clone();
    let about = &mut world.nodes.about;
    let is_there = |name: &String| nodes.iter().any(|node| node.name == *name);
    about.retain(|name, _| is_there(name));
    world.servers.images.retain(|name, _| is_there(name));
    for node in &nodes {
        if node.control_plane && !world.nodes.started {
            world.nodes.started = true;
            note(world, &node.name, "Havn started.");
        }
        if let Some(reading) = observation.servers.get(&node.name) {
            news(world, node, &reading.listing);
            describe::describe(world, node, &reading.report);
        }
        let about = world.nodes.about_mut(&node.name);
        let due = about.survey_in == 0 && node.state.is_reporting();
        if due {
            about.survey_in = SURVEY_EVERY_SECS;
        }
        about.survey_in = about.survey_in.saturating_sub(1);
        about.cleans_again_in = about.cleans_again_in.saturating_sub(1);
        if due {
            world.nodes.ask(&node.name, Chore::Survey);
        }
    }
    left_here::tick(world, observation);
    returned::tick(world);
    emptying::tick(world);
    leaving::forget_removed(world);
    world.data.plan_moves();
}

/// The server's clock was ahead: nothing a person or a move waits for lies
/// further away than it did when it began.
pub fn clock_set_back(world: &mut World) {
    let now = world.now();
    let moving = world.data.nodes.emptying.iter_mut();
    let moves = moving.flat_map(|emptying| &mut emptying.moving);
    let back = world
        .nodes
        .about
        .values_mut()
        .filter_map(|a| a.back.as_mut());
    bring_back(moves.map(|moving| &mut moving.since).chain(back), now);
    joining::clock_set_back(world);
}

/// Keeps details of the servers there are, and of no others.
fn list_details(world: &mut World) {
    let nodes = &world.data.cluster.nodes;
    let details = &mut world.data.nodes.details;
    details.retain(|detail| nodes.iter().any(|node| node.name == detail.node));
    for node in nodes {
        if !details.iter().any(|detail| detail.node == node.name) {
            details.push(describe::nothing_known(node, world.data.now));
        }
    }
}

/// Takes in how a chore of the server `node` ended.
fn settle(world: &mut World, node: &str, done: chores::Done) {
    match done {
        chores::Done::Ran(ran) => {
            world.nodes.ran.insert(0, ran);
            world.nodes.ran.truncate(KEPT);
        }
        chores::Done::Surveyed(Ok(usage)) => {
            volumes::measured(world, node, &usage.volumes);
            world.nodes.about_mut(node).usage = Some(usage);
            leftovers::work_out(world, node);
            cleaning::by_itself(world, node);
        }
        chores::Done::Surveyed(Err(why)) => {
            tracing::warn!(server = node, %why, "the container engine did not say what it keeps on disk");
        }
        chores::Done::CleanedUp {
            kind,
            freed,
            kept,
            by,
        } => {
            let what = kind.label().to_lowercase();
            let who = match &by {
                Cleaner::Person(name) => name.clone(),
                Cleaner::Havn { percent } => format!("The disk was {percent}% full, so Havn"),
            };
            let mut text = format!("{who} removed {} of {what}.", format::bytes(freed));
            if let Some(why) = cleaning::kept(world, &kept) {
                text.push_str(&why);
            }
            // Nobody waits to hear that Havn found nothing.
            let came_of_it = freed.bytes() > 0 || !kept.is_empty();
            if came_of_it || matches!(by, Cleaner::Person(_)) {
                note(world, node, text);
            }
            survey_soon(world, node);
        }
        chores::Done::LookedFor(there) => left_here::found(world, node, there),
        chores::Done::VolumeDeleted {
            name,
            size,
            by,
            failure,
        } => {
            let news = volumes::answered(world, node, &name, failure.as_ref());
            let happened = match failure {
                None if size.bytes() > 0 => {
                    format!("{by} deleted the volume {name}, {}.", format::bytes(size))
                }
                None => format!("{by} deleted the volume {name}."),
                Some(why) => format!("{by} could not delete the volume {name}: {why}."),
            };
            if news {
                note(world, node, happened);
                survey_soon(world, node);
            }
        }
    }
}

fn survey_soon(world: &mut World, node: &str) {
    world.nodes.about_mut(node).survey_in = 0;
}

/// Writes down whether the server fell silent or spoke again, or stays silent
/// for another reason than before.
fn news(world: &mut World, node: &Node, listing: &Listing) {
    let unwanted = match listing {
        Listing::Awaited => return,
        Listing::Said(listed) => leaving::still_has(world, &node.name, listed),
        Listing::Mute(_) | Listing::Silent(_) => 0,
    };
    let now = world.now();
    let silent = listing.silence().map(str::to_owned);
    let about = world.nodes.about_mut(&node.name);
    let was_silent = about.silent.replace(silent.clone());
    let is_back = silent.is_none() && was_silent != Some(None);
    if is_back {
        about.back = Some(now);
    }
    let came_back = std::mem::take(&mut about.came_back);
    let came_back = words::CameBack {
        unwanted,
        ..came_back
    };
    if let Some(line) = came_back.line().filter(|_| is_back) {
        note(world, &node.name, line);
        return;
    }
    match (was_silent, silent) {
        (Some(None), Some(why)) => {
            note(world, &node.name, format!("Stopped reporting: {why}."));
        }
        (Some(Some(before)), Some(why)) if before != why => {
            note(world, &node.name, format!("Still not reporting: {why}."));
        }
        (Some(Some(_)), None) => {
            note(world, &node.name, "Reported again.");
            if node.state == NodeState::Cordoned {
                note(
                    world,
                    &node.name,
                    "Closed for new containers again, as it was before it went quiet.",
                );
            }
        }
        _ => {}
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::time::Duration;

    use havn_ui_contract::data::cluster::ContainerState;
    use havn_ui_contract::data::nodes::{Cmd, Moving};

    use super::*;
    use crate::cluster::{started, world_on};

    #[test]
    fn a_clock_that_was_ahead_makes_nobody_wait_longer() {
        let mut world = world_on("linux");
        exec(&mut world, Cmd::NewJoinToken).unwrap();
        world.data.begin_emptying("local", false);
        let ahead = world.now().plus(Duration::from_secs(90 * 86_400));
        let emptying = world.data.nodes.emptying_mut("local").unwrap();
        emptying.moving.push(Moving {
            container: "shop-web-r1-0".to_owned(),
            replacement: "shop-web-r1-1".to_owned(),
            since: ahead,
        });
        world.nodes.about_mut("local").back = Some(ahead);
        world.nodes.join.as_mut().unwrap().expires = ahead;
        clock_set_back(&mut world);
        let now = world.now();
        assert_eq!(world.data.nodes.emptying[0].moving[0].since, now);
        assert_eq!(world.nodes.about("local").back, Some(now));
        let day = now.plus(Duration::from_secs(86_400));
        assert_eq!(world.nodes.join.as_ref().unwrap().expires, day);
    }

    #[test]
    fn the_time_nobody_could_see_a_replacement_is_not_held_against_it() {
        let (mut world, id) = started();
        let asked = world.now();
        world.data.now = asked.plus(Duration::from_secs(3_600));
        let new = world.data.container(&id).unwrap().clone();
        assert_eq!(new.state, ContainerState::Starting);
        let judged = |world: &World| standing_in::judge(world, &new, asked);
        assert!(matches!(judged(&world), standing_in::StandIn::Failed(_)));
        world.nodes.about_mut("local").back = Some(world.data.now);
        assert!(matches!(judged(&world), standing_in::StandIn::Waits));
    }
}

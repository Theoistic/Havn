//! Updating Havn itself: looking for a newer version, fetching it, putting
//! it in place, and seeing whether it stays up.
//!
//! The engine decides when and whether; how a release is fetched and what is
//! done with files is behind [`Updater`], which the binary implements. As
//! with everything slow, a step is written down as a chore of
//! [`crate::system`], carried out off the tick, and its outcome comes back
//! through [`settle`].
//!
//! An update spans two runs of Havn. This one fetches the new version while
//! everything goes on, puts it in place, and asks to be stopped
//! ([`Engine::replaced`](crate::Engine::replaced)); its service manager then
//! starts the new one. What becomes of that start is told to the engine as
//! [`Restarted`]: the new version is on trial, or did not stay up and this
//! one was put back.

use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use havn_types::Timestamp;
use havn_ui_contract::data::system::{
    Available, LastUpdate, NO_RELEASE_KEY, PROVEN_AFTER_SECS, UPDATE_BY_HAND, Update, is_newer,
};
use havn_ui_contract::data::{Outcome, Receipt};
use serde::{Deserialize, Serialize};

use crate::backup;
use crate::process_history;
use crate::secrets::KEY_FILE;
use crate::system::Chore;
use crate::world::{World, bring_back};

/// The feed is asked once a day, and again after an hour when it gave no
/// answer.
const LOOK_EVERY: i64 = 86_400;
const LOOK_AGAIN: i64 = 3_600;

/// The files of the data directory that a newer version may write in a way
/// this one cannot read. What else is there is only added to, or lost without
/// harm: the audit log and the log lines skip what they cannot read, and the
/// figures of containers begin anew.
pub const REWRITTEN: [&str; 3] = [backup::STATE_FILE, process_history::FILE, KEY_FILE];

/// Gets newer versions of Havn. Every error is a sentence for a person.
#[async_trait]
pub trait Updater: Send + Sync + fmt::Debug {
    /// The newest release there is, whether or not it is newer than this
    /// Havn, and whether it can be installed on this system.
    async fn newest(&self) -> Result<Available, String>;

    /// Downloads the program of `version` and checks that it is the released
    /// one and runs here. Touches nothing that is in use.
    async fn fetch(&self, version: &str) -> Result<(), String>;

    /// Throws away the fetched program, which is not to be put in place.
    async fn discard(&self);

    /// Puts the fetched program in the place of the running one, so that the
    /// next start is the new version's. What the way back needs is kept
    /// first. After an error the running one is still in its place, and the
    /// fetched one is thrown away.
    async fn place(&self, version: &str) -> Result<(), String>;

    /// The new version, which this one is, stays.
    async fn keep(&self) -> Result<(), String>;
}

/// What the engine is given to keep Havn up to date.
#[derive(Clone, Debug, Default)]
pub struct Updates {
    /// `None`: this build has no release key, so it never looks for updates
    /// and says why.
    pub updater: Option<Arc<dyn Updater>>,
    /// Why a new version cannot be put in place here, such as `it was not
    /// started by systemd`. It is then only told about.
    pub by_hand: Option<String>,
    /// What this start of Havn is to an update.
    pub restarted: Option<Restarted>,
}

/// What a start of Havn is to the update to `to`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Restarted {
    /// The first of the new version, which has yet to show that it stays up.
    OnTrial { to: String },
    /// The new version did not stay up, and this one was put back.
    PutBack { to: String, why: String },
}

/// What updating keeps beside the snapshot.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    /// Who started the update under way.
    by: String,
    /// When the feed was last asked, whether or not it answered.
    asked: Option<Timestamp>,
    /// Seconds the new version ran for, once everything was open.
    #[serde(skip)]
    ran: i64,
    /// A new version is in place and waits for Havn to stop.
    #[serde(skip)]
    pub(crate) placed: bool,
}

/// One step for the updater, off the tick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    Look,
    Fetch(String),
    Discard,
    Place(String),
    Keep,
}

/// How a step ended.
#[derive(Clone, Debug)]
pub enum Done {
    Looked(Result<Available, String>),
    Fetched(Result<(), String>),
    Discarded,
    Placed(Result<(), String>),
    Kept(Result<(), String>),
}

impl Step {
    pub async fn perform(self, updater: &dyn Updater) -> Done {
        match self {
            Step::Look => Done::Looked(updater.newest().await),
            Step::Fetch(version) => Done::Fetched(updater.fetch(&version).await),
            Step::Discard => {
                updater.discard().await;
                Done::Discarded
            }
            Step::Place(version) => Done::Placed(updater.place(&version).await),
            Step::Keep => Done::Kept(updater.keep().await),
        }
    }
}

fn ask(world: &mut World, step: Step) {
    if let Some(updater) = world.setting.updates.updater.clone() {
        world.system.chores.push(Chore::Update { updater, step });
    }
}

// ---- start ----

/// Takes up what the state knows of updates, after the version of this build
/// was put into it, and says how the one ended that this start belongs to.
pub fn start(world: &mut World) {
    let now = world.now();
    let updates = world.setting.updates.clone();
    let system = &mut world.data.system;
    // A look that failed, or that Havn was stopped in, is made again; and
    // one was never made by a build that had nothing to look with, whatever
    // it noted.
    let cut_off = std::mem::take(&mut system.checking);
    let failed = system.check_failed.take().is_some();
    if cut_off || failed || !system.connected.release_feed {
        world.system.update.asked = None;
    }
    if !system.connected.release_feed {
        system.checked = None;
    }
    system.connected.release_feed = updates.updater.is_some();
    system.by_hand = updates.by_hand;
    system.agent_updates.clear();
    let (version, feed) = (system.version.clone(), system.connected.release_feed);
    system.available = (system.available.take())
        .filter(|available| feed && is_newer(&available.version, &version));

    let fetching = matches!(system.update, Update::Downloading { .. });
    let under_way = system.update.to().map(str::to_owned);
    match (updates.restarted, under_way) {
        // Until everything is open: see `ready`.
        (Some(Restarted::OnTrial { to }), _) => {
            system.update = Update::Restarting { to, since: now };
        }
        (Some(Restarted::PutBack { to, why }), _) => {
            let why = format!(
                "{to} did not stay up: {}. {version} was put back, with what Havn knew before the update.",
                why.trim_end_matches('.')
            );
            end(world, to, Some(why));
        }
        // It stayed, and Havn was stopped before that was written down.
        (None, Some(to)) if to == version => end(world, to, None),
        (None, Some(to)) if fetching => {
            let why = format!("Havn stopped before {to} was in place. {version} runs as before.");
            end(world, to, Some(why));
        }
        // The state is from the middle of an update, and nothing is on record
        // of how that went on. It is also what someone who goes back by hand
        // takes back, however long ago the update was.
        (None, Some(to)) => {
            let why = format!(
                "{version} runs instead: someone put it here by hand, or Havn stopped before {to} was in place."
            );
            end(world, to, Some(why));
        }
        (None, None) => {}
    }
}

/// Everything this Havn serves is open. A new version is on trial from here.
pub fn ready(world: &mut World) {
    if let Update::Restarting { to, .. } = &world.data.system.update {
        let (to, since) = (to.clone(), world.now());
        world.data.system.update = Update::Proving { to, since };
    }
}

fn end(world: &mut World, to: String, failed: Option<String>) {
    let by = std::mem::take(&mut world.system.update.by);
    match &failed {
        Some(why) => tracing::warn!(%to, %why, "the update of Havn was not completed"),
        None => tracing::info!(%to, "Havn was updated"),
    }
    let at = world.now();
    let system = &mut world.data.system;
    system.update = Update::Idle;
    system.last_update = Some(LastUpdate {
        to,
        at,
        by,
        failed,
        skipped: Vec::new(),
    });
}

// ---- commands ----

/// Someone asks whether there is a newer version.
pub fn check(world: &mut World) -> Outcome {
    let system = &world.data.system;
    if !system.connected.release_feed {
        return Ok(Receipt::note(format!(
            "Havn cannot check for updates: {NO_RELEASE_KEY}. It is version {}. {UPDATE_BY_HAND}",
            system.version
        )));
    }
    look(world);
    Ok(Receipt::note(
        "Havn is asking for its newest version. The page Havn itself shows the answer in a few seconds.",
    ))
}

fn look(world: &mut World) {
    if !world.data.system.checking {
        world.data.system.checking = true;
        world.system.update.asked = Some(world.now());
        ask(world, Step::Look);
    }
}

pub fn begin(world: &mut World) -> Outcome {
    let now = world.now();
    let data = &mut world.data;
    let started = (data.system).begin_update(&data.deploys, &world.system.update.by, now)?;
    let to = data.system.update.to().unwrap_or_default().to_owned();
    world.system.update.by = world.actor.name.clone();
    ask(world, Step::Fetch(to));
    Ok(started)
}

// ---- time passes ----

pub fn clock_set_back(world: &mut World) {
    let now = world.now();
    let checked = &mut world.data.system.checked;
    bring_back(
        checked.iter_mut().chain(&mut world.system.update.asked),
        now,
    );
}

pub fn tick(world: &mut World) {
    let system = &world.data.system;
    if let Update::Proving { .. } = system.update {
        // Counted in ticks, not read off the clock: it is the engine that has
        // to have moved, and the clock may be set right just after a start.
        world.system.update.ran += 1;
        if world.system.update.ran == PROVEN_AFTER_SECS {
            ask(world, Step::Keep);
        }
        return;
    }
    let wait = if system.check_failed.is_some() {
        LOOK_AGAIN
    } else {
        LOOK_EVERY
    };
    let due = (world.system.update.asked).is_none_or(|asked| world.since(asked) >= wait);
    if system.connected.release_feed && !system.update.is_running() && due {
        look(world);
    }
}

/// Takes in how a step ended.
pub fn settle(world: &mut World, done: Done) {
    let now = world.now();
    let system = &mut world.data.system;
    let version = system.version.clone();
    let under_way = system.update.to().unwrap_or_default().to_owned();
    match done {
        Done::Looked(Ok(newest)) => {
            system.checking = false;
            system.checked = Some(now);
            system.check_failed = None;
            // Whatever the feed says, never one that came before this one.
            system.available = is_newer(&newest.version, &version).then_some(newest);
        }
        Done::Looked(Err(why)) => {
            tracing::info!(%why, "could not look for a newer version of Havn");
            system.checking = false;
            system.check_failed = Some(why);
        }
        Done::Fetched(Ok(())) => {
            // Something may have begun while it was fetched.
            match system.update_blocked(&world.data.deploys) {
                None => {
                    system.update = Update::Restarting {
                        to: under_way.clone(),
                        since: now,
                    };
                    ask(world, Step::Place(under_way));
                }
                Some(why) => {
                    ask(world, Step::Discard);
                    let why = format!("{why} {version} runs on as before.");
                    end(world, under_way, Some(why));
                }
            }
        }
        Done::Discarded => {}
        Done::Fetched(Err(why)) => {
            end(
                world,
                under_way,
                Some(format!("{why} {version} runs on as before.")),
            );
            // What is on offer may have changed since it was looked up.
            look(world);
        }
        Done::Placed(Ok(())) => world.system.update.placed = true,
        Done::Placed(Err(why)) => {
            let why = format!("{why} {version} runs on as before.");
            end(world, under_way, Some(why));
        }
        Done::Kept(Ok(())) => {
            system.available = None;
            end(world, under_way, None);
        }
        Done::Kept(Err(why)) => {
            // Until it is noted, the next start would put the old one back.
            tracing::error!(%why, "could not note that the new version stays: trying again");
            world.system.update.ran = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_look_before_there_was_a_feed_counts_for_nothing() {
        let now = Timestamp::from_millis(1_797_695_880_000);
        let mut world = World::new(now);
        world.data.system.checked = Some(now);
        world.data.system.available = Some(Available {
            version: "9.9.9".to_owned(),
            ..Available::default()
        });
        start(&mut world);
        assert_eq!(world.data.system.checked, None);
        assert_eq!(world.data.system.available, None);
    }
}

//! What the Attention page and analytics are worked out from: the settings
//! they run by, the engine's own bookkeeping behind them, and the order in
//! which they look at the world each second.
//!
//! Three areas read the same facts: alerts, the advisor and analytics.
//! The facts they share (restarts as they happen, load figures over hours)
//! are collected once, here and in [`crate::process_history`], so the three can
//! never disagree about what happened.
//!
//! None of this is in the snapshot.

use std::collections::BTreeMap;
use std::time::Duration;

use havn_advisor::Thresholds;
use havn_types::Timestamp;
use havn_ui_contract::data::Snapshot;
use havn_ui_contract::data::advice::WATCH_SECS;
use havn_ui_contract::data::alerts::causes::{LOOP_WINDOW_SECS, Restarted};
use serde::{Deserialize, Serialize};

use crate::chores::Writing;
use crate::notify::Delivery;
use crate::observe::Observation;
use crate::process_history::ProcessHistory;
use crate::world::{World, bring_back};
use crate::{advice, alerts, analytics, process_history};

/// How the advisor and the alerts run. The defaults are the product's real
/// durations; tests shorten them.
#[derive(Clone, Debug, PartialEq)]
pub struct InsightSettings {
    /// Unbroken figures an app needs before the advisor speaks about it.
    pub watch: Duration,
    /// How long a reason about load must hold before it becomes advice.
    pub sustain: Duration,
    /// How long a reason must be gone before its advice is withdrawn.
    pub withdraw_after: Duration,
    /// How long after applying advice its effect is judged.
    pub measure_after: Duration,
    /// The same for memory, which shows only once replicas have restarted
    /// and run a while.
    pub measure_memory_after: Duration,
    /// When each advisor rule fires, and over which windows.
    pub thresholds: Thresholds,
    /// Where the Webhook channel posts alerts to, if that was given when
    /// Havn started. Otherwise a person sets it up.
    pub webhook: Option<String>,
}

impl Default for InsightSettings {
    fn default() -> Self {
        Self {
            watch: Duration::from_secs(WATCH_SECS),
            sustain: Duration::from_secs(10 * 60),
            withdraw_after: Duration::from_secs(30 * 60),
            measure_after: Duration::from_secs(15 * 60),
            measure_memory_after: Duration::from_secs(60 * 60),
            thresholds: Thresholds::default(),
            webhook: None,
        }
    }
}

/// The engine's private bookkeeping for alerts, advice and analytics. Kept
/// on disk with the rest of the state, but for the history.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Insight {
    /// The figures over hours, in a file of their own.
    #[serde(skip)]
    pub(crate) history: ProcessHistory,
    pub(crate) restarts: Restarts,
    pub(crate) alerts: alerts::Book,
    pub(crate) advice: advice::Book,
    pub(crate) analytics: analytics::Book,
    /// When the last second was looked at, to notice that Havn itself was
    /// not running in between.
    pub(crate) last_tick: Option<Timestamp>,
    /// Messages written down and not handed to the engine yet.
    #[serde(skip)]
    pub(crate) deliveries: Vec<Delivery>,
}

impl Insight {
    /// A copy of what is kept in the state file.
    pub(crate) fn kept(&self) -> Self {
        Self {
            history: ProcessHistory::default(),
            restarts: self.restarts.clone(),
            alerts: self.alerts.clone(),
            advice: self.advice.clone(),
            analytics: self.analytics.clone(),
            last_tick: self.last_tick,
            deliveries: Vec::new(),
        }
    }

    /// Hands out the messages written down since the last call.
    pub(crate) fn take_deliveries(&mut self) -> Vec<Delivery> {
        std::mem::take(&mut self.deliveries)
    }
}

/// After a gap longer than this between two ticks, nothing is known about
/// what happened meanwhile. Havn was not running, unless the runtime was
/// slow to answer the later one.
const GAP_SECS: i64 = 10;

/// The server's clock was ahead and was set right.
pub fn clock_set_back(world: &mut World) {
    let now = world.now();
    let restarts = &mut world.insight.restarts.log;
    bring_back(restarts.iter_mut().map(|restart| &mut restart.at), now);
    world.insight.history.clock_set_back(now);
    advice::clock_set_back(world);
    alerts::clock_set_back(world);
    analytics::clock_set_back(world);
}

/// One second passes for the three areas.
pub fn tick(world: &mut World, observation: &Observation) {
    let now = world.now();
    let last_tick = world.insight.last_tick.replace(now);
    let gap_until = |at: Timestamp| {
        last_tick.filter(|last| at.as_millis() - last.as_millis() > GAP_SECS * 1_000)
    };
    let gap = gap_until(now).is_some();

    world.insight.restarts.note(&world.data, now);
    process_history::record(world, observation, gap);
    if let Some(flush) = world.insight.history.flush_if_due(now) {
        world.nodes.writings.push(Writing::History(flush));
    }
    analytics::tick(world, gap_until(observation.began));
    alerts::tick(world);
    advice::tick(world, gap);
}

/// A container started again after it stopped by itself.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Restart {
    pub app: String,
    pub process: String,
    /// Empty in what an earlier version wrote down.
    #[serde(default)]
    pub container: String,
    pub at: Timestamp,
    /// How it ended before it was started again, if that was seen.
    pub exit: Option<i32>,
}

/// Those of `restarts` that were of the one container started again most
/// often. When its server restarts, each container of a process is, and that
/// is no loop.
pub fn most_of_one<'a>(restarts: &[&'a Restart]) -> Vec<&'a Restart> {
    let mut of_each: BTreeMap<&str, Vec<&Restart>> = BTreeMap::new();
    for restart in restarts {
        of_each.entry(&restart.container).or_default().push(restart);
    }
    of_each
        .into_values()
        .max_by_key(Vec::len)
        .unwrap_or_default()
}

/// Restarts as they happen. A deploy or a rolling restart replaces or
/// restarts containers on purpose and is not counted: only a container
/// that stopped by itself and was started again is.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Restarts {
    /// The restart count last seen, by container.
    counts: BTreeMap<String, u32>,
    /// Newest last.
    log: Vec<Restart>,
}

/// Restarts older than this are forgotten: no rule looks further back.
const RESTARTS_KEPT_SECS: i64 = 3_600;

impl Restarts {
    fn note(&mut self, data: &Snapshot, now: Timestamp) {
        let mut counts = BTreeMap::new();
        for container in &data.cluster.containers {
            // A container seen for the first time brings its count along;
            // only what happens from now on is new.
            let seen = self
                .counts
                .get(&container.id)
                .copied()
                .unwrap_or(container.restarts);
            for _ in seen..container.restarts {
                self.log.push(Restart {
                    app: container.app.clone(),
                    process: container.process.clone(),
                    container: container.id.clone(),
                    at: now,
                    exit: container.last_exit,
                });
            }
            counts.insert(container.id.clone(), container.restarts);
        }
        self.counts = counts;
        self.log.retain(|restart| {
            (now.as_millis() - restart.at.as_millis()) / 1_000 <= RESTARTS_KEPT_SECS
        });
    }

    /// The restarts of one process within the last `secs`, oldest first.
    pub fn within<'a>(
        &'a self,
        app: &'a str,
        process: &'a str,
        now: Timestamp,
        secs: i64,
    ) -> impl Iterator<Item = &'a Restart> + 'a {
        self.log.iter().filter(move |restart| {
            restart.app == app
                && restart.process == process
                && (now.as_millis() - restart.at.as_millis()) / 1_000 <= secs
        })
    }

    /// Every process that restarted lately, by name.
    pub fn lately(&self, now: Timestamp) -> Vec<Restarted> {
        let mut found: BTreeMap<(&str, &str), Vec<&Restart>> = BTreeMap::new();
        for restart in &self.log {
            if (now.as_millis() - restart.at.as_millis()) / 1_000 <= LOOP_WINDOW_SECS {
                let process = (restart.app.as_str(), restart.process.as_str());
                found.entry(process).or_default().push(restart);
            }
        }
        let restarted = |((app, process), restarts): (_, Vec<&Restart>)| {
            let of_one = most_of_one(&restarts);
            // The log is in order.
            let (first, last) = (of_one.first()?, of_one.last()?);
            Some(Restarted {
                app: str::to_owned(app),
                process: str::to_owned(process),
                in_all: restarts.len(),
                times: of_one.len(),
                since: first.at,
                exit: last.exit,
            })
        };
        found.into_iter().filter_map(restarted).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_that_restarts_is_no_loop() {
        let at = Timestamp::from_millis;
        let restart = |container: &str, second: i64| Restart {
            app: "shop".to_owned(),
            process: "web".to_owned(),
            container: container.to_owned(),
            at: at(second * 1_000),
            exit: Some(1),
        };
        let mut restarts = Restarts::default();
        let each_once = ["a", "b", "c", "d"].map(|container| restart(container, 1));
        restarts.log.extend(each_once);
        let times = |restarts: &Restarts| restarts.lately(at(10_000))[0].times;
        assert_eq!(times(&restarts), 1);
        restarts.log.push(restart("b", 5));
        restarts.log.push(restart("b", 9));
        assert_eq!(times(&restarts), 3, "one that keeps ending");
        assert_eq!(restarts.lately(at(10_000))[0].since, at(1_000));
        // How another one ended is not how this one keeps ending.
        let mut other = restart("c", 10);
        other.exit = Some(137);
        restarts.log.push(other);
        let found = &restarts.lately(at(10_000))[0];
        assert_eq!((found.times, found.in_all), (3, 7));
        assert_eq!(found.exit, Some(1));
        assert!(restarts.lately(at(620_000)).is_empty());
    }
}

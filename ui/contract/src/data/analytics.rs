//! Availability, incidents and performance over time. Read-only: nothing
//! on the analytics screen changes the cluster.
//!
//! Everything the screen shows is worked out from one list of incidents,
//! so the strips, the tiles, the charts and the table cannot disagree.
//! What makes an incident, when it begins and when it is over is decided
//! here once, for a real server and for the simulation.

use std::collections::BTreeMap;

use havn_types::Timestamp;
use serde::{Deserialize, Serialize};

use super::Snapshot;
use super::alerts::causes::{Restarted, nothing_runs};
use super::cluster::NodeState;
use super::deploys::{Deploy, DeployState};

/// How long an app must have nothing running, or answer slowly, before it
/// is an incident.
const DOWN_AFTER_SECS: i64 = 10;
const SLOW_AFTER_SECS: i64 = 20;
/// This many restarts of a process lately make a loop.
const LOOP_RESTARTS: usize = 3;

/// What an incident did to an app.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Effect {
    /// Answered, but slowly.
    Slow,
    /// Nothing is known: its server said nothing. Never counted as down.
    NoData,
    /// Known not to answer.
    Down,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Cause {
    ServerSilent,
    AppDown,
    Slow,
    DeployFailed,
    RestartLoop,
}

impl Cause {
    pub const ALL: [Cause; 5] = [
        Self::ServerSilent,
        Self::AppDown,
        Self::Slow,
        Self::DeployFailed,
        Self::RestartLoop,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::ServerSilent => "Server not reporting",
            Self::AppDown => "App down",
            Self::Slow => "Slow",
            Self::DeployFailed => "Deploy failed",
            Self::RestartLoop => "Restart loop",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Incident {
    pub id: u32,
    /// Tells one ongoing incident from another: the cause and its subject.
    pub key: String,
    pub cause: Cause,
    pub what: String,
    pub server: Option<String>,
    /// The apps it touched, and how. An app named here may have been
    /// deleted since.
    pub affected: Vec<(String, Effect)>,
    pub from: Timestamp,
    /// `None` while it is still going on.
    pub to: Option<Timestamp>,
    /// Restarts it caused, for a restart loop.
    pub restarts: u32,
}

/// Something that is wrong: what an incident is made from.
#[derive(Clone, Debug)]
pub struct Ongoing {
    pub key: String,
    pub cause: Cause,
    pub what: String,
    pub server: Option<String>,
    pub affected: Vec<(String, Effect)>,
    pub since: Timestamp,
    pub restarts: u32,
}

/// What looks wrong this second, before asking how long it has.
pub fn going_on(data: &Snapshot, restarted: &[Restarted]) -> Vec<Ongoing> {
    let mut found = Vec::new();
    for node in &data.cluster.nodes {
        let NodeState::NotReporting { since } = node.state else {
            continue;
        };
        let alone = data.cluster.only_on(&node.name).into_iter();
        found.push(Ongoing {
            key: format!("server:{}", node.name),
            cause: Cause::ServerSilent,
            what: format!("{} stopped reporting", node.name),
            server: Some(node.name.clone()),
            affected: alone.map(|app| (app.to_owned(), Effect::NoData)).collect(),
            since,
            restarts: 0,
        });
    }
    for app in data.apps.iter().filter(|app| nothing_runs(data, app)) {
        found.push(Ongoing {
            key: format!("down:{}", app.name),
            cause: Cause::AppDown,
            what: format!("{} had nothing running", app.name),
            server: None,
            affected: vec![(app.name.clone(), Effect::Down)],
            since: data.now,
            restarts: 0,
        });
    }
    for process in restarted {
        if process.times >= LOOP_RESTARTS && data.app(&process.app).is_some() {
            found.push(Ongoing::restart_loop(process));
        }
    }
    found
}

impl Ongoing {
    pub fn restart_loop(restarted: &Restarted) -> Self {
        let Restarted { app, process, .. } = restarted;
        Self {
            key: format!("restarts:{app}/{process}"),
            cause: Cause::RestartLoop,
            what: format!("{app} / {process} kept restarting"),
            server: None,
            affected: Vec::new(),
            since: restarted.since,
            restarts: restarted.in_all as u32,
        }
    }

    /// A deploy that failed is an incident from its start to its end.
    pub fn failed_deploy(deploy: &Deploy) -> Option<Self> {
        let DeployState::Failed { reason } = &deploy.state else {
            return None;
        };
        Some(Self {
            key: format!("deploy:{}", deploy.id),
            cause: Cause::DeployFailed,
            what: format!(
                "The deploy of {} v{} failed; {}. {}.",
                deploy.app,
                deploy.release,
                deploy
                    .from
                    .map_or("nothing was live before".to_owned(), |from| {
                        format!("v{from} stayed live")
                    }),
                reason.trim_end_matches('.')
            ),
            server: None,
            affected: Vec::new(),
            since: deploy.started,
            restarts: 0,
        })
    }

    /// How long it must look wrong before it is an incident.
    const fn needed_secs(&self) -> i64 {
        match self.cause {
            Cause::AppDown => DOWN_AFTER_SECS,
            Cause::Slow => SLOW_AFTER_SECS,
            Cause::ServerSilent | Cause::DeployFailed | Cause::RestartLoop => 0,
        }
    }
}

/// What a release did to response times.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Impact {
    pub app: String,
    pub version: u32,
    pub at: Timestamp,
    /// The slowest 5% of requests took longer than this, in milliseconds.
    pub before_ms: u32,
    /// `None` while the release is too new to say.
    pub after_ms: Option<u32>,
}

/// How many hours of measured requests the snapshot carries.
pub const TRAFFIC_KEPT_HOURS: usize = 7 * 24;

/// What the reverse proxy measured of one app in one hour.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrafficHour {
    pub app: String,
    /// When the hour began.
    pub hour: Timestamp,
    /// Requests answered.
    pub requests: u64,
    /// Requests answered with a server error.
    pub errors: u64,
    /// The p95 response time of the hour's slowest minute, in milliseconds.
    /// `None` when nothing was asked.
    pub p95_ms: Option<u32>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Data {
    /// Since when figures have been kept here. `None` until the first one.
    pub since: Option<Timestamp>,
    /// Since when requests have been measured, by the reverse proxy. `None`
    /// while nothing measures them: response times and failed requests
    /// are then not measured, never made up.
    #[serde(default)]
    pub measuring_since: Option<Timestamp>,
    /// The last [`TRAFFIC_KEPT_HOURS`] hours of measured requests, oldest
    /// first. An hour nobody measured is not there.
    #[serde(default)]
    pub traffic: Vec<TrafficHour>,
    /// Newest first.
    pub incidents: Vec<Incident>,
    /// Newest first.
    pub impacts: Vec<Impact>,
    /// The usual p95 response time of each app, in milliseconds.
    pub response_ms: Vec<(String, u32)>,
    /// Load by weekday (Monday first) and hour, as a share of the busiest hour.
    pub load: Vec<Vec<f64>>,
}

impl Data {
    /// Opens incidents for what has looked wrong long enough, keeps ongoing
    /// ones current, and closes those whose cause is gone. `suspects`
    /// remembers since when each thing has looked wrong, `last_id` the
    /// newest number an incident was given.
    pub fn track(
        &mut self,
        found: Vec<Ongoing>,
        now: Timestamp,
        suspects: &mut BTreeMap<String, Timestamp>,
        last_id: &mut u32,
    ) {
        suspects.retain(|key, _| found.iter().any(|ongoing| ongoing.key == *key));
        for incident in &mut self.incidents {
            let goes_on = found.iter().any(|ongoing| ongoing.key == incident.key);
            if incident.to.is_none() && !goes_on {
                incident.to = Some(now);
            }
        }
        for mut ongoing in found {
            let going = self
                .incidents
                .iter_mut()
                .find(|incident| incident.key == ongoing.key && incident.to.is_none());
            if let Some(incident) = going {
                // It may reach more apps, or cause more restarts, as it goes on.
                incident.restarts = incident.restarts.max(ongoing.restarts);
                for touched in ongoing.affected {
                    if !incident.affected.contains(&touched) {
                        incident.affected.push(touched);
                    }
                }
                continue;
            }
            let first_seen = *suspects.entry(ongoing.key.clone()).or_insert(now);
            let needed = ongoing.needed_secs();
            if now.as_millis() - first_seen.as_millis() >= needed * 1_000 {
                if needed > 0 {
                    ongoing.since = first_seen;
                }
                self.record(ongoing, None, last_id);
            }
        }
    }

    /// Adds an incident to the list. `to` is given when it is over already.
    pub fn record(&mut self, ongoing: Ongoing, to: Option<Timestamp>, last_id: &mut u32) {
        *last_id += 1;
        self.incidents.insert(
            0,
            Incident {
                id: *last_id,
                key: ongoing.key,
                cause: ongoing.cause,
                what: ongoing.what,
                server: ongoing.server,
                affected: ongoing.affected,
                from: ongoing.since,
                to,
                restarts: ongoing.restarts,
            },
        );
    }
}

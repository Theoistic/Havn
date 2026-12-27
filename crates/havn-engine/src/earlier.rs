//! State files in which something was in another place or had another name.
//!
//! Some of what the engine keeps for itself was in the snapshot once, and
//! the figures of processes were in the state file. It is taken from its
//! old place here when a state is loaded; the next save writes it to its
//! new one, and the old place is gone. A counter goes on from where it was,
//! so nothing gets a number that was given before.

use std::collections::BTreeMap;

use havn_types::ByteSize;
use havn_ui_contract::data::alerts::Subject;
use havn_ui_contract::data::apps::{Process, ProcessChange, ProcessRelease};
use havn_ui_contract::data::config::{FailedRelease, Variable};
use havn_ui_contract::data::deploys::DeployState;
use serde::Deserialize;

use crate::process_history::ProcessHistory;
use crate::world::World;

/// The old places in a state file. What a newer file leaves out is `None`
/// or empty, and changes nothing.
#[derive(Deserialize)]
pub(crate) struct State {
    world: Kept,
}

#[derive(Deserialize)]
struct Kept {
    data: Data,
    #[serde(default)]
    insight: Insight,
    #[serde(default)]
    config: Keep,
    #[serde(default)]
    work: WorkKept,
    /// The one server there was took no new containers.
    #[serde(default)]
    closed: bool,
}

/// What logs, jobs and commands kept to themselves.
#[derive(Default, Deserialize)]
#[serde(default)]
struct WorkKept {
    /// How far each container of the one server was read.
    read: BTreeMap<String, u64>,
}

/// What the area of settings kept to itself.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Keep {
    limits_releases: BTreeMap<String, LimitsRelease>,
}

/// New limits on their way to going live, with those before them. Limits
/// were the one change of a process there was.
#[derive(Deserialize)]
struct LimitsRelease {
    deploy: u32,
    process: String,
    cpu: f64,
    memory: ByteSize,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Insight {
    history: ProcessHistory,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Data {
    config: Config,
    databases: Databases,
    nodes: Nodes,
    work: Work,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Config {
    apps: Vec<App>,
}

#[derive(Deserialize)]
struct App {
    app: String,
    #[serde(default)]
    history: Vec<(u32, Vec<Variable>)>,
    limits_release: Option<LimitsRelease>,
    limits_failed: Option<(String, FailedRelease)>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Databases {
    /// The id the last backup got, despite its name.
    next_backup: Option<u32>,
    last_backup_night: Option<i64>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Nodes {
    closed: Vec<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Work {
    /// The id the next run or command was to get.
    next_id: Option<u64>,
}

impl State {
    pub(crate) fn take_over(self, world: &mut World) {
        // First, since what is taken over next copies processes.
        put_processes_right(world);
        world.insight.history = self.world.insight.history;
        let data = self.world.data;
        if let Some(last) = data.databases.next_backup {
            world.databases.last_backup = last;
        }
        if let Some(night) = data.databases.last_backup_night {
            world.databases.last_backup_night = night;
        }
        if let Some(next) = data.work.next_id {
            world.work.last_id = next.saturating_sub(1);
        }
        // There was one server, and whatever it was called then, it is the
        // one Havn runs on: `cluster::take_over_unknown` names it.
        if self.world.closed || !data.nodes.closed.is_empty() {
            world.servers.closed.insert(String::new());
        }
        if !self.world.work.read.is_empty() {
            let read = self.world.work.read;
            world.work.cursors.insert(String::new(), read);
        }
        for (app, release) in self.world.config.limits_releases {
            take_over_limits(world, app, release);
        }
        for app in data.config.apps {
            if let Some((process, failed)) = app.limits_failed {
                let limits = ProcessChange::Limits(process);
                world.data.config.of_mut(&app.app).process_failed = Some((limits, failed));
            }
            if let Some(release) = app.limits_release {
                take_over_limits(world, app.app.clone(), release);
            }
            world.config.take_over_history(app.app, app.history);
        }
        forget_webhook_paths(world);
        name_the_deploys(world);
    }
}

/// Limits being released are now one of the changes of a process, which keep
/// the processes from before them.
fn take_over_limits(world: &mut World, app: String, release: LimitsRelease) {
    let Some(found) = world.data.app(&app) else {
        return;
    };
    let Some(process) = found.process(&release.process) else {
        return;
    };
    let before = found.with(Process {
        cpu: release.cpu,
        memory: release.memory,
        ..process.clone()
    });
    let release = ProcessRelease {
        deploy: release.deploy,
        change: ProcessChange::Limits(release.process),
        before,
    };
    world.config.take_over_release(app, release);
}

/// An app got its web process with its first deploy once. And the image's own
/// command was words in the place of a command, which now would be run.
fn put_processes_right(world: &mut World) {
    for app in &mut world.data.apps {
        app.ensure_web();
        for process in &mut app.processes {
            if process.command == "(the image's own command)" {
                process.command.clear();
            }
        }
    }
}

/// What went wrong with a webhook was kept with its whole address once, and
/// the path in it is often the receiver's secret.
fn forget_webhook_paths(world: &mut World) {
    let alerts = &mut world.data.alerts;
    let told = alerts.alerts.iter_mut().flat_map(|alert| &mut alert.told);
    let told = told.map(|told| &mut told.failure);
    let channels = alerts.channels.iter_mut();
    for failure in channels.map(|channel| &mut channel.failing).chain(told) {
        if let Some(address) = failure.find(" for url (") {
            failure.truncate(address);
        }
    }
}

/// The key of an alert about a failed deploy once named only the app, and the
/// alert spoke of the newest failure, whichever it was raised for.
fn name_the_deploys(world: &mut World) {
    for alert in &mut world.data.alerts.alerts {
        let over = alert.is_over();
        let Subject::Deploy { app, id } = &mut alert.subject else {
            continue;
        };
        if alert.key != format!("deploy-failed:{app}") || over {
            continue;
        }
        let failed = world.data.deploys.iter().filter(|deploy| {
            deploy.app == *app && matches!(deploy.state, DeployState::Failed { .. })
        });
        if let Some(newest) = failed.map(|deploy| deploy.id).max() {
            *id = newest;
            alert.key = format!("deploy-failed:{app}:{newest}");
        }
    }
}

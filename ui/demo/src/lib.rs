//! A simulated cluster for the web UI.
//!
//! [`World`] is everything a real Havn server would be to the UI: it holds
//! the state, takes commands, lets time pass and reports back. Nothing in
//! it is real, but it behaves: a scaled process starts containers that take
//! a few seconds to run, a deploy walks through its steps and can fail, a
//! server can stop reporting.
//!
//! It exists for two things: to click through the UI before there is a
//! backend, and to test every screen and flow with `cargo test`. See
//! [`Harness`] for the latter and [`Scenario`] for making things go wrong.
//!
//! Each area of the product has a module with three functions: `seed`
//! fills in its starting data, `exec` carries out its commands, `tick`
//! lets one second pass.

mod admin;
mod advice;
mod alerts;
mod analytics;
mod apps;
mod config;
mod databases;
mod deploys;
mod harness;
mod market;
mod metrics;
mod nodes;
mod scenario;
mod seed;
mod shared;
mod storage;
mod system;
mod volumes;
mod work;

use std::time::Duration;

use havn_types::Timestamp;
use havn_ui_core::data::audit::{self, Via};
use havn_ui_core::data::cluster::{Container, ContainerState, History, Node};
use havn_ui_core::data::{
    Backend, Command, Describe, Event, Outcome, Receipt, Refusal, Snapshot, Why, apps::App,
    apps::Process, session,
};

pub use deploys::Plan;
pub use harness::{Harness, Problem, Report};
pub use scenario::Scenario;
pub use shared::Shared;

/// Switches for the demo panel: a label, and what it does to the world.
pub type Switches = Vec<(&'static str, fn(&mut World))>;

/// How long the server takes to answer, in simulated milliseconds.
pub const LATENCY_MS: i64 = 300;
/// Seconds a container takes to start, and to finish its requests.
pub const START_SECS: i64 = 3;
pub const STOP_SECS: i64 = 3;

/// Who a command is carried out as.
#[derive(Clone, Debug)]
pub struct Actor {
    pub name: String,
    pub via: Via,
}

#[derive(Clone, Debug)]
struct Queued {
    id: u64,
    command: Command,
    due: i64,
}

#[derive(Clone, Debug)]
pub struct World {
    /// The truth. The UI is shown this whenever time passes.
    pub data: Shared,
    /// The person the UI is signed in as.
    pub actor: Actor,
    link_up: bool,
    session_ended: bool,
    queue: Vec<Queued>,
    /// Milliseconds passed since the last whole second.
    carry: u64,
    /// Seconds since the world began; drives everything periodic.
    pub(crate) second: u64,
    /// Things to tell the UI at the next chance.
    notices: Vec<Event>,
    /// Answers that could not be delivered while the connection was down.
    held: Vec<Event>,
    /// How the next deploy goes.
    pub plan: Plan,
    pub(crate) deploy_plans: Vec<(u32, Plan)>,
    /// Containers that keep running out of memory: `(app, process)`.
    pub(crate) flaky: Vec<(String, String)>,
    /// Containers waiting their turn in a rolling restart.
    pub(crate) restarts: Vec<String>,
    /// An app whose containers run flat out, when a load spike is on.
    pub(crate) spike: Option<String>,
    // What an area knows and does not tell the UI, as a real server would.
    pub(crate) config: config::Keep,
    pub(crate) work: work::Keep,
    pub(crate) nodes: nodes::Keep,
    pub(crate) databases: databases::Keep,
    pub(crate) volumes: volumes::Keep,
    pub(crate) storage: storage::Keep,
    pub(crate) system: system::Keep,
    pub(crate) alerts: alerts::Keep,
    pub(crate) advice: advice::Keep,
    pub(crate) analytics: analytics::Keep,
    next_audit: u64,
}

impl World {
    /// The installation the mock-ups show: `torshavn-prod`, three servers,
    /// a dozen apps, on Saturday 19 December 2026 at 15:58.
    pub fn seeded() -> Self {
        let mut world = Self::blank();
        seed::base(&mut world);
        config::seed(&mut world);
        work::seed(&mut world);
        nodes::seed(&mut world);
        databases::seed(&mut world);
        volumes::seed(&mut world);
        storage::seed(&mut world);
        admin::seed(&mut world);
        system::seed(&mut world);
        config::cover_default_addresses(&mut world);
        analytics::seed(&mut world);
        alerts::seed(&mut world);
        advice::seed(&mut world);
        // A minute of history, so charts and trends are not empty at first.
        metrics::warm_up(&mut world);
        world
    }

    /// A fresh installation: one server, nothing on it.
    pub fn first_run() -> Self {
        let mut world = Self::blank();
        seed::first_run(&mut world);
        system::seed(&mut world);
        databases::show_target(&mut world);
        admin::seed(&mut world);
        metrics::warm_up(&mut world);
        world
    }

    fn blank() -> Self {
        let mut data = Snapshot::empty(seed::start());
        data.session = seed::session();
        data.capabilities.http_probes = true;
        data.capabilities.proxy = true;
        data.capabilities.pushes = Some("https://havn.example.com/git".to_owned());
        data.capabilities.fetches = true;
        data.advice.measure_secs = advice::MEASURE_SECS;
        data.advice.measure_memory_secs = advice::MEASURE_SECS;
        Self {
            actor: Actor {
                name: data.session.name.clone(),
                via: Via::WebUi,
            },
            data: data.into(),
            link_up: true,
            session_ended: false,
            queue: Vec::new(),
            carry: 0,
            second: 0,
            notices: Vec::new(),
            held: Vec::new(),
            plan: Plan::Succeeds,
            deploy_plans: Vec::new(),
            flaky: Vec::new(),
            restarts: Vec::new(),
            spike: None,
            config: config::Keep::default(),
            work: work::Keep::default(),
            nodes: nodes::Keep::default(),
            databases: databases::Keep::default(),
            volumes: volumes::Keep::default(),
            storage: storage::Keep::default(),
            system: system::Keep::default(),
            alerts: alerts::Keep::default(),
            advice: advice::Keep::default(),
            analytics: analytics::Keep::default(),
            next_audit: 1,
        }
    }

    pub fn now(&self) -> Timestamp {
        self.data.now
    }

    pub(crate) fn ago(&self, seconds: u64) -> Timestamp {
        self.data.now.minus(Duration::from_secs(seconds))
    }

    /// Seconds since `then`.
    pub(crate) fn since(&self, then: Timestamp) -> i64 {
        (self.data.now.as_millis() - then.as_millis()) / 1_000
    }

    // ---- what area modules build on ----

    pub(crate) fn app_mut(&mut self, name: &str) -> Result<&mut App, Refusal> {
        self.data.known_app_mut(name)
    }

    pub(crate) fn app(&self, name: &str) -> Result<&App, Refusal> {
        self.data.known_app(name)
    }

    /// Bytes of memory on `node` not promised to anything.
    pub(crate) fn free_memory(&self, node: &Node) -> u64 {
        self.data.cluster.free_memory(node, &self.data.databases)
    }

    /// Starts a container and returns its id. It runs after [`START_SECS`].
    pub(crate) fn start_container(
        &mut self,
        app: &str,
        process: &Process,
        release: u32,
        node: &str,
    ) -> String {
        let prefix = format!("{app}-{}-r{release}-", process.name);
        // The lowest replica number not in use, found in one pass. One that
        // was given up may run still.
        let listed = self.data.cluster.containers.iter();
        let taken: std::collections::BTreeSet<u32> = listed
            .map(|container| &container.id)
            .chain(nodes::given_up(self))
            .filter_map(|id| id.strip_prefix(&prefix)?.parse().ok())
            .collect();
        let index = (0..)
            .find(|index| !taken.contains(index))
            .unwrap_or_default();
        let id = format!("{prefix}{index}");
        let now = self.now();
        let volumes = self.data.config.volume_names(app, &process.name);
        self.data.cluster.containers.push(Container {
            id: id.clone(),
            app: app.to_owned(),
            process: process.name.clone(),
            command: process.command.clone(),
            release,
            node: node.to_owned(),
            state: ContainerState::Starting,
            since: now,
            volumes,
            started: now,
            restarts: 0,
            restarted: None,
            last_exit: None,
            cpu: History::default(),
            cpu_limit: process.cpu,
            memory: History::default(),
            memory_limit: process.memory,
        });
        id
    }

    /// Asks a container to finish its requests and go.
    pub(crate) fn stop_container(&mut self, id: &str) {
        let now = self.now();
        if let Some(container) = self
            .data
            .cluster
            .containers
            .iter_mut()
            .find(|container| container.id == id)
            && container.state != ContainerState::Stopping
        {
            container.state = ContainerState::Stopping;
            container.since = now;
        }
    }

    /// Stops the containers of `app` that are `unwanted`, and says how many
    /// those are.
    pub(crate) fn stop_containers(
        &mut self,
        app: &str,
        unwanted: impl Fn(&Container) -> bool,
    ) -> usize {
        let of_app = self.data.cluster.of_app(app);
        let ids: Vec<String> = of_app
            .filter(|container| unwanted(container))
            .map(|container| container.id.clone())
            .collect();
        for id in &ids {
            self.stop_container(id);
        }
        ids.len()
    }

    /// Writes an audit entry as the current actor.
    pub(crate) fn audit(
        &mut self,
        action: &str,
        target: &str,
        result: audit::Result,
        detail: &str,
    ) {
        self.audit_as(
            &self.actor.name.clone(),
            self.actor.via,
            action,
            target,
            result,
            detail,
        );
    }

    pub(crate) fn audit_as(
        &mut self,
        who: &str,
        via: Via,
        action: &str,
        target: &str,
        result: audit::Result,
        detail: &str,
    ) {
        let entry = audit::Entry {
            id: self.next_audit,
            at: self.now(),
            who: who.to_owned(),
            via,
            action: action.to_owned(),
            target: target.to_owned(),
            result,
            detail: detail.to_owned(),
            address: if via == Via::WebUi {
                "10.0.4.17".to_owned()
            } else {
                "10.0.4.2".to_owned()
            },
        };
        self.next_audit += 1;
        // Newest first, as the audit page shows it.
        self.data.audit.insert(0, entry);
    }

    /// A number in `0..1` that is always the same for the same `key` and
    /// moment. Stands in for randomness, so every run is repeatable.
    pub(crate) fn noise(key: &str, moment: u64) -> f64 {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in key.bytes().chain(moment.to_le_bytes()) {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash ^= hash >> 33;
        hash = hash.wrapping_mul(0xff51_afd7_ed55_8ccd);
        hash ^= hash >> 33;
        (hash % 10_000) as f64 / 10_000.0
    }

    // ---- commands ----

    fn execute(&mut self, command: Command) -> Outcome {
        let described = command.describe();
        let quiet = matches!(command, Command::Session(_)) || described.reads;
        let outcome = match command {
            Command::Session(command) => self.session(command),
            Command::Apps(command) => apps::exec(self, command),
            Command::Deploys(command) => deploys::exec(self, command),
            Command::Config(command) => config::exec(self, command),
            Command::Work(command) => work::exec(self, command),
            Command::Nodes(command) => nodes::exec(self, command),
            Command::Advice(command) => advice::exec(self, command),
            Command::Alerts(command) => alerts::exec(self, command),
            Command::Databases(command) => databases::exec(self, command),
            Command::Volumes(command) => volumes::exec(self, command),
            Command::Storage(command) => storage::exec(self, command),
            Command::Admin(command) => admin::exec(self, command),
            Command::System(command) => system::exec(self, command),
        };
        if !quiet {
            let result = match &outcome {
                Ok(_) => audit::Result::Succeeded,
                Err(refusal) => audit::Result::Failed(refusal.message.clone()),
            };
            self.audit(described.action, &described.target, result, "");
        }
        outcome
    }

    fn session(&mut self, command: session::Cmd) -> Outcome {
        match command {
            session::Cmd::SignIn => {
                // How the person wants times shown is theirs to keep: it
                // survives signing out and in again.
                let clock = self.data.session.clock;
                self.data.session = seed::session();
                self.data.session.clock = clock;
                if self.session_ended {
                    self.session_ended = false;
                    self.notices.push(Event::SessionStarted);
                }
            }
            session::Cmd::SignOut => {
                self.data.session = session::Session {
                    clock: self.data.session.clock,
                    ..session::Session::default()
                };
            }
            session::Cmd::Ping => {}
            session::Cmd::SetZone(zone) => self.data.session.clock.zone = zone,
            session::Cmd::SetTwelveHour(on) => self.data.session.clock.twelve_hour = on,
            // Nobody opens a setup or invitation link in the demo: those
            // links come from a real server.
            session::Cmd::Join { .. } => {
                return Err(Refusal::new(
                    Why::Missing,
                    "This page was not opened with a setup or invitation link. Those links come from a Havn server.",
                ));
            }
        }
        Ok(Receipt::silent())
    }

    /// One second passes.
    fn tick(&mut self) {
        self.second += 1;
        metrics::tick(self);
        deploys::tick(self);
        apps::tick(self);
        config::tick(self);
        work::tick(self);
        nodes::tick(self);
        databases::tick(self);
        volumes::tick(self);
        storage::tick(self);
        admin::tick(self);
        system::tick(self);
        analytics::tick(self);
        alerts::tick(self);
        advice::tick(self);
    }
}

impl Backend for World {
    fn submit(&mut self, id: u64, command: Command) {
        // "Try now" is how a person gets the connection back in the demo.
        if matches!(command, Command::Session(session::Cmd::Ping)) && !self.link_up {
            self.apply(Scenario::ConnectionBack);
        }
        let due = self.now().as_millis() + LATENCY_MS;
        self.queue.push(Queued { id, command, due });
    }

    fn advance(&mut self, millis: u64) -> Vec<Event> {
        self.data.now = self.data.now.plus(Duration::from_millis(millis));

        // Commands that have had their time are carried out first, so the
        // second that follows already acts on them.
        let mut answers = Vec::new();
        if self.link_up {
            let now = self.now().as_millis();
            let (due, waiting): (Vec<Queued>, Vec<Queued>) = std::mem::take(&mut self.queue)
                .into_iter()
                .partition(|queued| queued.due <= now);
            self.queue = waiting;
            for queued in due {
                // Signing in is the one thing an ended session still accepts.
                let signing_in = matches!(
                    queued.command,
                    Command::Session(_) | Command::System(havn_ui_core::data::system::Cmd::Attempt)
                );
                let outcome = if self.session_ended && !signing_in {
                    Err(Refusal::new(
                        Why::Refused,
                        "Your session ended before this was carried out. Sign in and do it again.",
                    ))
                } else {
                    self.execute(queued.command)
                };
                answers.push(Event::Done {
                    id: queued.id,
                    outcome,
                });
            }
        }

        self.carry += millis;
        while self.carry >= 1_000 {
            self.carry -= 1_000;
            self.tick();
        }

        let mut events = std::mem::take(&mut self.notices);
        if !self.link_up {
            // Nothing gets through. Commands wait, the UI keeps what it has,
            // and an answer that was ready when the connection dropped is
            // held until it is back rather than lost.
            self.held.extend(answers);
            return events;
        }
        // The state first, so an answer is read against what it changed.
        events.push(Event::Snapshot(self.data.now()));
        events.append(&mut self.held);
        events.extend(answers);
        events
    }
}

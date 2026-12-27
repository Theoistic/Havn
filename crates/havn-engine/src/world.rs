//! The engine's state: the snapshot the UI is shown, and what only the
//! engine needs to carry on.
//!
//! [`World`] mirrors `ui/demo`'s `World`: area modules take it, read and
//! change `data`, and use the helpers here to place, start and stop
//! containers and to write the audit log. Unlike the simulation, starting
//! or stopping a container here also writes down an [`Op`] for the engine
//! to carry out on the runtime.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use havn_types::Timestamp;
use havn_ui_contract::clock::Clock;
use havn_ui_contract::data::apps::{App, Process, Release};
use havn_ui_contract::data::audit::{self, Via};
use havn_ui_contract::data::cluster::{Container, ContainerState, History};
use havn_ui_contract::data::deploys::Deploy;
use havn_ui_contract::data::{Command, Describe, Outcome, Refusal, Snapshot, session};
use serde::{Deserialize, Serialize};

use crate::downloads::{self, Downloads};
use crate::identity::Identity;
use crate::insight::{Insight, InsightSettings};
use crate::observe::{Observation, Seen, Sightings};
use crate::ops::{Finished, Op, Order, RunSpec};
use crate::{
    admin, advice, alerts, apps, builds, cluster, config, copies, databases, deploys, insight,
    metrics, nodes, passkeys, scan, storage, system, volumes, work,
};

/// The server's clock was a little ahead when it was set back by no more than
/// this. What ran by it then is not run again; when it was further ahead,
/// what it showed counts for nothing.
const A_LITTLE_AHEAD: Duration = Duration::from_secs(3 * 60 * 60);

/// Brings times `noted` by a clock that was ahead back to `now`.
pub(crate) fn bring_back<'a>(noted: impl IntoIterator<Item = &'a mut Timestamp>, now: Timestamp) {
    for at in noted {
        *at = (*at).min(now);
    }
}

/// Who a command is carried out as.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Actor {
    pub name: String,
    pub via: Via,
    /// Where the request came from, for the audit log.
    pub address: String,
    /// What the caller proved, and so what they may do and whose account
    /// a command about "my" passkeys or sessions is about.
    pub through: Through,
}

/// How an [`Actor`] came to be trusted.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Through {
    /// Trusted by whoever runs the engine in this process: Havn itself,
    /// and tests. Nothing that arrives over the network is this.
    #[default]
    Trusted,
    /// A person signed in in a browser: the number of their session.
    Session(u32),
    /// A machine token; the actor's name is the token's name.
    Token,
    /// The bootstrap token `havn server` was started with, for the CLI and
    /// the API before anyone has made a token.
    Bootstrap,
}

impl Actor {
    /// Havn itself, for what happens without anyone asking.
    pub fn havn() -> Self {
        Self {
            name: "Havn".to_owned(),
            via: Via::Havn,
            address: String::new(),
            through: Through::Trusted,
        }
    }
}

impl Default for Actor {
    fn default() -> Self {
        Self::havn()
    }
}

/// What the engine was started with that the areas need to know.
#[derive(Clone, Debug, Default)]
pub(crate) struct Setting {
    /// The name this server shows up under.
    pub node: String,
    /// Where database backups are written, an absolute path. `None` when
    /// the engine keeps nothing on disk: then there is no backup target.
    pub backups: Option<PathBuf>,
    /// How alerts and the advisor run, and where alerts are sent.
    pub insight: InsightSettings,
    /// Whether a reverse proxy carries out the routing table, so that a
    /// deploy's traffic step really moves requests.
    pub proxy: bool,
    pub proxy_ports: crate::ProxyPorts,
    /// Where every web container is taken to listen, in development
    /// (see `routes::address_of`).
    pub dev_upstream: Option<std::net::SocketAddr>,
    /// Where people open Havn, without a trailing slash. Links Havn hands
    /// out start with it.
    pub origin: String,
    /// Havn's own addresses, served by the proxy with certificates.
    pub own_addresses: Vec<crate::OwnAddress>,
    /// How certificates are read and fetched, and names looked up.
    pub tls: crate::tls::Tls,
    /// The object store, while object storage is on.
    pub objects: Option<storage::Objects>,
    /// How Havn itself is kept up to date.
    pub updates: crate::update::Updates,
    /// Where people push their code, on a server with git.
    pub repositories: Option<Arc<dyn crate::builds::Repositories>>,
    /// What opens storage on other servers, where backups go.
    pub remote: Option<Arc<dyn crate::remote::Remote>>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct World {
    /// The truth. Clients get a copy of it.
    pub data: Snapshot,
    /// What tells this installation apart from another on the same container
    /// engine, on all it makes there ([`crate::own`]). The state of an earlier
    /// Havn has none, and gets one.
    #[serde(default = "new_installation")]
    pub(crate) installation: String,
    pub(crate) next_audit: u64,
    /// The number the next deploy gets. Numbers are never given twice, so
    /// nothing late about a deploy that is gone is taken for another's.
    #[serde(default)]
    pub(crate) next_deploy: u32,
    /// When the last tick was, by the server's clock then.
    #[serde(default)]
    ticked: Timestamp,
    /// Which servers there are, and which of them a person closed.
    #[serde(default)]
    pub(crate) servers: nodes::Keep,
    /// Containers waiting their turn in a rolling restart.
    pub(crate) restarts: Vec<String>,
    /// Apps to restart once the deploy under way has ended, and why.
    #[serde(default)]
    pub(crate) restart_after_deploy: BTreeMap<String, String>,
    /// What logs, jobs and commands keep for themselves.
    #[serde(default)]
    pub(crate) work: work::Work,
    /// What app settings keep out of the snapshot: secrets, sealed.
    #[serde(default)]
    pub(crate) config: config::State,
    /// What the database area keeps beyond the snapshot: sealed passwords.
    #[serde(default)]
    pub(crate) databases: databases::Keep,
    /// What is kept of the backups of apps' volumes beyond the snapshot.
    #[serde(default)]
    pub(crate) volumes: volumes::Keep,
    /// The copies of their backups, and of buckets, on another server.
    #[serde(default)]
    pub(crate) copies: copies::Keep,
    /// What object storage keeps beyond the snapshot: sealed key secrets.
    #[serde(default)]
    pub(crate) storage: storage::Keep,
    /// What alerts, the advisor and analytics keep for themselves.
    #[serde(default)]
    pub(crate) insight: Insight,
    /// Havn itself: the key, registry tokens, backups, approvals.
    #[serde(default)]
    pub(crate) system: system::State,
    /// Repository tokens and deploy hooks, sealed and hashed.
    #[serde(default)]
    pub(crate) builds: builds::State,
    /// The scan of an image that is under way.
    #[serde(default)]
    pub(crate) scans: scan::State,
    /// People's passkeys, sessions, token hashes, held requests: what
    /// stands behind `data.admin` and is never shown.
    #[serde(default)]
    pub(crate) identity: Identity,

    // What follows is rebuilt on every start, not kept on disk.
    /// Who the command being carried out is from.
    #[serde(skip)]
    pub(crate) actor: Actor,
    #[serde(skip)]
    pub(crate) setting: Setting,
    /// What each server reported last.
    #[serde(skip)]
    pub(crate) seen: Sightings,
    /// Ops written down and not handed to the engine yet.
    #[serde(skip)]
    pub(crate) ops: Vec<Order>,
    /// Ops the runtime only hears of once a state that knows of them is on
    /// disk, however long that takes: what a crash made Havn forget would be
    /// done again.
    #[serde(skip)]
    ops_once_saved: Vec<Order>,
    /// The state goes to disk before the runtime hears of `ops`, if it can
    /// be saved.
    #[serde(skip)]
    pub(crate) save_now: bool,
    /// Containers with an op under way, which is this one. They are left alone
    /// until it ends.
    #[serde(skip)]
    pub(crate) busy: BTreeMap<Place, Op>,
    /// Why the last attempt to run a container failed.
    #[serde(skip)]
    pub(crate) failures: BTreeMap<Place, String>,
    /// What the servers area keeps beside the snapshot.
    #[serde(skip)]
    pub(crate) nodes: nodes::Local,
    /// Files that wait for whoever asked for them.
    #[serde(skip)]
    pub(crate) downloads: Downloads,
    /// Audit entries written since the engine last appended to the log on
    /// disk, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) unwritten: Vec<audit::Entry>,
}

/// A container, named by its id or key, and the server it is on. What one
/// server has left over can be called the same as what runs on another.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Place {
    server: String,
    container: String,
}

impl Place {
    pub fn new(server: &str, container: &str) -> Self {
        Self {
            server: server.to_owned(),
            container: container.to_owned(),
        }
    }

    pub fn of(container: &Container) -> Self {
        Self::new(&container.node, &container.id)
    }
}

/// A server, and the connection over which it was given something to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Reached {
    pub server: String,
    connection: Option<u64>,
}

fn new_installation() -> String {
    crate::secrets::random_text(b"0123456789abcdef", 16)
}

impl World {
    /// A fresh installation at `now`.
    pub fn new(now: Timestamp) -> Self {
        Self {
            data: Snapshot::empty(now),
            installation: new_installation(),
            next_audit: 1,
            next_deploy: 1,
            ticked: now,
            servers: nodes::Keep::default(),
            restarts: Vec::new(),
            restart_after_deploy: BTreeMap::new(),
            work: work::Work::default(),
            config: config::State::default(),
            databases: databases::Keep::default(),
            volumes: volumes::Keep::default(),
            copies: copies::Keep::default(),
            storage: storage::Keep::default(),
            insight: Insight::default(),
            system: system::State::default(),
            builds: builds::State::default(),
            scans: scan::State::default(),
            identity: Identity::default(),
            actor: Actor::havn(),
            setting: Setting::default(),
            seen: Sightings::default(),
            ops: Vec::new(),
            ops_once_saved: Vec::new(),
            save_now: false,
            busy: BTreeMap::new(),
            failures: BTreeMap::new(),
            nodes: nodes::Local::default(),
            downloads: Downloads::default(),
            unwritten: Vec::new(),
        }
    }

    /// A copy of what is kept on disk, to be written without holding up
    /// whoever needs the world: turning it into JSON takes many times as
    /// long as copying it.
    pub(crate) fn kept(&self) -> Self {
        let mut data = self.data.clone();
        // Command lines can hold passwords, and are looked up again.
        for detail in &mut data.nodes.details {
            detail.processes.clear();
        }
        Self {
            data,
            installation: self.installation.clone(),
            next_audit: self.next_audit,
            next_deploy: self.next_deploy,
            ticked: self.ticked,
            restarts: self.restarts.clone(),
            restart_after_deploy: self.restart_after_deploy.clone(),
            work: self.work.clone(),
            config: self.config.clone(),
            databases: self.databases.clone(),
            volumes: self.volumes.clone(),
            copies: self.copies.clone(),
            storage: self.storage.clone(),
            insight: self.insight.kept(),
            system: self.system.clone(),
            builds: self.builds.clone(),
            scans: self.scans.clone(),
            identity: self.identity.clone(),
            unwritten: self.unwritten.clone(),
            servers: self.servers.clone(),
            // Rebuilt on every start, not kept on disk.
            actor: Actor::havn(),
            setting: Setting::default(),
            seen: Sightings::default(),
            ops: Vec::new(),
            ops_once_saved: Vec::new(),
            save_now: false,
            busy: BTreeMap::new(),
            failures: BTreeMap::new(),
            downloads: Downloads::default(),
            nodes: nodes::Local::default(),
        }
    }

    pub fn now(&self) -> Timestamp {
        self.data.now
    }

    /// The installation's clock: schedules, freeze windows, nightly work
    /// and the notes Havn writes are kept in its zone, whatever zone the
    /// person looking has chosen.
    pub(crate) fn clock(&self) -> Clock {
        self.data.system.installation.clock()
    }

    /// Seconds since `then`.
    pub(crate) fn since(&self, then: Timestamp) -> i64 {
        (self.data.now.as_millis() - then.as_millis()) / 1_000
    }

    /// Whose own views a command belongs to (a revealed secret, the
    /// audit pages they asked for): the person carrying it out.
    pub(crate) fn viewer(&self) -> String {
        crate::identity::viewer_key(&self.actor)
    }

    /// What a person sees before they sign in: the installation's name and
    /// nothing else.
    pub fn public(&self) -> Snapshot {
        let mut public = Snapshot::empty(self.data.now);
        public.cluster.name = self.data.cluster.name.clone();
        public.system.version = self.data.system.version.clone();
        public
    }

    // ---- what area modules build on ----

    pub(crate) fn app_mut(&mut self, name: &str) -> Result<&mut App, Refusal> {
        self.data.known_app_mut(name)
    }

    pub(crate) fn app(&self, name: &str) -> Result<&App, Refusal> {
        self.data.known_app(name)
    }

    /// Release `version` of `app`, to change it.
    pub(crate) fn release_mut(&mut self, app: &str, version: u32) -> Option<&mut Release> {
        let releases = &mut self.app_mut(app).ok()?.releases;
        releases.iter_mut().find(|known| known.version == version)
    }

    /// The deploy with number `id`, whichever app it is of.
    pub(crate) fn deploy(&self, id: u32) -> Option<&Deploy> {
        self.data.deploys.iter().find(|deploy| deploy.id == id)
    }

    pub(crate) fn deploy_mut(&mut self, id: u32) -> Option<&mut Deploy> {
        self.data.deploys.iter_mut().find(|deploy| deploy.id == id)
    }

    /// What its server said about container `id` when it last answered.
    pub(crate) fn seen(&self, id: &str) -> Option<&Seen> {
        self.seen.of(self.data.container(id)?)
    }

    /// Whether `server` answers: what is on one that does not is not known,
    /// and it is given nothing to do.
    pub(crate) fn answers(&self, server: &str) -> bool {
        self.seen.answers(server)
    }

    /// `server` as it is reached now.
    pub(crate) fn reached(&self, server: &str) -> Reached {
        Reached {
            server: server.to_owned(),
            connection: self.nodes.about(server).connection,
        }
    }

    /// Whether what failed there failed with the connection or the container
    /// engine, and so says nothing of the thing itself.
    pub(crate) fn is_cut_off(&self, on: &Reached) -> bool {
        !self.answers(&on.server) || self.reached(&on.server) != *on
    }

    /// Whether an op for `container` on `server` is under way.
    pub(crate) fn is_busy(&self, server: &str, container: &str) -> bool {
        self.busy.contains_key(&Place::new(server, container))
    }

    /// Adds a container of `process` at `release` on `node`, running
    /// `image`, and asks the runtime to run it. Returns its id.
    pub(crate) fn start_container(
        &mut self,
        app: &str,
        process: &Process,
        release: u32,
        image: &str,
        node: &str,
    ) -> String {
        let prefix = format!("{app}-{}-r{release}-", process.name);
        // The lowest replica number not in use, found in one pass. One that
        // was given up may run still, and is told apart by its number.
        let listed = self.data.cluster.containers.iter();
        let given_up = self.servers.given_up.values().flat_map(BTreeMap::keys);
        let taken: BTreeSet<u32> = listed
            .map(|container| &container.id)
            .chain(given_up)
            .filter_map(|id| id.strip_prefix(&prefix)?.parse().ok())
            .collect();
        let index = (0..)
            .find(|index| !taken.contains(index))
            .unwrap_or_default();
        let id = format!("{prefix}{index}");
        let now = self.now();
        self.data.cluster.containers.push(Container {
            id: id.clone(),
            app: app.to_owned(),
            process: process.name.clone(),
            command: process.command.clone(),
            release,
            node: node.to_owned(),
            state: ContainerState::Starting,
            since: now,
            volumes: Vec::new(),
            started: now,
            restarts: 0,
            restarted: None,
            last_exit: None,
            cpu: History::default(),
            cpu_limit: process.cpu,
            memory: History::default(),
            memory_limit: process.memory,
        });
        self.run(&id, image);
        id
    }

    /// Asks the runtime to run container `id`, which is already listed,
    /// from `image`: create it if it is missing, start it if it stopped.
    pub(crate) fn run(&mut self, id: &str, image: &str) {
        if let Some((server, spec)) = self.run_spec(id, image) {
            self.failures.remove(&Place::new(&server, id));
            self.op(&server, Op::Run(spec));
        }
    }

    /// Where container `id` runs and what the runtime there is told to run
    /// it from `image`. It is then listed with the volumes that go with it.
    fn run_spec(&mut self, id: &str, image: &str) -> Option<(String, RunSpec)> {
        let container = self.data.container(id)?;
        let server = container.node.clone();
        let (app, process, release) = (
            container.app.clone(),
            container.process.clone(),
            container.release,
        );
        let (cpu, memory) = (container.cpu_limit, container.memory_limit);
        let command = container.command.clone();
        let volumes = config::volumes::of_process(self, &app, &process);
        let names = volumes.keys().cloned().collect();
        self.container_mut(id)?.volumes = names;
        let env = config::environment(self, &app, &process, release);
        let known = self.data.app(&app);
        let spec = RunSpec {
            web: known.is_some_and(|app| app.serves(&process)),
            windows: known.is_some_and(|app| app.windows),
            command,
            networks: self.networks(&app, &server),
            volumes,
            container: id.to_owned(),
            app,
            process,
            release,
            image: image.to_owned(),
            cpu,
            memory,
            env,
            auth: system::pull_auth(self, image),
        };
        Some((server, spec))
    }

    /// The networks of the databases `app` uses that are on `server`.
    pub(crate) fn networks(&self, app: &str, server: &str) -> BTreeMap<String, Option<String>> {
        let databases = self.data.databases.used_by(app);
        databases
            .filter(|database| database.node == server)
            .map(|database| (format!("havn-db-{}", database.name), None))
            .collect()
    }

    /// The image a container of `app` at `release` runs.
    pub(crate) fn image_of(&self, app: &str, release: u32) -> Option<String> {
        let app = self.data.app(app)?;
        app.release(release).map(|release| release.image.clone())
    }

    pub(crate) fn container_mut(&mut self, id: &str) -> Option<&mut Container> {
        self.data
            .cluster
            .containers
            .iter_mut()
            .find(|container| container.id == id)
    }

    /// Asks a container to finish its requests and go. It leaves the list
    /// once the runtime no longer has it.
    pub(crate) fn stop_container(&mut self, id: &str) {
        let now = self.now();
        let Some(container) = self.container_mut(id) else {
            return;
        };
        if container.state == ContainerState::Stopping {
            return;
        }
        container.state = ContainerState::Stopping;
        container.since = now;
        let server = container.node.clone();
        // A silent server is asked once it is back.
        if self.answers(&server) {
            self.remove(&server, id);
        }
    }

    /// Stops the containers of `app` that are `unwanted`, and says how many
    /// those are.
    pub(crate) fn stop_containers(
        &mut self,
        app: &str,
        unwanted: impl Fn(&Container) -> bool,
    ) -> usize {
        let ids: Vec<String> = self
            .data
            .cluster
            .of_app(app)
            .filter(|container| unwanted(container))
            .map(|container| container.id.clone())
            .collect();
        for id in &ids {
            self.stop_container(id);
        }
        ids.len()
    }

    /// Asks the runtime of `server` to remove container `id`, whatever the
    /// snapshot says of it.
    pub(crate) fn remove(&mut self, server: &str, id: &str) {
        let app = self.data.container(id).map(|c| c.app.clone());
        let grace = config::stop_grace(self, app.as_deref().unwrap_or_default());
        let container = id.to_owned();
        self.op(server, Op::Remove { container, grace });
    }

    /// Restarts a running container in place, or makes it anew if its
    /// process has other volumes by now.
    pub(crate) fn restart_container(&mut self, id: &str) {
        let now = self.now();
        let Some(container) = self.container_mut(id) else {
            return;
        };
        container.state = ContainerState::Starting;
        container.since = now;
        let (app, release) = (container.app.clone(), container.release);
        let grace = config::stop_grace(self, &app);
        let image = self.image_of(&app, release);
        if let Some((server, spec)) = image.and_then(|image| self.run_spec(id, &image)) {
            self.op(&server, Op::Restart { spec, grace });
        }
    }

    /// Writes down an op for the runtime of `server`, and leaves its
    /// container alone until the op ends.
    pub(crate) fn op(&mut self, server: &str, op: Op) {
        let order = self.order(server, op);
        self.ops.push(order);
    }

    /// [`World::op`], for one that must never be carried out twice.
    pub(crate) fn op_once_saved(&mut self, server: &str, op: Op) {
        let order = self.order(server, op);
        self.ops_once_saved.push(order);
    }

    fn order(&mut self, server: &str, op: Op) -> Order {
        // The answer to one for a service goes to whoever asked, by its
        // ticket. Kept here it would stay, with the secrets in it.
        if !matches!(op, Op::Service(_)) {
            let place = Place::new(server, op.container());
            self.busy.insert(place, op.clone());
        }
        let server = server.to_owned();
        Order { server, op }
    }

    /// The op for `container` that waits for the state to be saved is not
    /// wanted any more, if there is one.
    pub(crate) fn forget_unsaved(&mut self, container: &str) {
        let busy = &mut self.busy;
        self.ops_once_saved.retain(|order| {
            let stays = order.op.container() != container;
            if !stays {
                busy.remove(&Place::new(&order.server, container));
            }
            stays
        });
    }

    /// `server` was taken out: nothing is asked of it any more, and nothing
    /// is expected.
    pub(crate) fn forget_server(&mut self, server: &str) {
        self.seen.forget(server);
        self.ops.retain(|order| order.server != server);
        self.ops_once_saved.retain(|order| order.server != server);
        self.busy.retain(|place, _| place.server != server);
        self.failures.retain(|place, _| place.server != server);
    }

    /// Whether the request with `ticket` waits for the state to be on disk.
    pub(crate) fn is_unsaved_request(&self, ticket: u64) -> bool {
        let mut waiting = self.ops_once_saved.iter();
        waiting.any(|order| order.op.is_request(ticket))
    }

    /// Such a request never goes out.
    pub(crate) fn forget_unsaved_request(&mut self, ticket: u64) {
        self.ops_once_saved
            .retain(|order| !order.op.is_request(ticket));
    }

    /// Writes an audit entry as the current actor.
    pub(crate) fn audit(
        &mut self,
        action: &str,
        target: &str,
        result: audit::Result,
        detail: &str,
    ) {
        let entry = audit::Entry {
            id: self.next_audit,
            at: self.now(),
            who: self.actor.name.clone(),
            via: self.actor.via,
            action: action.to_owned(),
            target: target.to_owned(),
            result,
            detail: detail.to_owned(),
            address: self.actor.address.clone(),
        };
        self.next_audit += 1;
        self.unwritten.push(entry.clone());
        // Newest first, as the audit page shows it.
        self.data.audit.insert(0, entry);
    }

    // ---- commands ----

    /// Carries out `command` as `actor` and writes it to the audit log.
    pub fn execute(&mut self, actor: &Actor, command: Command) -> Outcome {
        self.actor = actor.clone();
        let described = command.describe();
        let quiet = matches!(command, Command::Session(_)) || described.reads;
        let outcome = self.dispatch(command);
        if !quiet {
            let result = match &outcome {
                Ok(_) => audit::Result::Succeeded,
                Err(refusal) => audit::Result::Failed(refusal.message.clone()),
            };
            self.audit(described.action, &described.target, result, "");
        }
        self.actor = Actor::havn();
        outcome
    }

    /// Hands `command` to its area as the current actor, and writes
    /// nothing down: the caller does.
    pub(crate) fn dispatch(&mut self, command: Command) -> Outcome {
        match command {
            Command::Session(command) => crate::session::exec(self, command),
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
        }
    }

    /// Writes down a command that was refused before it reached the areas,
    /// such as a sign-in without proof.
    pub fn refuse(&mut self, actor: &Actor, command: &Command, refusal: Refusal) -> Outcome {
        self.actor = actor.clone();
        let described = command.describe();
        self.audit(
            described.action,
            &described.target,
            audit::Result::Failed(refusal.message.clone()),
            "",
        );
        self.actor = Actor::havn();
        Err(refusal)
    }

    /// One second passes, and this is what the runtime said meanwhile.
    pub fn tick(&mut self, observation: Observation) {
        self.data.now = observation.now;
        let before = std::mem::replace(&mut self.ticked, observation.now);
        // The state of an earlier Havn does not say when its last tick was.
        if observation.now < before || before == Timestamp::default() {
            self.clock_set_back(before.duration_since(observation.now));
        }
        for (server, reading) in &observation.servers {
            let is_silent = reading.listing.silence().is_some();
            self.settle(server, &reading.finished, is_silent);
            self.repeat(server, &reading.cut_off);
        }
        cluster::tick(self, &observation);
        metrics::tick(self, &observation);
        builds::tick(self, &observation.builds);
        scan::tick(self, &observation.scans);
        deploys::tick(self);
        apps::tick(self);
        config::tick(self, &observation.certs);
        deploys::restart_waiting(self);
        work::tick(self, &observation);
        nodes::tick(self, &observation);
        databases::tick(self, &observation);
        volumes::tick(self, &observation);
        copies::tick(self);
        storage::tick(self);
        admin::tick(self);
        downloads::tick(self);
        system::tick(self);
        insight::tick(self, &observation);
    }

    /// The server's clock was `ahead` by this much and was set right. What
    /// was noted by it lies in the future, and what waits for a time after
    /// that would wait until the clock gets there again.
    fn clock_set_back(&mut self, ahead: Duration) {
        let far = ahead > A_LITTLE_AHEAD;
        cluster::clock_set_back(self);
        nodes::clock_set_back(self);
        config::clock_set_back(self);
        deploys::clock_set_back(self);
        scan::clock_set_back(self);
        work::clock_set_back(self, far);
        databases::clock_set_back(self, far);
        volumes::clock_set_back(self);
        self.copies.clock_set_back();
        system::clock_set_back(self);
        passkeys::clock_set_back(self);
        insight::clock_set_back(self);
    }

    /// Takes in how the ops handed to `server` earlier ended.
    fn settle(&mut self, server: &str, finished: &[Finished], is_silent: bool) {
        let now = self.now();
        for done in finished {
            if done.service.is_some() {
                // The database area reads those itself.
                continue;
            }
            let place = Place::new(server, &done.container);
            let op = self.busy.remove(&place);
            let Some(failure) = &done.failure else {
                if let Some(Op::Run(_) | Op::Restart { .. }) = op {
                    self.work.began_anew(&done.container);
                }
                continue;
            };
            tracing::warn!(server, container = %done.container, %failure, "a container op failed");
            let container = self.container_mut(&done.container);
            let container = container.filter(|container| container.node == server);
            if is_silent && container.is_some() {
                // The server went away meanwhile. Whether the container is
                // there shows once it is back, and if not it is run again.
                continue;
            }
            if let Some(container) = container
                && container.state == ContainerState::Starting
            {
                container.state = ContainerState::Exited;
                container.since = now;
            }
            self.failures.insert(place, failure.clone());
        }
    }

    /// The ops for `cut_off` on `server` did not work because the connection
    /// they went out on was gone, which says nothing about the containers.
    /// Each may have got anywhere, and is safe to repeat: those that are
    /// wanted still go out again.
    fn repeat(&mut self, server: &str, cut_off: &[String]) {
        for container in cut_off {
            let Some(op) = self.busy.remove(&Place::new(server, container)) else {
                continue;
            };
            let is_wanted = match &op {
                Op::Run(_) | Op::Restart { .. } => {
                    let container = self.data.container(container);
                    container.is_some_and(|c| c.state != ContainerState::Stopping)
                }
                Op::RunOnce(once) => self.work.wants_once(&once.key),
                Op::Remove { .. } | Op::RemoveOnce { .. } => true,
                // Never kept, see `order`.
                Op::Service(_) => false,
            };
            if is_wanted {
                self.op(server, op);
            }
        }
    }

    /// Hands out the ops written down since the last call.
    pub fn take_ops(&mut self) -> Vec<Order> {
        std::mem::take(&mut self.ops)
    }

    /// Hands out the ops that go out once the state as it is now is saved.
    pub(crate) fn take_ops_once_saved(&mut self) -> Vec<Order> {
        std::mem::take(&mut self.ops_once_saved)
    }

    /// The state could not be saved, so `ops` wait for the next try.
    pub(crate) fn not_saved(&mut self, orders: Vec<Order>) {
        for order in &orders {
            deploys::release_command_held(self, &order.server, order.op.container());
        }
        self.ops_once_saved.extend(orders);
    }

    /// Names the person the snapshot is for. There is one kind of person,
    /// an admin, and for now one admin; their clock settings are kept.
    pub(crate) fn name_the_admin(&mut self, name: &str) {
        let clock = self.data.session.clock;
        self.data.session = session::Session {
            name: name.to_owned(),
            initials: name
                .chars()
                .next()
                .map(|first| first.to_uppercase().collect())
                .unwrap_or_default(),
            clock,
            joining: None,
        };
    }
}

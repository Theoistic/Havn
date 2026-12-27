//! [`Engine`]: the world behind a lock, the clock that moves it, the
//! servers its ops go to, and the file it is kept in.

use std::collections::BTreeMap;
use std::future::Future;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use havn_runtime_api::ContainerRuntime;
use havn_types::routing::{RoutingTable, TrafficMinute};
use havn_types::tls::Certificate;
use havn_types::{ContainerId, Timestamp};
use havn_ui_contract::data::system::Installation;
use havn_ui_contract::data::{Command, Outcome, Receipt, Refusal, Snapshot};
use tokio::sync::watch;
use tokio::task::AbortHandle;

use crate::alerts;
use crate::audit_log::AuditLog;
use crate::backup;
use crate::builds::{self, GitRemote, Repositories};
use crate::carry::{self, Errand};
use crate::chores::{self, Chore, Writing, Written};
use crate::container_history::ContainerHistory;
use crate::copies;
use crate::host::{Host, Lookout};
use crate::identity::{self, AUDIT_SHOWN};
use crate::insight::InsightSettings;
use crate::nodes;
use crate::notify::{self, Delivery, Notifier};
use crate::observe::{Listing, Observation};
use crate::ops::{self, Finished, Op, Order};
use crate::passkeys::Passkeys;
use crate::probe::RegistryProbe;
use crate::process_history::{self, ProcessHistory};
use crate::routes;
use crate::scan;
use crate::secrets::KeyError;
use crate::servers::{Access, Here, Peer, Servers, Way, not_connected};
use crate::services;
use crate::storage;
use crate::store::{Store, StoreError};
use crate::system;
use crate::tls::{self, Tls};
use crate::update::{self, Updates};
use crate::volumes;
use crate::work::{Read, Reading};
use crate::world::{Actor, Setting, World};

/// Where the time comes from. The server reads the system clock; tests
/// move a clock of their own.
pub trait Clock: Send + Sync {
    fn now(&self) -> Timestamp;
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Timestamp {
        Timestamp::from_system_time(SystemTime::now())
    }
}

/// How ops reach the runtime.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Settle {
    /// Each op runs on its own task and the tick does not wait for it.
    /// A slow image pull holds up nothing else. For the server.
    #[default]
    Background,
    /// The tick carries out its ops one after another before it returns.
    /// Every run is the same. For tests.
    Inline,
}

/// An address of Havn itself that the proxy serves over https, with a
/// certificate Havn gets for it: where people open it, or object storage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnAddress {
    pub host: String,
    /// Where on this machine it is answered.
    pub upstream: SocketAddr,
}

/// Where a reverse proxy listens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProxyPorts {
    pub http: u16,
    pub https: u16,
}

impl Default for ProxyPorts {
    fn default() -> Self {
        Self {
            http: 80,
            https: 443,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    /// The name this server shows up under.
    pub node_name: String,
    /// The name of the installation, shown on every page.
    pub cluster_name: String,
    /// The person the UI is for. There is one admin for now.
    pub admin: String,
    /// Where the state is kept. `None` keeps it in memory only.
    pub data_dir: Option<PathBuf>,
    /// The longest a stopping container is given to finish its requests.
    /// Each app's own grace (its health check settings) applies within it.
    pub stop_grace: Duration,
    pub settle: Settle,
    /// Where the server's own figures come from.
    pub host: Host,
    /// How alerts and the advisor run, and where alerts are sent.
    pub insight: InsightSettings,
    /// What sends alerts on their way. Without one, every attempt fails
    /// and says so.
    pub notifier: Option<Arc<dyn Notifier>>,
    /// How the installation is set up: its address, app suffix and zone.
    pub installation: Installation,
    /// How registries are asked whether they answer. `None` asks nothing,
    /// and says so where it matters.
    pub probe: Option<Arc<dyn RegistryProbe>>,
    pub web_probe: Option<Arc<dyn crate::probe::WebProbe>>,
    /// How Git repositories are asked where a branch is. `None`: builds
    /// and "deploy when the branch changes" fail, and say why.
    pub git: Option<Arc<dyn GitRemote>>,
    /// The repositories people push their code to. `None`: pushes are
    /// refused, and the deploy page says why.
    pub repositories: Option<Arc<dyn Repositories>>,
    /// A reverse proxy routes by [`Engine::routes`] and serves
    /// [`Engine::certificates`]. Without one a deploy's traffic step is
    /// skipped and the new release is live once healthy.
    pub proxy: bool,
    /// The ports in the addresses people are told an app is at.
    pub proxy_ports: ProxyPorts,
    /// Havn's own addresses that the proxy serves over https.
    pub own_addresses: Vec<OwnAddress>,
    /// How certificates are read and got from Let's Encrypt, and how names
    /// are looked up. Each part left out is refused, and says so.
    pub tls: Tls,
    /// Development only: where every web container is taken to listen,
    /// overriding port discovery.
    pub dev_upstream: Option<SocketAddr>,
    /// The address people open Havn at, such as `http://localhost:7080`.
    /// Passkeys are bound to its host name, and the links Havn hands out
    /// (setup, invitations) start with it.
    pub public_origin: String,
    /// The token `havn server` was started with, for the CLI and the API.
    /// Kept only as a hash.
    pub bootstrap_token: Option<String>,
    /// Development only: the key of an address that signs a browser in
    /// without a passkey ([`Engine::dev_sign_in`]). `None` in production,
    /// where there is no such address.
    pub dev_sign_in: Option<String>,
    /// The object store and where it is reached. `None`: object storage is
    /// off, and the page Object storage says so.
    pub objects: Option<crate::storage::Objects>,
    /// How Havn itself is kept up to date.
    pub updates: Updates,
    /// What carries backups to other servers. `None`: a target on one is
    /// refused, and says why.
    pub remote: Option<Arc<dyn crate::remote::Remote>>,
}

impl Config {
    pub fn new(node_name: impl Into<String>) -> Self {
        let node_name = node_name.into();
        Self {
            cluster_name: node_name.clone(),
            node_name,
            admin: "admin".to_owned(),
            data_dir: None,
            // The most an app's grace may be, so that grace always applies.
            stop_grace: Duration::from_secs(600),
            settle: Settle::Background,
            host: Host::system(),
            insight: InsightSettings::default(),
            notifier: None,
            installation: Installation::default(),
            probe: None,
            web_probe: None,
            git: None,
            repositories: None,
            proxy: false,
            proxy_ports: ProxyPorts::default(),
            own_addresses: Vec::new(),
            tls: Tls::default(),
            dev_upstream: None,
            public_origin: "http://localhost:7080".to_owned(),
            bootstrap_token: None,
            dev_sign_in: None,
            objects: None,
            updates: Updates::default(),
            remote: None,
        }
    }
}

/// The latest load figures of one container.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Usage {
    /// Cores in use.
    pub cores: Option<f64>,
    /// Bytes of memory in use.
    pub memory: Option<f64>,
}

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("The runtime publishes web endpoints but no HTTP probe is configured")]
    MissingWebProbe,
    #[error(
        "{host} is to be Havn's own address, but it is a domain of the app {app}: give Havn another address, or start it without one and remove the domain from the app first"
    )]
    AddressTaken { host: String, app: String },
    #[error(
        "This server is to be called {0}, but that is the name of another server that joined, or that was removed and has databases or volumes on record: give this one another name"
    )]
    NameTaken(String),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Key(#[from] KeyError),
}

/// The installation, shared by every request. Cheap to clone.
#[derive(Clone)]
pub struct Engine {
    pub(crate) inner: Arc<Inner>,
}

pub(crate) struct Inner {
    world: Mutex<World>,
    /// Every server containers run on, and its runtime.
    pub(crate) servers: Servers,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) config: Config,
    store: Option<Store>,
    /// The audit log on disk, beside the state file.
    audit_log: Option<AuditLog>,
    /// Held by whoever writes those two. Taken before the lock on the
    /// world, never while holding it: see [`Engine::keep`].
    writing: Mutex<()>,
    /// The relying party and the passkey ceremonies under way.
    pub(crate) passkeys: Passkeys,
    /// The hash of the bootstrap token, if one was given.
    pub(crate) bootstrap: Option<String>,
    /// The setup link made at start while nobody can sign in, to print.
    setup_link: Option<String>,
    /// Whether a newer version of Havn is in place of this one.
    replaced: watch::Sender<bool>,
    /// Counts every change clients should hear about.
    pub(crate) revision: watch::Sender<u64>,
    /// What the reverse proxy should route by.
    routes: watch::Sender<RoutingTable>,
    /// What the reverse proxy should serve over HTTPS.
    certificates: watch::Sender<Vec<Certificate>>,
    /// What looking names up and asking for certificates learnt since the
    /// last tick.
    secured: Mutex<Vec<tls::News>>,
    /// Figures that were written since the last tick.
    written: Mutex<Vec<Written>>,
    /// What builds and looks at branches learnt since the last tick.
    built: Mutex<Vec<builds::News>>,
    /// What scans of images learnt since the last tick.
    scanned: Mutex<Vec<scan::News>>,
    /// The build or the scan under way for a deploy, to stop one nobody waits
    /// for.
    under_way: Mutex<BTreeMap<u32, AbortHandle>>,
    /// Held by whoever gathers log lines into a file, in memory.
    gathering: Mutex<()>,
    /// Held by the push that is arriving, for each app.
    pub(crate) pushing: Mutex<BTreeMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Images on their way from one server to another.
    pub(crate) carrying: Mutex<carry::Turns>,
    /// Havn was asked to stop.
    stopping: AtomicBool,
    /// Ticks since the engine started.
    ticks: Mutex<u64>,
}

/// How long a stopping engine waits for messages that are on their way.
const LAST_ANSWERS: Duration = Duration::from_secs(5);
/// How often the state is written while only time passes. Commands are
/// written at once.
const SAVE_EVERY_TICKS: u64 = 5;

impl Engine {
    /// Loads the state from `config.data_dir`, or begins a fresh one. The
    /// server Havn runs on is reached through `runtime`; those that joined
    /// are silent until each connects ([`Engine::server_connected`]).
    pub async fn start(
        runtime: Arc<dyn ContainerRuntime>,
        clock: Arc<dyn Clock>,
        config: Config,
    ) -> Result<Self, EngineError> {
        let store = config.data_dir.as_deref().map(Store::open).transpose()?;
        let now = clock.now();
        let mut world = match &store {
            Some(store) => store.load()?,
            None => None,
        }
        .unwrap_or_else(|| World::new(now));
        world.data.now = now;
        crate::deploys::resume_numbers(&mut world);
        world.setting = Setting {
            node: config.node_name.clone(),
            backups: config.data_dir.as_deref().map(|dir| {
                std::path::absolute(dir.join("backups")).unwrap_or_else(|_| dir.join("backups"))
            }),
            insight: config.insight.clone(),
            proxy: config.proxy,
            proxy_ports: config.proxy_ports,
            dev_upstream: config.dev_upstream,
            origin: config.public_origin.trim_end_matches('/').to_owned(),
            own_addresses: config.own_addresses.clone(),
            tls: config.tls.clone(),
            objects: config.objects.clone(),
            updates: config.updates.clone(),
            repositories: config.repositories.clone(),
            remote: config.remote.clone(),
        };
        if world.servers.knows(&config.node_name) {
            return Err(EngineError::NameTaken(config.node_name));
        }
        crate::cluster::take_over_unknown(&mut world);
        if let Some(backups) = &world.setting.backups {
            services::sweep(backups);
        }
        if runtime.caps().web_endpoints
            && config.dev_upstream.is_none()
            && config.web_probe.is_none()
        {
            return Err(EngineError::MissingWebProbe);
        }
        world.data.capabilities = havn_ui_contract::data::Capabilities {
            server: true,
            persistent: store.is_some(),
            http_probes: runtime.caps().web_endpoints && config.dev_upstream.is_none(),
            proxy: config.proxy,
            pushes: world
                .setting
                .repositories
                .as_ref()
                .map(|_| format!("{}{}", world.setting.origin, builds::PUSH_PATH)),
            fetches: config.git.is_some(),
            ..Default::default()
        };
        builds::start(&mut world);
        world.data.cluster.name = config.cluster_name.clone();
        world.name_the_admin(&config.admin);
        world.data.system.version = env!("CARGO_PKG_VERSION").to_owned();
        world.data.system.running_since = now;
        // Requests are measured only while a proxy runs and says so.
        world.data.analytics.measuring_since = None;
        // Older versions kept these in the state file, where what a command
        // printed could hold a secret in clear.
        world.data.nodes.ran.clear();
        world.data.nodes.series = None;
        world.nodes.history =
            ContainerHistory::open(config.data_dir.as_ref().map(|dir| dir.join("metrics")));
        world.insight.history = ProcessHistory::open(
            config
                .data_dir
                .as_ref()
                .map(|dir| dir.join(process_history::FILE)),
            std::mem::take(&mut world.insight.history),
        );
        world.work.attach(config.data_dir.as_deref())?;
        let mark = config.data_dir.as_deref().map(backup::mark).transpose()?;
        if let Some(mark) = mark.flatten() {
            crate::system::restored(&mut world, mark);
        }
        crate::system::start(
            &mut world,
            config.installation.clone(),
            config.data_dir.as_deref(),
            config.probe.is_some(),
        )?;
        crate::volumes::start(&mut world);
        crate::config::take_own_addresses(&mut world)?;
        let audit_log = config.data_dir.as_deref().map(AuditLog::open);
        if let Some(log) = &audit_log {
            load_audit(&mut world, log)?;
        }
        if world.data.admin.sessions.hours == 0 {
            world.data.admin.sessions.hours = identity::DEFAULT_SESSION_HOURS;
        }
        crate::passkeys::start(&mut world);
        let setup_link = crate::passkeys::setup_link(&mut world);
        let passkeys = Passkeys::new(&config.public_origin, &config.cluster_name);
        let bootstrap = config.bootstrap_token.as_deref().map(identity::hash);

        let (revision, _) = watch::channel(0);
        let (replaced, _) = watch::channel(false);
        let (routes, _) = watch::channel(RoutingTable::default());
        let (certificates, _) = watch::channel(Vec::new());
        let servers = Servers::new(world.installation.clone(), config.settle);
        let here = Access {
            runtime,
            host: Arc::new(Lookout::new(&config.host).beside(config.data_dir.clone())),
            way: Arc::new(Here),
        };
        servers.connect(&Peer::own(&config.node_name), here);
        let engine = Self {
            inner: Arc::new(Inner {
                world: Mutex::new(world),
                servers,
                clock,
                config,
                store,
                audit_log,
                writing: Mutex::default(),
                passkeys,
                bootstrap,
                setup_link,
                replaced,
                revision,
                routes,
                certificates,
                secured: Mutex::default(),
                written: Mutex::default(),
                built: Mutex::default(),
                scanned: Mutex::default(),
                under_way: Mutex::default(),
                gathering: Mutex::default(),
                pushing: Mutex::default(),
                carrying: Mutex::default(),
                stopping: AtomicBool::new(false),
                ticks: Mutex::new(0),
            }),
        };
        // An id that is new is on disk before anything is made with it.
        engine.save()?;
        if let Some(dir) = &engine.inner.config.data_dir {
            backup::drop_mark(dir)?;
        }
        // A first look at the runtime, so the server and its containers
        // are known before the first command arrives.
        engine.tick().await;
        engine.save()?;
        Ok(engine)
    }

    /// The world, for one step. A panic half way through a step leaves it
    /// half changed, so nobody reads or saves it after that: every later
    /// step fails here, the next tick among them, which ends [`Engine::run`].
    pub(crate) fn world(&self) -> MutexGuard<'_, World> {
        self.inner
            .world
            .lock()
            .expect("an earlier step panicked and left the state half changed")
    }

    /// The address to open once to set up a fresh installation, made at
    /// start while nobody can sign in yet. `None` once someone can.
    pub fn setup_link(&self) -> Option<String> {
        self.inner.setup_link.clone()
    }

    /// Carries out `command` as `actor`, writes it down, and answers.
    pub fn execute(&self, actor: &Actor, command: Command) -> Outcome {
        let mut world = self.world();
        world.data.now = self.inner.clock.now();
        let outcome = world.execute(actor, command);
        let outcome = match world.work.take_reading() {
            // Nothing changed that has to be saved, and nobody else
            // waits while the disk is read.
            Some(reading) => {
                drop(world);
                self.read_logs(actor, reading)
            }
            None => {
                self.route(&world);
                let saved = self.keep(world);
                outcome.and_then(|receipt| saved.map(|()| receipt))
            }
        };
        self.changed();
        outcome
    }

    /// Reads older log lines without the lock on the world, and keeps them
    /// for `actor` to see or to fetch as a file.
    fn read_logs(&self, actor: &Actor, reading: Reading) -> Outcome {
        let read = with_the_disk(|| {
            let _turn = reading.is_file().then(|| lock(&self.inner.gathering));
            reading.run()
        })?;
        let mut world = self.world();
        // Signed out or revoked meanwhile: nobody is left to see it.
        if !identity::stands(&world, actor) {
            return Ok(Receipt::silent());
        }
        let viewer = identity::viewer_key(actor);
        match read {
            Read::Page(number, older) => {
                world.work.found(viewer, number, older);
                Ok(Receipt::silent())
            }
            Read::File(file) => file.offer(&mut world, viewer),
        }
    }

    /// The state everyone shares, with the revision it is at: without
    /// what belongs to one viewer (see [`Engine::view`]).
    pub fn snapshot(&self) -> (u64, Snapshot) {
        let revision = *self.inner.revision.borrow();
        (revision, self.world().data.clone())
    }

    /// Waits until the revision is no longer `seen`, or `longest` passed.
    /// Returns the revision then.
    pub async fn changed_after(&self, seen: u64, longest: Duration) -> u64 {
        let mut watching = self.inner.revision.subscribe();
        let wait = watching.wait_for(|revision| *revision != seen);
        // Either way the caller reads the current state next.
        let _ = tokio::time::timeout(longest, wait).await;
        *self.inner.revision.borrow()
    }

    /// What the reverse proxy measured: each app's requests, failed
    /// requests and response times, minute by minute. The same minute may
    /// come again; the newest figures win.
    pub fn record_traffic(&self, minutes: Vec<TrafficMinute>) {
        {
            let mut world = self.world();
            world.data.now = self.inner.clock.now();
            crate::analytics::record_traffic(&mut world, minutes);
        }
        self.changed();
    }

    /// The agent of `peer` has made its link, and `way` leads there. It is
    /// closed when the server is taken out, whatever has become of the server
    /// until then, and right away when that has happened already: the answer
    /// says whether the server is one of Havn's.
    pub fn server_linked(&self, peer: &Peer, way: Arc<dyn Way>) -> bool {
        let is_known = self.knows(peer);
        if is_known {
            self.inner.servers.link(peer, way);
        } else {
            way.close();
        }
        is_known
    }

    /// `peer` is reached through `access` from now on, instead of what it was
    /// reached through before. Answers the number of this connection, for
    /// [`Engine::server_disconnected`], or `None` when it was closed because
    /// the server is not one of Havn's any more.
    pub fn server_connected(&self, peer: &Peer, access: Access) -> Option<u64> {
        if self.knows(peer) {
            return Some(self.inner.servers.connect(peer, access));
        }
        access.way.close();
        None
    }

    /// `peer` is not connected, for `why`, unless it is. For one whose agent
    /// came and which cannot be driven all the same.
    pub fn server_unreachable(&self, peer: &Peer, why: &str) {
        self.inner.servers.stays_away(peer, why);
    }

    /// The connection `number` of `peer` is gone, and nothing is known of the
    /// server until it connects again. `why` ends a sentence. A newer
    /// connection is left alone.
    pub fn server_disconnected(&self, peer: &Peer, number: u64, why: &str) {
        self.inner.servers.disconnect(peer, number, why);
    }

    /// Whether `peer` is one of the servers that joined, and not one that was
    /// taken out since.
    fn knows(&self, peer: &Peer) -> bool {
        self.world().servers.peers().contains(peer)
    }

    /// The latest load figures of a runtime container on `server`, as they
    /// were sampled there. Taken in on the next tick.
    pub fn record_usage(&self, server: &str, container: ContainerId, usage: Usage) {
        self.inner.servers.record_usage(server, container, usage);
    }

    /// One second passes: reads the servers, moves the world on, and hands
    /// out the ops that produced.
    pub async fn tick(&self) {
        let began = self.inner.clock.now();
        let ticks = {
            let mut ticks = lock(&self.inner.ticks);
            *ticks += 1;
            *ticks
        };
        // Chores asked for by commands since the last tick, so that an
        // answer carried out inline is seen by this very tick.
        let (peers, asked) = {
            let mut world = self.world();
            let mut peers = world.servers.peers();
            peers.push(Peer::own(&world.setting.node));
            (peers, world.nodes.take_chores())
        };
        self.inner.servers.are(&peers);
        self.hand_out_chores(asked).await;
        // Taken before the servers are read: what failed because a connection
        // was lost is then taken in by a tick that knows of the loss.
        let builds = std::mem::take(&mut *lock(&self.inner.built));
        let scans = std::mem::take(&mut *lock(&self.inner.scanned));
        let servers = &self.inner.servers;
        // The first look is waited for, so that this server and its
        // containers are known before the first command arrives.
        let mut said = match ticks {
            1 => servers.read_patiently().await,
            _ => servers.read().await,
        };
        {
            let world = self.world();
            for (server, reading) in &mut said {
                if nodes::is_looked_at(&world, server) && reading.listing.silence().is_none() {
                    reading.listing = Listing::Awaited;
                }
                if let Some(listed) = reading.listing.listed_mut() {
                    let probe = self.inner.config.web_probe.as_ref();
                    servers.check(server, &world, listed, probe);
                }
            }
        }
        let observation = Observation {
            began,
            now: self.inner.clock.now(),
            servers: said,
            written: std::mem::take(&mut *lock(&self.inner.written)),
            builds,
            scans,
            certs: std::mem::take(&mut *lock(&self.inner.secured)),
        };
        let (
            ops,
            chores,
            deliveries,
            system_chores,
            volume_chores,
            copy_chores,
            aging,
            builds,
            scans,
            tls_jobs,
            writings,
        ) = {
            let mut world = self.world();
            world.tick(observation);
            self.stop_unwanted(&world);
            // Before the ops go out, so a container being stopped is
            // already out of the proxy's table when it is told to stop.
            self.route(&world);
            let mut handed_out = (
                world.take_ops(),
                world.nodes.take_chores(),
                world.insight.take_deliveries(),
                world.system.take_chores(),
                world.volumes.take_chores(),
                world.copies.take_chores(),
                world.storage.take_chores(),
                world.builds.take_jobs(),
                world.scans.take_jobs(),
                world.config.certs.take_jobs(),
                world.nodes.take_writings(),
            );
            // A message is written down before it goes out, so that a
            // restart does not forget it.
            let now = std::mem::take(&mut world.save_now) || !handed_out.2.is_empty();
            let ops = world.take_ops_once_saved();
            let copies = world.volumes.take_once_saved();
            if !ops.is_empty() || !copies.is_empty() {
                if self.keep(world).is_ok() {
                    handed_out.0.extend(ops);
                    handed_out.4.extend(copies);
                } else {
                    let mut world = self.world();
                    world.not_saved(ops);
                    world.volumes.not_saved(copies);
                }
            } else if now || ticks % SAVE_EVERY_TICKS == 0 || !world.unwritten.is_empty() {
                let _ = self.keep(world);
            }
            handed_out
        };
        // Also when nothing else changed: pages tell the time, and how long
        // ago something was, by the clock of the state they were sent.
        self.changed();
        self.hand_out(ops).await;
        self.build(builds).await;
        self.scan(scans).await;
        self.secure(tls_jobs).await;
        self.hand_out_chores(chores).await;
        self.write(writings).await;
        self.send(deliveries).await;
        self.carry_out(system_chores).await;
        let copied = volume_chores.into_iter();
        let copied = copied.map(|chore| chore.perform(self.clone()));
        self.do_each(copied, volumes::settle).await;
        let errands = copy_chores.into_iter().map(copies::Chore::perform);
        self.do_each(errands, copies::settle).await;
        let aging = aging.into_iter().map(storage::aging::Chore::perform);
        self.do_each(aging, storage::aging::settle).await;
    }

    /// Does `work` before returning, or on a task of its own, as
    /// [`Settle`] says. Answers what stops that task.
    async fn run_or_spawn(
        &self,
        work: impl Future<Output = ()> + Send + 'static,
    ) -> Option<AbortHandle> {
        match self.inner.config.settle {
            Settle::Inline => {
                work.await;
                None
            }
            Settle::Background => Some(tokio::spawn(work).abort_handle()),
        }
    }

    /// Carries out the chores of each server one after another, so a survey
    /// asked for after a clean-up sees what the clean-up left.
    async fn hand_out_chores(&self, chores: Vec<(String, Chore)>) {
        let mut each: BTreeMap<String, Vec<Chore>> = BTreeMap::new();
        for (server, chore) in chores {
            each.entry(server).or_default().push(chore);
        }
        for (name, chores) in each {
            let Some(server) = self.inner.servers.get(&name) else {
                continue;
            };
            self.run_or_spawn(async move {
                for chore in chores {
                    let done = match server.reached() {
                        Some((_, runtime)) => chores::perform(&*runtime, chore).await,
                        None => chore.not_done(&not_connected(&name)),
                    };
                    server.chore_ended(done);
                }
            })
            .await;
        }
    }

    /// Writes figures to disk, which nobody waits for on a server.
    async fn write(&self, writings: Vec<Writing>) {
        for writing in writings {
            let inner = Arc::clone(&self.inner);
            self.run_or_spawn(async move {
                let written = writing.perform().await;
                lock(&inner.written).push(written);
            })
            .await;
        }
    }

    /// Sends messages the way ops are carried out: each in the background
    /// on a server, so a slow receiver holds up no other, and one after
    /// another in tests. How each went is saved at once, so that a restart
    /// does not send it again.
    async fn send(&self, deliveries: Vec<Delivery>) {
        for delivery in deliveries {
            let engine = self.clone();
            self.run_or_spawn(async move {
                let notifier = engine.inner.config.notifier.as_deref();
                let done = notify::perform(notifier, delivery).await;
                let mut world = engine.world();
                alerts::take_in(&mut world, &done);
                let _ = engine.keep(world);
                engine.changed();
            })
            .await;
        }
    }

    /// Waits a moment for the answers to messages that are on their way.
    /// Without its answer a message goes out again after the restart.
    async fn hear_answers(&self) {
        let _ = tokio::time::timeout(LAST_ANSWERS, async {
            while self.world().insight.alerts.outbox.waits_for_an_answer() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await;
    }

    /// Carries out the file and network work Havn's own settings asked for
    /// (backups, registry checks), like ops, and hands each outcome back to
    /// the world as it ends.
    async fn carry_out(&self, chores: Vec<system::Chore>) {
        if chores.iter().any(system::Chore::wants_fresh_state)
            && let Err(error) = self.save()
        {
            tracing::error!(%error, "could not save the state before a backup");
        }
        let probe = &self.inner.config.probe;
        let work = chores.into_iter().map(|chore| chore.perform(probe.clone()));
        self.do_each(work, system::settle).await;
    }

    /// Does each of `works` off the lock, and has `take_in` change the world
    /// by what came of it.
    async fn do_each<D: Send + 'static>(
        &self,
        works: impl IntoIterator<Item = impl Future<Output = D> + Send + 'static>,
        take_in: fn(&mut World, D),
    ) {
        for work in works {
            let engine = self.clone();
            self.run_or_spawn(async move {
                let done = work.await;
                engine.settled(|world| take_in(world, done));
            })
            .await;
        }
    }

    /// Stops the build or the scan of every deploy that no longer waits for
    /// one: it was cancelled, took too long, or went with its app.
    fn stop_unwanted(&self, world: &World) {
        lock(&self.inner.under_way).retain(|deploy, work| {
            let wanted = world.builds.is_building(*deploy) || world.scans.is_scanning(*deploy);
            if !wanted {
                work.abort();
            }
            wanted
        });
    }

    /// Remembers what stops the `work` for `deploy`, if it is in the
    /// background.
    fn may_be_stopped(&self, deploy: Option<u32>, work: Option<AbortHandle>) {
        if let (Some(deploy), Some(work)) = (deploy, work) {
            lock(&self.inner.under_way).insert(deploy, work);
        }
    }

    /// Carries out builds and looks at branches like ops. What each learns
    /// is taken in by the next tick, a piece at a time.
    async fn build(&self, jobs: Vec<builds::Job>) {
        for job in jobs {
            let deploy = job.deploy();
            let inner = Arc::clone(&self.inner);
            let build = self
                .run_or_spawn(async move {
                    let sources = builds::Sources {
                        git: inner.config.git.clone(),
                        pushed: inner.config.repositories.clone(),
                    };
                    let servers = |server: &str| inner.servers.runtime(server);
                    job.perform(servers, &sources, |news| {
                        lock(&inner.built).push(news);
                    })
                    .await;
                })
                .await;
            self.may_be_stopped(deploy, build);
        }
    }

    /// Carries out scans of images like builds.
    async fn scan(&self, jobs: Vec<scan::Job>) {
        for job in jobs {
            let deploy = job.deploy();
            let inner = Arc::clone(&self.inner);
            let scan = self
                .run_or_spawn(async move {
                    let tell = |news| lock(&inner.scanned).push(news);
                    let servers = |server: &str| inner.servers.runtime(server);
                    job.perform(servers, tell).await;
                })
                .await;
            self.may_be_stopped(deploy, scan);
        }
    }

    /// Looks names up and asks for certificates like ops. What each job
    /// learns is taken in by the next tick; only a DNS record is saved
    /// before it is put.
    async fn secure(&self, jobs: Vec<tls::Job>) {
        for job in jobs {
            let engine = self.clone();
            self.run_or_spawn(async move {
                let remember = |put: &tls::Put| {
                    let mut world = engine.world();
                    crate::config::remember_dns_record(&mut world, put);
                    engine.keep(world).map_err(|_| {
                        "Havn could not save the DNS record it was about to put, so it put none"
                            .to_owned()
                    })
                };
                let news = job.perform(&engine.inner.config.tls, remember).await;
                lock(&engine.inner.secured).extend(news);
            })
            .await;
        }
    }

    /// Has `take_in` change the world by what came of a chore.
    fn settled(&self, take_in: impl FnOnce(&mut World)) {
        let mut world = self.world();
        take_in(&mut world);
        let placed = world.system.update.placed;
        let _ = self.keep(world);
        self.inner.replaced.send_replace(placed);
        self.changed();
    }

    /// Whoever runs the engine says that everything it serves is open. A new
    /// version of Havn has to stay up from here on to be kept.
    pub fn ready(&self) {
        update::ready(&mut self.world());
        self.changed();
    }

    /// Completes once a newer version of Havn is in place of this one, which
    /// is then to be stopped so that the newer one is started.
    pub async fn replaced(&self) {
        let mut watching = self.inner.replaced.subscribe();
        // It only fails once the engine, which this borrows, is gone.
        let _ = watching.wait_for(|replaced| *replaced).await;
    }

    // Concurrent replicas race only to resolve. Every container of a release,
    // that of its release command too, uses the first digest committed to it,
    // including after a process restart.
    async fn pin(&self, runtime: &dyn ContainerRuntime, op: &mut Op) -> Result<(), String> {
        let container = op.container().to_owned();
        let (app, version, image, auth) = match op {
            Op::Run(spec) => (&spec.app, spec.release, &mut spec.image, &spec.auth),
            Op::RunOnce(spec) => (&spec.app, spec.release, &mut spec.image, &spec.auth),
            _ => return Ok(()),
        };
        // An image built here is named by its commit and is in no registry.
        if builds::is_built(image) || image.contains('@') {
            return Ok(());
        }
        let named = havn_runtime_api::ImageRef::parse(image).map_err(|e| e.to_string())?;
        let pinned = runtime
            .resolve(&named, auth.as_ref())
            .await
            .map_err(|e| e.to_string())?;
        if pinned == named {
            return Ok(());
        }
        let mut world = self.world();
        let removed = || "Release was removed while pulling its image".to_owned();
        if world.data.container(&container).is_none() && !world.work.wants_once(&container) {
            return Err(removed());
        }
        let release = world.release_mut(app, version).ok_or_else(removed)?;
        if release.image == *image {
            release.image = pinned.to_string();
        }
        image.clone_from(&release.image);
        self.keep(world).map_err(|e| e.message)
    }

    /// Has `runtime`, that of the server `server`, carry out `op`.
    async fn perform(
        &self,
        server: &str,
        runtime: &dyn ContainerRuntime,
        mut op: Op,
        grace: Duration,
    ) -> Finished {
        if let Err(why) = self.pin(runtime, &mut op).await {
            return Finished::not_done(&op, why);
        }
        let wanted = |key: &str| self.world().work.wants_once(key);
        let (app, release) = op.release();
        let errand = Errand {
            engine: self,
            server,
            runtime,
            app,
            release,
        };
        ops::perform(runtime, op, grace, &wanted, &errand).await
    }

    async fn hand_out(&self, orders: Vec<Order>) {
        let grace = self.inner.config.stop_grace;
        for Order { server: name, op } in orders {
            // The server as it is now hears how it ended: another may have
            // its name by then.
            let Some(server) = self.inner.servers.get(&name) else {
                continue;
            };
            let engine = self.clone();
            self.run_or_spawn(async move {
                let (number, done) = match server.reached() {
                    Some((number, runtime)) => {
                        (number, engine.perform(&name, &*runtime, op, grace).await)
                    }
                    None => (0, Finished::not_done(&op, not_connected(&name))),
                };
                server.op_ended(number, done);
            })
            .await;
        }
    }

    /// Ticks once a second until `shutdown` completes, then saves.
    pub async fn run(self, shutdown: impl Future<Output = ()>) {
        let mut beat = tokio::time::interval(Duration::from_secs(1));
        beat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        tokio::pin!(shutdown);
        loop {
            tokio::select! {
                () = &mut shutdown => break,
                _ = beat.tick() => self.tick().await,
            }
        }
        self.inner.stopping.store(true, Ordering::SeqCst);
        self.hear_answers().await;
        if let Err(error) = self.save() {
            tracing::error!(%error, "could not save the state on the way out");
        }
        // No tick follows: whoever still waits for a change is answered
        // now, so the requests they hold open do not hold up the exit.
        self.changed();
    }

    /// Whether time no longer passes here: Havn was asked to stop.
    pub(crate) fn is_stopping(&self) -> bool {
        self.inner.stopping.load(Ordering::SeqCst)
    }

    /// Makes `change` to the world now, and says whether it was saved.
    pub(crate) fn change<T>(
        &self,
        change: impl FnOnce(&mut World) -> T,
    ) -> (T, Result<(), Refusal>) {
        let mut world = self.world();
        world.data.now = self.inner.clock.now();
        let changed = change(&mut world);
        self.route(&world);
        let saved = self.keep(world);
        self.changed();
        (changed, saved)
    }

    /// Writes the state and the figures of containers and processes to disk
    /// now.
    pub fn save(&self) -> Result<(), StoreError> {
        with_the_disk(|| {
            let figures = self.world().nodes.history.take_flush();
            if let Some(figures) = figures {
                let failed = figures.perform();
                self.world().nodes.history.write_again(failed);
            }
            let history = self.world().insight.history.take_flush();
            if history.is_some_and(|history| !history.perform()) {
                self.world().insight.history.write_again();
            }
            self.checkpoint()
        })
    }

    /// Saves what was just done to `world`, which is let go first so that
    /// nobody who needs it waits for the disk, and returns once it is
    /// saved. A save that fails is logged here and tried again by later
    /// commands and ticks; a command must tell whoever sent it.
    pub(crate) fn keep(&self, world: MutexGuard<'_, World>) -> Result<(), Refusal> {
        drop(world);
        with_the_disk(|| self.checkpoint()).map_err(|error| {
            tracing::error!(%error, "could not save the state");
            Refusal::new(
                havn_ui_contract::data::Why::Failed,
                "The change was applied in memory but could not be saved. Check the server log for the save error. Do not repeat the command.",
            )
        })
    }

    /// Writes the state to disk, and then to the audit log the entries that
    /// state holds. A crash between the two is recovered by entry id, even
    /// after a partial batch.
    fn checkpoint(&self) -> Result<(), StoreError> {
        let (Some(store), Some(log)) = (&self.inner.store, &self.inner.audit_log) else {
            self.world().unwritten.clear();
            return Ok(());
        };
        // One at a time, and each copies the world when its turn has come:
        // an older state never replaces a newer one, and this one holds
        // everything done before the call.
        let _turn = lock(&self.inner.writing);
        let state = self.world().kept();
        let entries = &state.unwritten;
        let saved = store.save(&state);
        let logged = saved.is_ok() && {
            let result = if state.data.capabilities.audit_pending {
                log.replay(entries)
            } else {
                log.append(entries)
            };
            if let Err(error) = &result {
                tracing::error!(%error, "could not append to the audit log");
            }
            result.is_ok()
        };
        {
            let mut world = self.world();
            if logged {
                // What was done meanwhile is written with its own save.
                world.unwritten.drain(..entries.len());
            }
            // Otherwise kept for the next try rather than lost.
            let backlog = if logged { 0 } else { world.unwritten.len() };
            let capabilities = &mut world.data.capabilities;
            capabilities.save_failed = saved.is_err();
            if saved.is_ok() {
                capabilities.last_saved = Some(self.inner.clock.now());
            }
            capabilities.audit_pending = backlog > 0;
            capabilities.audit_backlog = backlog;
        }
        if logged {
            self.hold_audit(log);
        }
        saved
    }

    /// Keeps in memory the audit entries someone is shown: the newest, and
    /// the older pages a viewer asked for.
    fn hold_audit(&self, log: &AuditLog) {
        let (oldest, missing) = {
            let mut world = self.world();
            let wanted = identity::audit_wanted(&world);
            world.data.audit.truncate(wanted);
            let missing = wanted - world.data.audit.len();
            match world.data.audit.last() {
                // Ids count from 1, so nothing is older than that.
                Some(oldest) if oldest.id > 1 && missing > 0 => (oldest.id, missing),
                _ => return,
            }
        };
        match log.before(oldest, missing) {
            Ok(older) => self.world().data.audit.extend(older),
            Err(error) => tracing::error!(%error, "could not read the audit log"),
        }
    }

    /// The routing table for the reverse proxy, as it changes. Empty while
    /// the engine runs without one.
    pub fn routes(&self) -> watch::Receiver<RoutingTable> {
        self.inner.routes.subscribe()
    }

    /// The certificates the reverse proxy should serve, as they change,
    /// private keys in clear. Empty while the engine runs without a proxy.
    pub fn certificates(&self) -> watch::Receiver<Vec<Certificate>> {
        self.inner.certificates.subscribe()
    }

    /// Hands the proxy a new table and new certificates if the world now
    /// calls for them.
    fn route(&self, world: &World) {
        if !self.inner.config.proxy {
            return;
        }
        publish(&self.inner.routes, routes::routing_table(world));
        publish(&self.inner.certificates, crate::config::certificates(world));
    }

    pub(crate) fn changed(&self) {
        self.inner.revision.send_modify(|revision| *revision += 1);
    }
}

/// Recover the recent window and continue numbering from the last entry.
/// With an outbox, the state already contains all entries up to next_audit.
/// Keep serving that checkpoint if the log is still unavailable on restart.
fn load_audit(world: &mut World, log: &AuditLog) -> Result<(), StoreError> {
    let (newest, total) = match log.newest(AUDIT_SHOWN) {
        Ok(window) => window,
        Err(error) if !world.unwritten.is_empty() => {
            world.data.capabilities.audit_pending = true;
            world.data.capabilities.audit_backlog = world.unwritten.len();
            tracing::error!(%error, "audit log unavailable, retrying from saved state");
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    if total == 0 && !world.data.audit.is_empty() {
        // Legacy state or a missing log. Include the retained history too.
        world.unwritten = world.data.audit.iter().rev().cloned().collect();
    }
    if !world.unwritten.is_empty() {
        // The first tick checkpoints before replay, including in case an
        // earlier append wrote a prefix but failed to sync it.
        world.data.capabilities.audit_pending = true;
        world.data.capabilities.audit_backlog = world.unwritten.len();
        if total < world.next_audit {
            return Ok(());
        }
    }
    world.data.audit = newest;
    world.next_audit = total + 1;
    Ok(())
}

/// Sends `value` to the watchers of `sender` if it differs from what they
/// have.
fn publish<T: PartialEq>(sender: &watch::Sender<T>, value: T) {
    sender.send_if_modified(|current| {
        let changed = *current != value;
        if changed {
            *current = value;
        }
        changed
    });
}

/// Runs `work`, which waits for the disk. On a server the other tasks of
/// this thread move to another one meanwhile; in a runtime with a single
/// thread there is none to move to.
fn with_the_disk<T>(work: impl FnOnce() -> T) -> T {
    use tokio::runtime::{Handle, RuntimeFlavor};
    match Handle::try_current().map(|handle| handle.runtime_flavor()) {
        Ok(RuntimeFlavor::MultiThread) => tokio::task::block_in_place(work),
        _ => work(),
    }
}

/// Locks what passes between the world and the tasks around it. Each of
/// these is only pushed to, taken from or replaced, so a poisoned lock still
/// holds consistent data. The world itself is different: [`Engine::world`].
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use havn_ui_contract::data::apps;

    use super::*;

    // One worker, so a task that blocks it would hold up every other.
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn a_slow_disk_keeps_only_the_command_waiting_that_is_being_saved() {
        let dir = std::env::temp_dir().join(format!("havn-slow-disk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut config = Config::new("local");
        config.data_dir = Some(dir.clone());
        config.settle = Settle::Inline;
        let runtime = Arc::new(havn_runtime_mock::MockRuntime::default());
        let engine = Engine::start(runtime, Arc::new(SystemClock), config)
            .await
            .unwrap();
        let on_disk = || {
            let state = std::fs::read_to_string(dir.join("state.json")).unwrap();
            state.contains(r#""name":"shop""#)
        };

        // Somebody else's save is still being written.
        let disk = lock(&engine.inner.writing);
        let command = tokio::spawn({
            let engine = engine.clone();
            let command = apps::Cmd::Create {
                name: "shop".into(),
            };
            async move { engine.execute(&Actor::havn(), command.into()) }
        });
        let (answered, answer) = std::sync::mpsc::channel();
        tokio::spawn({
            let engine = engine.clone();
            async move {
                while engine.view(&Actor::havn()).1.apps.is_empty() {
                    tokio::task::yield_now().await;
                }
                let _ = answered.send(());
            }
        });
        // A blocked worker would stop the runtime's own timers as well.
        answer
            .recv_timeout(Duration::from_secs(10))
            .expect("a page is answered while the disk works");
        assert!(!command.is_finished(), "answered before it was saved");
        assert!(!on_disk());

        drop(disk);
        command.await.unwrap().unwrap();
        assert!(on_disk());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

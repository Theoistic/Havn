//! Havn with several servers, each a mock runtime of its own. Time is made up
//! and passes as it does in `havn server`: what is asked of a server is done
//! beside the ticks.

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use havn_engine::observe::CONTAINER_LABEL;
use havn_engine::{Access, Clock, Config, Engine, Host, Joining, Lookout, Peer, Settle, Way};
use havn_runtime_api::ContainerRuntime;
use havn_runtime_mock::MockRuntime;
use havn_types::{ContainerId, Timestamp};
use havn_ui_contract::data::cluster::{Container, ContainerState, NodeState};
use havn_ui_contract::data::deploys::{Deploy, Setup, Source};
use havn_ui_contract::data::nodes::Cmd;
use havn_ui_contract::data::{Command, Outcome, Snapshot, apps, databases, deploys};

use super::{FakeGit, Unreadable, admin, fresh_dir};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub struct Watch(AtomicI64);

impl Watch {
    pub fn advance(&self, seconds: i64) {
        self.0.fetch_add(seconds * 1_000, Ordering::SeqCst);
    }
}

impl Clock for Watch {
    fn now(&self) -> Timestamp {
        Timestamp::from_millis(self.0.load(Ordering::SeqCst))
    }
}

/// What a server publishes at a port is reached here at the next one.
#[derive(Default)]
pub struct NextDoor {
    pub is_closed: AtomicBool,
    /// The ports somebody wanted to reach.
    pub asked: Mutex<BTreeSet<u16>>,
}

impl Way for NextDoor {
    fn to(&self, there: SocketAddr) -> Option<SocketAddr> {
        self.asked.lock().unwrap().insert(there.port());
        Some(SocketAddr::new(there.ip(), there.port() + 1))
    }

    fn close(&self) {
        self.is_closed.store(true, Ordering::SeqCst);
    }
}

/// The way to a server whose containers `runtime` runs.
pub fn access(runtime: &(impl ContainerRuntime + Clone + 'static)) -> (Access, Arc<NextDoor>) {
    let way = Arc::new(NextDoor::default());
    let access = Access {
        runtime: Arc::new(runtime.clone()),
        host: Arc::new(Lookout::new(&Host::new(Unreadable))),
        way: way.clone(),
    };
    (access, way)
}

pub fn joining(token: &str, name: &str) -> Joining {
    Joining {
        token: token.to_owned(),
        name: name.to_owned(),
        version: VERSION.to_owned(),
        windows: false,
    }
}

/// Havn on a server called local.
pub struct Havn {
    pub engine: Engine,
    pub clock: Arc<Watch>,
    pub dir: PathBuf,
    pub own: MockRuntime,
    /// The repository the shop is built from.
    pub git: Arc<FakeGit>,
    /// The servers that joined last under each name.
    peers: Mutex<BTreeMap<String, Peer>>,
}

impl Havn {
    pub async fn start(test: &str) -> Self {
        let clock = Arc::new(Watch(AtomicI64::new(1_797_695_880_000)));
        Self::open(&fresh_dir(test), clock, MockRuntime::default(), "local").await
    }

    pub async fn open(dir: &Path, clock: Arc<Watch>, own: MockRuntime, name: &str) -> Self {
        let mut config = Config::new(name);
        config.data_dir = Some(dir.to_owned());
        config.stop_grace = Duration::ZERO;
        config.settle = Settle::Background;
        config.host = Host::new(Unreadable);
        config.proxy = true;
        let git = FakeGit::at("4f2c1a9e0b7d4c3a2f1e0d9c8b7a6f5e4d3c2b1a");
        config.git = Some(git.clone());
        let engine = Engine::start(Arc::new(own.clone()), clock.clone(), config);
        Self {
            engine: engine.await.unwrap(),
            clock,
            dir: dir.to_owned(),
            own,
            git,
            peers: Mutex::default(),
        }
    }

    /// Havn stops and starts again, called `name`. The containers go on, and
    /// no other server has connected yet.
    pub async fn restart_as(self, name: &str) -> Self {
        self.engine.save().unwrap();
        self.start_again(name).await
    }

    /// Restarts it with a state that somebody has made `change` to.
    pub async fn restart_with(self, change: impl FnOnce(&mut serde_json::Value)) -> Self {
        self.engine.save().unwrap();
        let path = self.dir.join("state.json");
        let mut state = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        change(&mut state);
        std::fs::write(&path, state.to_string()).unwrap();
        self.start_again("local").await
    }

    async fn start_again(self, name: &str) -> Self {
        let Self {
            dir,
            clock,
            own,
            peers,
            ..
        } = self;
        Self {
            peers,
            ..Self::open(&dir, clock, own, name).await
        }
    }

    pub async fn restart(self) -> Self {
        self.restart_as("local").await
    }

    pub async fn pass(&self, seconds: u32) {
        for _ in 0..seconds {
            tokio::time::sleep(Duration::from_secs(1)).await;
            self.clock.advance(1);
            self.engine.tick().await;
        }
    }

    pub fn try_run(&self, command: impl Into<Command>) -> Outcome {
        self.engine.execute(&admin(), command.into())
    }

    pub fn run(&self, command: impl Into<Command>) -> Option<String> {
        self.try_run(command).unwrap().value
    }

    pub fn data(&self) -> Snapshot {
        self.engine.view(&admin()).1
    }

    pub fn token(&self) -> String {
        self.run(Cmd::NewJoinToken);
        self.data().nodes.join.unwrap().token
    }

    /// A server called `name` joins, and is not connected yet.
    pub fn admit(&self, name: &str) -> Peer {
        let joining = joining(&self.token(), name);
        let credential = self.engine.join(joining, "192.0.2.7").unwrap();
        let peer = self.engine.recognise(&credential, VERSION);
        let peer = peer.unwrap().unwrap();
        let mut peers = self.peers.lock().unwrap();
        peers.insert(name.to_owned(), peer.clone());
        peer
    }

    pub fn peer(&self, name: &str) -> Peer {
        self.peers.lock().unwrap()[name].clone()
    }

    /// The server that joined as `name` is reached: `runtime` runs its
    /// containers.
    pub fn connect(&self, name: &str, runtime: &(impl ContainerRuntime + Clone + 'static)) -> u64 {
        let access = access(runtime).0;
        let number = self.engine.server_connected(&self.peer(name), access);
        number.unwrap()
    }

    pub fn disconnect(&self, name: &str, number: u64, why: &str) {
        let peer = self.peer(name);
        self.engine.server_disconnected(&peer, number, why);
    }

    /// A server called `name` joins and connects, with nothing on it yet.
    pub async fn join(&self, name: &str) -> (MockRuntime, u64) {
        self.admit(name);
        let mock = MockRuntime::default();
        let number = self.connect(name, &mock);
        self.pass(2).await;
        assert_eq!(self.state(name), NodeState::Ready);
        (mock, number)
    }

    pub fn state(&self, server: &str) -> NodeState {
        self.data().node(server).unwrap().state
    }

    pub fn is_reporting(&self, server: &str) -> bool {
        self.state(server).is_reporting()
    }

    /// The app shop with `replicas` web containers, on servers with room.
    pub async fn shop(&self, replicas: u32) {
        self.run(apps::Cmd::Create {
            name: "shop".into(),
        });
        self.deploy("ghcr.io/acme/shop:1.0");
        self.pass(10).await;
        self.scale(replicas).await;
    }

    pub fn deploy(&self, image: &str) {
        self.start_deploy(format!("image {image}"));
    }

    fn start_deploy(&self, source: String) {
        self.run(deploys::Cmd::Start {
            app: "shop".into(),
            source,
            anyway: false,
        });
    }

    /// Has the newest commit of the shop built and deployed.
    pub fn build(&self) {
        let setup = Setup {
            source: Source::Repository,
            repository: "https://github.com/acme/shop".into(),
            ..Setup::new("shop")
        };
        let source = setup.source_line();
        self.run(deploys::Cmd::Configure { setup });
        self.start_deploy(source);
    }

    /// The deploy of the shop that was asked for last.
    pub fn newest_deploy(&self) -> Deploy {
        let deploys = self.data().deploys.into_iter();
        let of_shop = deploys.filter(|deploy| deploy.app == "shop");
        of_shop.max_by_key(|deploy| deploy.id).unwrap()
    }

    /// What its log says.
    pub fn deploy_log(&self) -> Vec<String> {
        let log = self.newest_deploy().log.into_iter();
        log.map(|line| line.text).collect()
    }

    pub async fn scale(&self, replicas: u32) {
        self.run(apps::Cmd::Scale {
            app: "shop".into(),
            process: "web".into(),
            replicas,
        });
        self.pass(10).await;
    }

    pub fn containers(&self, server: &str) -> Vec<Container> {
        let containers = self.data().cluster.containers.into_iter();
        containers.filter(|c| c.node == server).collect()
    }

    /// The last lines written down about `server`, newest first.
    pub fn log(&self, server: &str) -> Vec<String> {
        let data = self.data();
        let log = &data.nodes.detail(server).unwrap().log;
        log.iter().map(|line| line.text.clone()).collect()
    }

    /// A PostgreSQL database called `name` on `server`, linked to the shop.
    pub async fn database(&self, name: &str, server: &str) {
        let kind = databases::Kind::Postgres;
        self.run(databases::Cmd::Create {
            name: name.into(),
            kind,
            version: kind.versions()[0].to_owned(),
            node: server.into(),
            memory_mib: 512,
            disk_gib: 5,
            nightly: false,
            link: "shop".into(),
        });
        self.pass(30).await;
    }

    /// How the containers on `server` are, each state once.
    pub fn states(&self, server: &str) -> Vec<ContainerState> {
        let mut states: Vec<ContainerState> = Vec::new();
        for container in self.containers(server) {
            if !states.contains(&container.state) {
                states.push(container.state);
            }
        }
        states
    }

    /// Where the proxy would send visitors of the shop.
    pub fn upstreams(&self) -> Vec<SocketAddr> {
        let table = self.engine.routes().borrow().clone();
        let apps = table.apps.iter();
        let upstreams = apps.flat_map(|app| &app.upstreams);
        upstreams.map(|upstream| upstream.address).collect()
    }

    /// Everything Havn wrote to its folder.
    pub fn on_disk(&self) -> String {
        self.engine.save().unwrap();
        let files = ["state.json", "audit.jsonl"].map(|name| self.dir.join(name));
        let read = files.map(|file| std::fs::read_to_string(file).unwrap());
        read.concat()
    }
}

/// The containers of apps that `mock` has, by Havn's name for each.
pub fn there(mock: &MockRuntime, containers: &[Container]) -> BTreeMap<String, ContainerId> {
    let containers = containers.iter().filter_map(|container| {
        let ids = mock.labelled(CONTAINER_LABEL, &container.id);
        assert!(ids.len() < 2, "{} is there twice", container.id);
        Some((container.id.clone(), ids.into_iter().next()?))
    });
    containers.collect()
}

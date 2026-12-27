//! The servers containers run on, and how the engine reaches each.
//!
//! The one Havn runs on is always there. One that joined is there while it
//! is connected, and whoever runs the engine says when that is, with
//! [`Engine::server_linked`](crate::Engine::server_linked),
//! [`Engine::server_connected`](crate::Engine::server_connected) and
//! [`Engine::server_disconnected`](crate::Engine::server_disconnected). A
//! server's runtime is looked up here and nowhere else: everything the engine
//! wants done names the server it is for.
//!
//! A server is more than its name: one that was removed and another that
//! joined under that name since are told apart ([`Peer`]), and nothing of the
//! first is ever used for the second.
//!
//! Each server is read by itself and has its own limit in time, so one that
//! is slow or never answers holds up no other. A tick takes what has been
//! said; what a server is still busy saying is taken in by a later one.

mod connection;

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use futures_util::future::join_all;
use havn_runtime_api::ContainerRuntime;
use havn_types::ContainerId;
use tokio::time::Instant;

use self::connection::Connection;
use crate::chores;
use crate::engine::{Settle, Usage, lock};
use crate::host::HostSource;
use crate::observe::{Listed, Listing, Reading};
use crate::ops::Finished;
use crate::own::Own;
use crate::probe::WebProbe;
use crate::readiness::Checks;
use crate::world::World;

/// What reaches a server that is connected.
#[derive(Clone)]
pub struct Access {
    pub runtime: Arc<dyn ContainerRuntime>,
    /// What its operating system says.
    pub host: Arc<dyn HostSource>,
    pub way: Arc<dyn Way>,
}

/// The way from this computer to what the containers of a server publish.
pub trait Way: Send + Sync {
    /// Where here to reach what is published at `there` on the server.
    /// `None` while it cannot be reached.
    fn to(&self, there: SocketAddr) -> Option<SocketAddr>;
    /// The server is no longer one of Havn's: its connection ends now, if it
    /// has one, and nothing is kept for it.
    fn close(&self);
}

/// The way to what is published on this very computer.
pub struct Here;

impl Way for Here {
    fn to(&self, there: SocketAddr) -> Option<SocketAddr> {
        Some(there)
    }

    fn close(&self) {}
}

/// A server whose agent showed its credential, as
/// [`Engine::recognise`](crate::Engine::recognise) found it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Peer {
    name: String,
    /// Which joining it is from: another server may get the name of one that
    /// was removed.
    joining: String,
}

impl Peer {
    pub(crate) fn new(name: &str, joining: &str) -> Self {
        Self {
            name: name.to_owned(),
            joining: joining.to_owned(),
        }
    }

    /// The server Havn runs on, which never joined.
    pub(crate) fn own(name: &str) -> Self {
        Self::new(name, "")
    }

    /// What Havn calls it.
    pub fn name(&self) -> &str {
        &self.name
    }
}

/// Within this a server says what runs on it, or counts as silent.
const ANSWERS_WITHIN: Duration = Duration::from_secs(10);
/// How long a tick waits for a server it has just asked. The answer of one
/// that needs longer is taken in by a later tick.
const TICK_WAITS: Duration = Duration::from_millis(500);
/// Why nothing is known of a server, as the end of a sentence.
const NOT_YET_CONNECTED: &str = "it has not connected since Havn started";

/// How long a tick waits for what it asks of each server.
#[derive(Clone, Copy)]
struct Patience {
    containers: Duration,
    /// Reading a host can take a while, and nothing waits for it: what was
    /// asked for by one tick is taken in by the next.
    host: Duration,
}

impl From<Settle> for Patience {
    fn from(settle: Settle) -> Self {
        match settle {
            Settle::Background => Self {
                containers: TICK_WAITS,
                host: Duration::ZERO,
            },
            Settle::Inline => Self {
                containers: ANSWERS_WITHIN,
                host: ANSWERS_WITHIN,
            },
        }
    }
}

/// Every server containers run on.
pub(crate) struct Servers {
    /// Marks all Havn makes on any of them.
    installation: String,
    patience: Patience,
    all: Mutex<Known>,
}

#[derive(Default)]
struct Known {
    servers: BTreeMap<String, Arc<Server>>,
    /// Counts the connections made, to tell an old one from a newer.
    connections: u64,
}

impl Known {
    /// The server `peer`. Another one that has its name is let go.
    fn server(&mut self, peer: &Peer) -> Arc<Server> {
        let new = || Arc::new(Server::new(&peer.joining));
        let server = self.servers.entry(peer.name.clone()).or_insert_with(new);
        if server.joining != peer.joining {
            server.let_go();
            *server = new();
        }
        Arc::clone(server)
    }
}

impl Servers {
    pub fn new(installation: String, settle: Settle) -> Self {
        Self {
            installation,
            patience: settle.into(),
            all: Mutex::default(),
        }
    }

    /// The agent of `peer` is there, at the other end of `way`. Whether its
    /// container engine can be driven is not known yet.
    pub fn link(&self, peer: &Peer, way: Arc<dyn Way>) {
        let server = lock(&self.all).server(peer);
        *lock(&server.way) = Some(way);
    }

    /// `peer` is reached through `access` from now on. The number tells this
    /// connection from the others.
    pub fn connect(&self, peer: &Peer, access: Access) -> u64 {
        let access = Access {
            runtime: Arc::new(Own {
                runtime: access.runtime,
                installation: self.installation.clone(),
            }),
            ..access
        };
        let mut all = lock(&self.all);
        all.connections += 1;
        let number = all.connections;
        let server = all.server(peer);
        *lock(&server.way) = Some(Arc::clone(&access.way));
        *lock(&server.connection) = Some(Arc::new(Connection::new(number, access)));
        lock(&server.last).is_mute = false;
        number
    }

    /// The connection `number` of `peer` is gone, for `why`, unless a newer
    /// one has taken its place.
    pub fn disconnect(&self, peer: &Peer, number: u64, why: &str) {
        let Some(server) = self.of(peer) else {
            return;
        };
        let mut connection = lock(&server.connection);
        if connection.as_ref().is_some_and(|now| now.number == number) {
            *connection = None;
            why.clone_into(&mut lock(&server.away));
        }
    }

    /// `peer` is not connected, for `why`, unless it is.
    pub fn stays_away(&self, peer: &Peer, why: &str) {
        if let Some(server) = self.of(peer) {
            why.clone_into(&mut lock(&server.away));
        }
    }

    /// The servers there are now. Any other is let go.
    pub fn are(&self, peers: &[Peer]) {
        let mut all = lock(&self.all);
        all.servers.retain(|name, server| {
            let stays = peers.iter().any(|peer| peer.name == *name);
            if !stays {
                server.let_go();
            }
            stays
        });
        for peer in peers {
            all.server(peer);
        }
    }

    pub fn get(&self, server: &str) -> Option<Arc<Server>> {
        lock(&self.all).servers.get(server).cloned()
    }

    /// `peer`, unless it was let go.
    fn of(&self, peer: &Peer) -> Option<Arc<Server>> {
        let server = self.get(&peer.name);
        server.filter(|server| server.joining == peer.joining)
    }

    /// The runtime of `server`, or why nothing can be asked of it.
    pub fn runtime(&self, server: &str) -> Result<Arc<dyn ContainerRuntime>, String> {
        let found = self.get(server).and_then(|server| server.reached());
        let (_, runtime) = found.ok_or_else(|| not_connected(server))?;
        Ok(runtime)
    }

    pub fn record_usage(&self, server: &str, container: ContainerId, usage: Usage) {
        let Some(server) = self.get(server) else {
            return;
        };
        let mut all = lock(&server.usage);
        let entry = all.entry(container).or_default();
        if usage.cores.is_some() {
            entry.cores = usage.cores;
        }
        if usage.memory.is_some() {
            entry.memory = usage.memory;
        }
    }

    /// Asks every server what there is to say, all at once.
    pub async fn read(&self) -> BTreeMap<String, Reading> {
        self.read_within(self.patience).await
    }

    /// [`Servers::read`], waiting as long as a server may take to say what
    /// runs there.
    pub async fn read_patiently(&self) -> BTreeMap<String, Reading> {
        let patience = Patience {
            containers: ANSWERS_WITHIN,
            ..self.patience
        };
        self.read_within(patience).await
    }

    async fn read_within(&self, patience: Patience) -> BTreeMap<String, Reading> {
        let all = lock(&self.all).servers.clone();
        let readings = all.into_iter().map(async |(name, server)| {
            let reading = server.read(&name, patience).await;
            (name, reading)
        });
        join_all(readings).await.into_iter().collect()
    }

    /// Says in `listed` where here to reach the containers of `server` that
    /// serve visitors, and with `probe` what came of their health checks,
    /// which it takes further. A server may publish what it likes: there is a
    /// way only to what Havn has on record there.
    pub fn check(
        &self,
        server: &str,
        world: &World,
        listed: &mut Listed,
        probe: Option<&Arc<dyn WebProbe>>,
    ) {
        let Some(known) = self.get(server) else {
            return;
        };
        let way = lock(&known.way).clone();
        for (id, seen) in &mut listed.containers {
            let container = world.data.container(id).filter(|c| c.node == server);
            let serves = container.is_some_and(|container| {
                let app = world.data.app(&container.app);
                app.is_some_and(|app| app.serves(&container.process))
            });
            let there = seen.endpoint.filter(|_| serves);
            seen.endpoint = there.and_then(|there| way.as_ref()?.to(there));
        }
        if let Some(probe) = probe {
            lock(&known.checks).refresh(world, listed, probe);
        }
    }
}

/// Why nothing can be asked of `server`.
pub(crate) fn not_connected(server: &str) -> String {
    format!("{server} is not connected to Havn")
}

/// One server. It outlives its connections, so that what was asked over one
/// is accounted for after the next.
#[derive(Default)]
pub(crate) struct Server {
    joining: String,
    connection: Mutex<Option<Arc<Connection>>>,
    /// Why there is no connection.
    away: Mutex<String>,
    /// The way of the newest link, which may have ended.
    way: Mutex<Option<Arc<dyn Way>>>,
    /// Ops that ended, in that order, and the number of the connection each
    /// went out on.
    finished: Mutex<Vec<(u64, Finished)>>,
    /// Chores that ended since the last tick.
    chores: Mutex<Vec<chores::Done>>,
    /// Load figures that arrived since the last tick.
    usage: Mutex<BTreeMap<ContainerId, Usage>>,
    checks: Mutex<Checks>,
    last: Mutex<Last>,
}

/// What a server said last of its containers.
#[derive(Default)]
struct Last {
    listed: Listed,
    /// It is connected, and has not answered since.
    is_mute: bool,
}

impl Server {
    fn new(joining: &str) -> Self {
        Self {
            joining: joining.to_owned(),
            away: Mutex::new(NOT_YET_CONNECTED.to_owned()),
            ..Self::default()
        }
    }

    /// It is no longer one of Havn's.
    fn let_go(&self) {
        *lock(&self.connection) = None;
        if let Some(way) = lock(&self.way).take() {
            way.close();
        }
    }

    /// Its runtime and the number of the connection that leads there, while
    /// it is connected.
    pub fn reached(&self) -> Option<(u64, Arc<dyn ContainerRuntime>)> {
        let connection = lock(&self.connection);
        let connection = connection.as_ref()?;
        let runtime = Arc::clone(&connection.access.runtime);
        Some((connection.number, runtime))
    }

    /// An op that went out on the connection `number` ended.
    pub fn op_ended(&self, number: u64, done: Finished) {
        lock(&self.finished).push((number, done));
    }

    pub fn chore_ended(&self, done: chores::Done) {
        lock(&self.chores).push(done);
    }

    async fn read(&self, name: &str, patience: Patience) -> Reading {
        // Taken, not copied: a figure goes into a history once, so a sampler
        // that falls behind leaves a gap rather than repeats.
        let mut reading = Reading {
            usage: std::mem::take(&mut lock(&self.usage)),
            chores: std::mem::take(&mut lock(&self.chores)),
            ..Reading::default()
        };
        let connection = lock(&self.connection).clone();
        let Some(connection) = connection else {
            let finished = std::mem::take(&mut *lock(&self.finished));
            reading.finished = finished.into_iter().map(|(_, done)| done).collect();
            reading.listing = Listing::Silent(lock(&self.away).clone());
            return reading;
        };
        reading.connection = Some(connection.number);
        reading.caps = connection.access.runtime.caps();
        let began = Instant::now();
        let ended = lock(&self.finished).len();
        let (listed, host, report) = tokio::join!(
            connection.list(ended, patience.containers),
            connection.describe(patience.containers),
            connection.report(patience.host)
        );
        reading.host = host;
        reading.report = report;
        let Some((ended, listed)) = listed else {
            let last = self.last();
            if last.is_mute {
                reading.listing = Listing::Mute(last.listed.clone());
            }
            return reading;
        };
        for (number, done) in lock(&self.finished).drain(..ended) {
            // What went wrong on a connection that is gone went wrong with it.
            if done.failure.is_some() && number != connection.number {
                reading.cut_off.push(done.container);
            } else {
                reading.finished.push(done);
            }
        }
        reading.listing = match listed {
            Ok(listed) => {
                let left = patience.containers.saturating_sub(began.elapsed());
                reading.heard = connection.collect(&listed, left).await;
                *self.last() = Last {
                    listed: listed.clone(),
                    is_mute: false,
                };
                Listing::Said(listed)
            }
            Err(error) => {
                tracing::warn!(server = name, %error, "the container engine did not answer");
                let mut last = self.last();
                last.is_mute = true;
                Listing::Mute(last.listed.clone())
            }
        };
        reading
    }

    fn last(&self) -> MutexGuard<'_, Last> {
        lock(&self.last)
    }
}

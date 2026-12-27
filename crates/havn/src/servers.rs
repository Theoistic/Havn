//! The servers that joined, on Havn's side: the connection the agent of each
//! keeps open, made into what the engine reaches that server through.

use std::collections::BTreeMap;
use std::io;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use havn_api::{Connection, Links};
use havn_engine::{Access, Engine, HostReport, HostSource, Peer, Way};
use havn_link::{Current, Ended, Link, Stream, Ways};
use havn_runtime_api::ContainerRuntime;
use tokio::sync::OnceCell;
use tokio_util::sync::CancellationToken;

use crate::{runtimes, usage};

/// How long until a container engine that did not answer is asked again.
const ASK_AGAIN: Duration = Duration::from_secs(5);

/// Every server whose agent has connected since Havn started.
#[derive(Clone)]
pub struct Servers {
    engine: Engine,
    /// The kind of container engine they have, which is that of this server.
    runtime: String,
    reached: Reached,
    shutdown: CancellationToken,
}

/// By which server it is, not by its name alone: what is kept of one is never
/// used for another that got its name.
type Reached = Arc<Mutex<BTreeMap<Peer, Arc<Server>>>>;

/// What stays of a server from one connection of its agent to the next.
struct Server {
    link: Current,
    ways: Ways,
    /// Made once its container engine has answered.
    runtime: OnceCell<Arc<dyn ContainerRuntime>>,
}

impl Server {
    fn new() -> Self {
        let link = Current::default();
        Self {
            ways: Ways::new(link.clone()),
            link,
            runtime: OnceCell::new(),
        }
    }

    /// A new connection to its container engine.
    fn dial(&self) -> impl Fn() -> DialFuture + Send + Sync + 'static {
        let current = self.link.clone();
        move || {
            let link = current.link();
            Box::pin(async move { link?.engine().await })
        }
    }
}

type DialFuture = futures_util::future::BoxFuture<'static, io::Result<Stream>>;

fn lock(reached: &Reached) -> MutexGuard<'_, BTreeMap<Peer, Arc<Server>>> {
    reached.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Servers {
    /// `runtime` names the backend; every link is closed at `shutdown`.
    pub fn new(engine: Engine, runtime: String, shutdown: CancellationToken) -> Self {
        Self {
            engine,
            runtime,
            reached: Reached::default(),
            shutdown,
        }
    }

    /// Has the engine drive the server `peer` over `link`, to which `way`
    /// belongs, for as long as that lasts.
    async fn attend(self, peer: Peer, way: Arc<OverLink>, link: Link) {
        let runtime = tokio::select! {
            runtime = self.runtime(&peer, &way.server) => runtime,
            ended = link.closed() => {
                self.engine.server_unreachable(&peer, &in_words(&ended));
                return;
            }
            () = self.shutdown.cancelled() => return,
        };
        let access = Access {
            runtime: Arc::clone(&runtime),
            host: Arc::new(Asked(link.clone())),
            way,
        };
        let Some(number) = self.engine.server_connected(&peer, access) else {
            return;
        };
        let name = peer.name();
        tracing::info!(server = name, "connected");
        let connected = self.shutdown.child_token();
        // They end by themselves when the connection does.
        let _measuring = usage::measure(&self.engine, name, &runtime, &connected);
        let ended = tokio::select! {
            ended = link.closed() => ended,
            () = self.shutdown.cancelled() => return,
        };
        connected.cancel();
        let why = in_words(&ended);
        tracing::warn!(server = name, "no longer connected: {why}");
        self.engine.server_disconnected(&peer, number, &why);
    }

    /// The runtime of the server `peer`, which is asked for until its
    /// container engine answers.
    async fn runtime(&self, peer: &Peer, server: &Server) -> Arc<dyn ContainerRuntime> {
        loop {
            let made = server
                .runtime
                .get_or_try_init(|| runtimes::over(&self.runtime, server.dial()));
            let error = match made.await {
                Ok(runtime) => return Arc::clone(runtime),
                Err(error) => error,
            };
            tracing::warn!(server = peer.name(), %error, "its container engine does not answer");
            self.engine
                .server_unreachable(peer, "its container engine does not answer");
            tokio::time::sleep(ASK_AGAIN).await;
        }
    }
}

impl Links for Servers {
    fn take(&self, peer: Peer, connection: Connection) {
        self.linked(peer, Link::new(connection));
    }
}

impl Servers {
    /// The agent of `peer` is at the other end of `link`.
    fn linked(&self, peer: Peer, link: Link) {
        let server = {
            let mut reached = lock(&self.reached);
            let server = reached.entry(peer.clone());
            Arc::clone(server.or_insert_with(|| Arc::new(Server::new())))
        };
        server.link.replace(link.clone());
        let way = Arc::new(OverLink {
            peer: peer.clone(),
            server,
            reached: Arc::clone(&self.reached),
        });
        // From here on the engine closes it when the server is taken out,
        // also when its container engine never answers.
        if self.engine.server_linked(&peer, way.clone()) {
            tokio::spawn(self.clone().attend(peer, way, link));
        }
    }
}

/// Why a server is not connected, as the end of a sentence.
fn in_words(ended: &Ended) -> String {
    match ended {
        Ended::Here => "Havn closed the connection to it".to_owned(),
        Ended::There => "its agent closed the connection".to_owned(),
        Ended::Silent => format!(
            "nothing was heard from it for {} seconds",
            havn_link::SILENCE.as_secs()
        ),
        Ended::Failed(why) => format!("the connection to it failed: {why}"),
    }
}

/// The way to what a server publishes on its own loopback address.
struct OverLink {
    peer: Peer,
    server: Arc<Server>,
    reached: Reached,
}

impl Way for OverLink {
    fn to(&self, there: SocketAddr) -> Option<SocketAddr> {
        let way = self.server.ways.to(there.port());
        way.inspect_err(|error| {
            tracing::warn!(server = self.peer.name(), %there, %error, "no way to a container");
        })
        .ok()
    }

    fn close(&self) {
        lock(&self.reached).remove(&self.peer);
        if let Ok(link) = self.server.link.link() {
            link.close();
        }
    }
}

/// The operating system of a server, asked over its link.
struct Asked(Link);

#[async_trait]
impl HostSource for Asked {
    async fn report(&self) -> HostReport {
        // One that says nothing for a while is found out by the link itself.
        let Ok(said) = self.0.host().await else {
            return HostReport::default();
        };
        let read = serde_json::from_slice(&said).unwrap_or_else(|error| {
            tracing::warn!(%error, "a server said something about itself that Havn cannot read");
            HostReport::default()
        });
        // Its agent cuts it too, if it is what it should be.
        read.cut()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use havn_engine::{Actor, Config, HostLoad, Joining, Settle, SystemClock};
    use havn_link::{Io, Targets, serve};
    use havn_runtime_mock::MockRuntime;
    use havn_types::ByteSize;
    use havn_ui_contract::data::nodes::Cmd;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, duplex};
    use tokio::net::{TcpListener, TcpStream};

    use super::*;

    /// A server that says nothing but its ports.
    struct Quiet;

    #[async_trait]
    impl Targets for Quiet {
        async fn engine(&self) -> io::Result<Box<dyn Io>> {
            Err(io::ErrorKind::Unsupported.into())
        }

        async fn host(&self) -> io::Result<Vec<u8>> {
            Ok(b"not json".to_vec())
        }
    }

    /// A server that says it has a hundred thousand cores.
    struct Boasts;

    #[async_trait]
    impl Targets for Boasts {
        async fn engine(&self) -> io::Result<Box<dyn Io>> {
            Err(io::ErrorKind::Unsupported.into())
        }

        async fn host(&self) -> io::Result<Vec<u8>> {
            let load = HostLoad {
                cores: vec![0.5; 100_000],
                memory_total: ByteSize::gib(1),
                memory_used: ByteSize::gib(1),
            };
            let report = HostReport {
                load: Some(load),
                survey: None,
                room: None,
            };
            Ok(serde_json::to_vec(&report)?)
        }
    }

    fn linked() -> Link {
        linked_to(Quiet)
    }

    fn linked_to(server: impl Targets) -> Link {
        let (here, there) = duplex(64 * 1024);
        tokio::spawn(serve(there, Arc::new(server)));
        Link::new(here)
    }

    async fn engine() -> Engine {
        let mut config = Config::new("ams-1");
        config.settle = Settle::Inline;
        let runtime = Arc::new(MockRuntime::default());
        let engine = Engine::start(runtime, Arc::new(SystemClock), config);
        engine.await.unwrap()
    }

    /// A server called fra-2 joins.
    fn joined(engine: &Engine) -> Peer {
        let version = env!("CARGO_PKG_VERSION");
        let command = engine.execute(&Actor::havn(), Cmd::NewJoinToken.into());
        let command = command.unwrap().value.unwrap();
        let joining = Joining {
            token: command.rsplit(' ').next().unwrap().to_owned(),
            name: "fra-2".to_owned(),
            version: version.to_owned(),
            windows: false,
        };
        let credential = engine.join(joining, "").unwrap();
        engine.recognise(&credential, version).unwrap().unwrap()
    }

    #[tokio::test]
    async fn a_removed_server_is_let_go_also_when_its_container_engine_never_answered() {
        let engine = engine().await;
        let servers = Servers::new(
            engine.clone(),
            "docker".to_owned(),
            CancellationToken::new(),
        );
        let removed = joined(&engine);
        let link = linked();
        servers.linked(removed.clone(), link.clone());
        engine.tick().await;
        let node = "fra-2".to_owned();
        engine
            .execute(&Actor::havn(), Cmd::Remove { node }.into())
            .unwrap();
        // Another one gets its name before Havn looked again.
        let stranger = joined(&engine);
        let its_link = linked();
        servers.linked(stranger.clone(), its_link.clone());
        engine.tick().await;
        assert!(matches!(link.closed().await, Ended::Here));
        assert!(its_link.host().await.is_ok(), "that one stays");
        let kept: Vec<Peer> = lock(&servers.reached).keys().cloned().collect();
        assert_eq!(kept, [stranger]);

        // One that was recognised just before it was removed.
        let late = linked();
        servers.linked(removed, late.clone());
        assert!(matches!(late.closed().await, Ended::Here));
        assert_eq!(lock(&servers.reached).len(), 1);
    }

    #[tokio::test]
    async fn what_a_server_publishes_is_reached_over_its_link_until_it_is_removed() {
        let app = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let there = app.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let (mut visitor, _) = app.accept().await.unwrap();
                visitor.write_all(b"hello").await.unwrap();
            }
        });
        let reached = Reached::default();
        let server = Arc::new(Server::new());
        let peer = joined(&engine().await);
        lock(&reached).insert(peer.clone(), Arc::clone(&server));
        let way = OverLink {
            peer,
            server: Arc::clone(&server),
            reached: Arc::clone(&reached),
        };
        let link = linked();
        server.link.replace(link.clone());

        let here = way.to(there).unwrap();
        assert_ne!(here, there);
        assert!(here.ip().is_loopback());
        let read = async |address| {
            let mut said = String::new();
            let mut visitor = TcpStream::connect(address).await?;
            visitor.read_to_string(&mut said).await?;
            io::Result::Ok(said)
        };
        assert_eq!(read(here).await.unwrap(), "hello");

        // The next connection of its agent: the address stays.
        server.link.replace(linked());
        assert!(matches!(link.closed().await, Ended::Here));
        assert_eq!(way.to(there), Some(here));
        assert_eq!(read(here).await.unwrap(), "hello");

        way.close();
        assert!(lock(&reached).is_empty(), "nothing is kept of it");
        assert!(read(here).await.is_err(), "it is let go");
    }

    #[tokio::test]
    async fn a_report_that_cannot_be_read_says_nothing() {
        assert_eq!(Asked(linked()).report().await, HostReport::default());
    }

    #[tokio::test]
    async fn no_more_of_a_report_reaches_the_engine_than_a_server_needs() {
        let report = Asked(linked_to(Boasts)).report().await;
        assert_eq!(report.load.unwrap().cores.len(), 1_024);
    }
}

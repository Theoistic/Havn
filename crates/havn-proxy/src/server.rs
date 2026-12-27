//! [`Proxy`]: the table it routes by, the listeners, and what it reports.

use std::convert::Infallible;
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, SystemTime};

use havn_types::Timestamp;
use havn_types::routing::{RoutingTable, TrafficMinute};
use havn_types::tls::Certificate;
use hyper::service::service_fn;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use hyper_util::server::conn::auto;
use hyper_util::server::graceful::GracefulShutdown;
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio_rustls::TlsAcceptor;

use crate::certs::CertStore;
use crate::certs::acme::Http01Challenges;
use crate::forward::{self, Scheme};
use crate::meter::Meter;
use crate::sending::Sending;
use crate::table::{Table, Upstreams};

/// How long the proxy waits for what.
#[derive(Clone, Debug)]
pub struct Timeouts {
    /// To open a connection to a container.
    pub connect: Duration,
    /// For a container to begin its response, from when the last piece of
    /// the request was passed on to it: an upload takes the time it needs,
    /// unless it stalls for this long. Streaming responses and WebSockets
    /// may then run as long as they like.
    pub response: Duration,
    /// For a client to send its request headers.
    pub request_headers: Duration,
    /// For a client to finish the TLS handshake.
    pub tls_handshake: Duration,
    /// For open connections to finish when the proxy stops.
    pub shutdown: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(5),
            response: Duration::from_secs(60),
            request_headers: Duration::from_secs(30),
            tls_handshake: Duration::from_secs(10),
            shutdown: Duration::from_secs(10),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct ProxyConfig {
    pub timeouts: Timeouts,
}

/// An upstream that left the routing table with requests still under way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Draining {
    pub address: SocketAddr,
    pub in_flight: usize,
}

/// What every connection shares.
pub(crate) struct Shared {
    pub config: ProxyConfig,
    table: RwLock<Arc<Table>>,
    /// Held while a new table is built, so two swaps never interleave.
    building: Mutex<()>,
    upstreams: Upstreams,
    pub meter: Meter,
    pub client: Client<HttpConnector, Sending>,
    certs: Arc<CertStore>,
    pub challenges: Arc<Http01Challenges>,
}

impl Shared {
    /// The current table. Requests keep the one they started with.
    pub fn table(&self) -> Arc<Table> {
        Arc::clone(&self.table.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// Whether `host` has a certificate that may be served now.
    pub fn serves_tls(&self, host: &str) -> bool {
        self.certs
            .serves(host, Timestamp::from_system_time(SystemTime::now()))
    }
}

/// The reverse proxy. Cheap to clone; every clone is the same proxy.
#[derive(Clone)]
pub struct Proxy {
    shared: Arc<Shared>,
}

impl Proxy {
    /// A proxy with an empty table and no certificates.
    pub fn new(config: ProxyConfig) -> Self {
        let mut connector = HttpConnector::new();
        connector.set_connect_timeout(Some(config.timeouts.connect));
        connector.set_nodelay(true);
        let client = Client::builder(TokioExecutor::new())
            .pool_idle_timeout(Duration::from_secs(90))
            .pool_timer(TokioTimer::new())
            .build(connector);
        Self {
            shared: Arc::new(Shared {
                config,
                table: RwLock::default(),
                building: Mutex::new(()),
                upstreams: Upstreams::default(),
                meter: Meter::default(),
                client,
                certs: Arc::new(CertStore::new()),
                challenges: Arc::default(),
            }),
        }
    }

    /// Routes by `table` from now on. Requests under way finish where they
    /// are; an upstream that is no longer named gets no new ones.
    pub fn set_table(&self, table: &RoutingTable) {
        let shared = &self.shared;
        let _building = shared
            .building
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let compiled = Arc::new(Table::build(table, &shared.upstreams));
        *shared.table.write().unwrap_or_else(PoisonError::into_inner) = compiled;
        let apps: Vec<&str> = table.apps.iter().map(|app| app.app.as_str()).collect();
        shared.meter.retain(&apps);
    }

    /// Serves `certificates` over HTTPS from the next handshake on, in
    /// place of the ones served so far. A host that is not among them has
    /// no HTTPS, and its plain HTTP visitors are not sent there.
    pub fn set_certificates(&self, certificates: &[Certificate]) {
        self.shared.certs.replace(certificates);
    }

    /// Requests, errors and response times per app and minute, for the
    /// last hour, the minute under way included.
    pub fn traffic(&self) -> Vec<TrafficMinute> {
        self.shared.meter.minutes()
    }

    /// Upstreams that left the table and still have requests under way.
    pub fn draining(&self) -> Vec<Draining> {
        self.shared
            .upstreams
            .draining()
            .into_iter()
            .map(|(address, in_flight)| Draining { address, in_flight })
            .collect()
    }

    /// Where ACME's HTTP-01 answers are put for the proxy to serve.
    pub fn challenges(&self) -> Arc<Http01Challenges> {
        Arc::clone(&self.shared.challenges)
    }

    /// Serves plain HTTP on `listener` until `shutdown` completes, then
    /// gives open connections [`Timeouts::shutdown`] to finish.
    pub async fn serve_http(
        &self,
        listener: TcpListener,
        shutdown: impl Future<Output = ()>,
    ) -> io::Result<()> {
        self.serve(listener, None, shutdown).await
    }

    /// Serves HTTPS on `listener`, with the certificate that covers the
    /// name the client asks for. A name without one fails its handshake.
    pub async fn serve_https(
        &self,
        listener: TcpListener,
        shutdown: impl Future<Output = ()>,
    ) -> io::Result<()> {
        let config = self
            .shared
            .certs
            .server_config()
            .map_err(io::Error::other)?;
        let acceptor = TlsAcceptor::from(Arc::new(config));
        self.serve(listener, Some(acceptor), shutdown).await
    }

    async fn serve(
        &self,
        listener: TcpListener,
        tls: Option<TlsAcceptor>,
        shutdown: impl Future<Output = ()>,
    ) -> io::Result<()> {
        let mut builder = auto::Builder::new(TokioExecutor::new());
        builder
            .http1()
            .timer(TokioTimer::new())
            .header_read_timeout(self.shared.config.timeouts.request_headers);
        let builder = Arc::new(builder);
        let graceful = GracefulShutdown::new();
        tokio::pin!(shutdown);
        loop {
            tokio::select! {
                () = &mut shutdown => break,
                accepted = listener.accept() => match accepted {
                    Ok((stream, peer)) => {
                        let connection = Connection {
                            shared: Arc::clone(&self.shared),
                            builder: Arc::clone(&builder),
                            // A visitor over IPv4 on a listener for both
                            // families arrives as ::ffff:203.0.113.7.
                            peer: SocketAddr::new(peer.ip().to_canonical(), peer.port()),
                        };
                        let watcher = graceful.watcher();
                        let tls = tls.clone();
                        tokio::spawn(async move { connection.run(stream, tls, watcher).await });
                    }
                    Err(error) => {
                        // Out of file descriptors, usually: wait a little
                        // rather than spin.
                        tracing::warn!(%error, "could not accept a connection");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                },
            }
        }
        drop(listener);
        let grace = self.shared.config.timeouts.shutdown;
        if tokio::time::timeout(grace, graceful.shutdown())
            .await
            .is_err()
        {
            tracing::warn!("some proxied connections were still open at shutdown");
        }
        Ok(())
    }
}

/// How many connections may wait to be accepted.
const BACKLOG: u32 = 1_024;

/// Listens on `address`, for [`Proxy::serve_http`] and [`Proxy::serve_https`].
/// `[::]` is every address of this server, those of IPv4 too: whether it is
/// by itself differs from system to system.
pub fn listen(address: SocketAddr) -> io::Result<TcpListener> {
    take(address)?.listen(BACKLOG)
}

/// A socket that has `address` and does not listen yet.
fn take(address: SocketAddr) -> io::Result<TcpSocket> {
    // Windows gives `[::]` away also while another program has the port over
    // IPv4, and leaves those visitors to that one.
    #[cfg(windows)]
    if address.ip() == std::net::Ipv6Addr::UNSPECIFIED {
        let over_ipv4 = (std::net::Ipv4Addr::UNSPECIFIED, address.port());
        TcpSocket::new_v4()?.bind(over_ipv4.into())?;
    }
    let socket = if address.is_ipv4() {
        TcpSocket::new_v4()?
    } else {
        let socket = TcpSocket::new_v6()?;
        socket2::SockRef::from(&socket).set_only_v6(false)?;
        socket
    };
    // A restart does not wait for the connections of before to be forgotten.
    // On Windows it would let two programs listen on the same port.
    #[cfg(not(windows))]
    socket.set_reuseaddr(true)?;
    socket.bind(address)?;
    Ok(socket)
}

/// Has small writes on `socket` (WebSocket frames, streamed chunks) go out at
/// once, also when much else is on its way: what the system has taken and not
/// sent yet goes before anything new, and by itself it takes megabytes.
pub fn keep_queue_short(socket: &TcpStream) {
    let _ = socket.set_nodelay(true);
    // Only Linux can be told how much to take.
    #[cfg(target_os = "linux")]
    let _ = socket2::SockRef::from(socket).set_tcp_notsent_lowat(128 * 1024);
}

/// One accepted connection.
struct Connection {
    shared: Arc<Shared>,
    builder: Arc<auto::Builder<TokioExecutor>>,
    peer: SocketAddr,
}

impl Connection {
    async fn run(
        self,
        stream: TcpStream,
        tls: Option<TlsAcceptor>,
        watcher: hyper_util::server::graceful::Watcher,
    ) {
        keep_queue_short(&stream);
        let Some(acceptor) = tls else {
            self.serve(stream, Scheme::Http, watcher).await;
            return;
        };
        let handshake = self.shared.config.timeouts.tls_handshake;
        match tokio::time::timeout(handshake, acceptor.accept(stream)).await {
            Ok(Ok(stream)) => self.serve(stream, Scheme::Https, watcher).await,
            Ok(Err(error)) => tracing::debug!(peer = %self.peer, %error, "a TLS handshake failed"),
            Err(_) => tracing::debug!(peer = %self.peer, "a TLS handshake took too long"),
        }
    }

    async fn serve<S>(
        self,
        stream: S,
        scheme: Scheme,
        watcher: hyper_util::server::graceful::Watcher,
    ) where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    {
        let Self {
            shared,
            builder,
            peer,
        } = self;
        let service = service_fn(move |request| {
            let shared = Arc::clone(&shared);
            async move { Ok::<_, Infallible>(forward::handle(shared, request, peer, scheme).await) }
        });
        let connection = builder.serve_connection_with_upgrades(TokioIo::new(stream), service);
        if let Err(error) = watcher.watch(connection.into_owned()).await {
            tracing::debug!(%peer, %error, "a client connection ended with an error");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr};

    use super::*;

    #[tokio::test]
    async fn a_port_that_another_program_has_over_ipv4_is_not_free() {
        // Neither of the two ever listens: nothing can be reached.
        let other = TcpSocket::new_v4().unwrap();
        other.bind((Ipv4Addr::UNSPECIFIED, 0).into()).unwrap();
        let port = other.local_addr().unwrap().port();
        let every = SocketAddr::from((Ipv6Addr::UNSPECIFIED, port));
        assert!(take(every).is_err());
        drop(other);
        take(every).unwrap();
    }
}

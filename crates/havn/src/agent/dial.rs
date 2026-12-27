//! What the agent and `havn join` ask of Havn, over connections made here.

use std::io;
use std::sync::Arc;

use anyhow::Context as _;
use havn_api_types::{ApiError, JoinRequest, Joined, LINK_PROTOCOL, VERSION_HEADER, paths};
use havn_link::Io;
use http_body_util::{BodyExt as _, Full, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::client::conn::http1;
use hyper::header::{AUTHORIZATION, CONNECTION, CONTENT_TYPE, HOST, UPGRADE, USER_AGENT};
use hyper::http::request::Builder;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use rustls_platform_verifier::BuilderVerifierExt as _;
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::crypto::aws_lc_rs;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::rustls::{ClientConfig, version};

use super::address::Address;

/// The most of an answer that is read. Havn's are short.
const LONGEST_ANSWER: usize = 64 * 1024;

/// Makes connections to one Havn.
pub struct Dialler {
    address: Address,
    /// Checks its certificate as every other program here does.
    tls: Option<TlsConnector>,
}

impl Dialler {
    pub fn new(address: &Address) -> anyhow::Result<Self> {
        let tls = address.https.then(tls).transpose();
        Ok(Self {
            address: address.clone(),
            tls: tls.context("cannot check certificates on this computer")?,
        })
    }

    /// Makes this server one of Havn's, and answers what its agent signs in
    /// with.
    pub async fn join(&self, request: &JoinRequest) -> io::Result<String> {
        let body = serde_json::to_vec(request).map_err(io::Error::other)?;
        let request = Request::post(paths::JOIN_SERVER).header(CONTENT_TYPE, "application/json");
        let answer = self.ask(request, body).await?;
        if answer.status() != StatusCode::OK {
            return Err(refused(answer).await);
        }
        let joined: Joined = serde_json::from_slice(&read(answer).await?)?;
        Ok(joined.credential)
    }

    /// The connection that becomes the link.
    pub async fn link(&self, credential: &str) -> io::Result<impl Io + use<>> {
        let request = Request::get(paths::SERVER_LINK)
            .header(AUTHORIZATION, format!("Bearer {credential}"))
            .header(VERSION_HEADER, env!("CARGO_PKG_VERSION"))
            .header(CONNECTION, "upgrade")
            .header(UPGRADE, LINK_PROTOCOL);
        let answer = self.ask(request, Vec::new()).await?;
        if answer.status() != StatusCode::SWITCHING_PROTOCOLS {
            return Err(refused(answer).await);
        }
        let upgraded = hyper::upgrade::on(answer).await.map_err(io::Error::other)?;
        Ok(TokioIo::new(upgraded))
    }

    async fn ask(&self, request: Builder, body: Vec<u8>) -> io::Result<Response<Incoming>> {
        let connection = TokioIo::new(self.connect().await?);
        let (mut sender, connection) = http1::handshake(connection)
            .await
            .map_err(io::Error::other)?;
        tokio::spawn(async move {
            if let Err(error) = connection.with_upgrades().await {
                tracing::debug!(%error, "a connection to Havn ended");
            }
        });
        let request = request
            .header(HOST, self.address.authority())
            .header(USER_AGENT, concat!("havn/", env!("CARGO_PKG_VERSION")))
            .body(Full::new(Bytes::from(body)))
            .map_err(io::Error::other)?;
        sender.send_request(request).await.map_err(io::Error::other)
    }

    async fn connect(&self) -> io::Result<Box<dyn Io>> {
        let host = self.address.host.as_str();
        let socket = TcpStream::connect((host, self.address.port)).await?;
        havn_proxy::keep_queue_short(&socket);
        let Some(tls) = &self.tls else {
            return Ok(Box::new(socket));
        };
        let name = ServerName::try_from(host.to_owned()).map_err(io::Error::other)?;
        Ok(Box::new(tls.connect(name, socket).await?))
    }
}

fn tls() -> anyhow::Result<TlsConnector> {
    let provider = Arc::new(aws_lc_rs::default_provider());
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&version::TLS13, &version::TLS12])?
        .with_platform_verifier()?
        .with_no_client_auth();
    // Only a connection of this version becomes something else.
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(TlsConnector::from(Arc::new(config)))
}

async fn read(answer: Response<Incoming>) -> io::Result<Bytes> {
    let body = Limited::new(answer.into_body(), LONGEST_ANSWER);
    Ok(body.collect().await.map_err(io::Error::other)?.to_bytes())
}

/// Why Havn said no, in its own words if it was Havn that answered.
async fn refused(answer: Response<Incoming>) -> io::Error {
    let status = answer.status();
    let body = read(answer).await.unwrap_or_default();
    io::Error::other(match serde_json::from_slice::<ApiError>(&body) {
        Ok(error) => error.message,
        Err(_) => format!("the answer was {status}, which is not one of Havn's"),
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::future::pending;
    use std::net::SocketAddr;
    use std::time::Duration;

    use havn_api::AppState;
    use havn_engine::{Actor, Config, Engine, Host, Lookout, Settle, SystemClock};
    use havn_proxy::{AppRoutes, Proxy, ProxyConfig, RoutingTable, Upstream};
    use havn_runtime_api::RuntimeConfig;
    use havn_types::tls::Certificate;
    use havn_ui_contract::data::cluster::NodeState;
    use havn_ui_contract::data::nodes::Cmd;
    use rcgen::{CertifiedKey, KeyPair};
    use tokio::net::TcpListener;
    use tokio_rustls::TlsAcceptor;
    use tokio_rustls::rustls::{RootCertStore, ServerConfig};
    use tokio_util::sync::CancellationToken;

    use super::super::ThisServer;
    use super::*;
    use crate::runtimes::EngineHere;
    use crate::servers::Servers;

    /// A certificate for `localhost` that nobody vouches for.
    fn made() -> CertifiedKey<KeyPair> {
        rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap()
    }

    fn at(port: u16) -> Address {
        Address {
            https: true,
            host: "localhost".to_owned(),
            port,
        }
    }

    /// Everything between an agent and the engine, as an installation with an
    /// https address has it: Havn's proxy takes the connection and the API is
    /// behind it.
    #[tokio::test]
    async fn a_server_joins_and_is_linked_through_havns_own_proxy() {
        let mut config = Config::new("ams-1");
        config.settle = Settle::Background;
        let runtime = crate::runtimes::registry()
            .connect("mock", &RuntimeConfig::default())
            .await
            .unwrap();
        let engine = Engine::start(runtime, Arc::new(SystemClock), config)
            .await
            .unwrap();
        let shutdown = CancellationToken::new();
        let links = Servers::new(engine.clone(), "mock".to_owned(), shutdown);
        let api = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let behind: SocketAddr = api.local_addr().unwrap();
        let state = AppState {
            engine: engine.clone(),
            ui: None,
            links: Some(Arc::new(links)),
        };
        tokio::spawn(havn_api::serve(api, state, pending()));

        let made = made();
        let proxy = Proxy::new(ProxyConfig::default());
        proxy.set_table(&RoutingTable {
            apps: vec![AppRoutes {
                hosts: vec!["localhost".to_owned()],
                upstreams: vec![Upstream {
                    address: behind,
                    weight: 1,
                }],
                ..AppRoutes::new("havn")
            }],
        });
        proxy.set_certificates(&[Certificate {
            host: "localhost".to_owned(),
            chain: made.cert.pem(),
            key: made.signing_key.serialize_pem(),
        }]);
        let front = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = front.local_addr().unwrap().port();
        tokio::spawn(async move { proxy.serve_https(front, pending()).await });

        let mut roots = RootCertStore::empty();
        roots.add(made.cert.der().clone()).unwrap();
        let provider = Arc::new(aws_lc_rs::default_provider());
        let trusting = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let dialler = Dialler {
            address: at(port),
            tls: Some(TlsConnector::from(Arc::new(trusting))),
        };
        let command = engine.execute(&Actor::havn(), Cmd::NewJoinToken.into());
        let command = command.unwrap().value.unwrap();
        let request = JoinRequest {
            token: command.rsplit(' ').next().unwrap().to_owned(),
            name: "fra-2".to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            windows: false,
        };
        let credential = dialler.join(&request).await.unwrap();
        let refused = dialler.join(&request).await.unwrap_err();
        assert!(refused.to_string().contains("used already"), "{refused}");
        let refused = dialler.link("guessed").await.err().unwrap();
        assert!(refused.to_string().contains("does not know"), "{refused}");

        let connection = dialler.link(&credential).await.unwrap();
        let targets = ThisServer {
            engine: EngineHere::find("mock", &RuntimeConfig::default()).unwrap(),
            lookout: Lookout::new(&Host::system()),
        };
        tokio::spawn(havn_link::serve(connection, Arc::new(targets)));
        for _ in 0..200 {
            engine.tick().await;
            let (_, data) = engine.snapshot();
            if data.node("fra-2").unwrap().state == NodeState::Ready {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("fra-2 is not connected");
    }

    #[tokio::test]
    async fn a_certificate_nobody_vouches_for_is_refused() {
        let made = made();
        let key = made.signing_key.serialize_der().try_into().unwrap();
        let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![made.cert.into()], key)
            .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let shaken = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let shaken = TlsAcceptor::from(Arc::new(config)).accept(socket).await;
            shaken.is_ok()
        });
        let dialler = Dialler::new(&at(port)).unwrap();
        let refused = dialler.link("the credential").await.err().unwrap();
        assert!(refused.to_string().contains("certificate"), "{refused}");
        assert!(!shaken.await.unwrap(), "nothing was sent to it");
    }
}

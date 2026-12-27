//! Another server over real HTTP: it joins with a token, and its agent's
//! request becomes a connection that is handed on.

#![allow(clippy::unwrap_used)] // test code; clippy only exempts `#[test]` functions

mod common;

use std::sync::Arc;
use std::time::Duration;

use havn_api::{AppState, Connection, Links};
use havn_api_types::{ApiError, ErrorCode, JoinRequest, Joined, paths};
use havn_client::HavnClient;
use havn_engine::{Actor, Config, Engine, Peer, Settle, SystemClock};
use havn_runtime_mock::MockRuntime;
use havn_ui_contract::data::Why;
use havn_ui_contract::data::admin::{Scope, TokenKind};
use havn_ui_contract::data::nodes::Cmd;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

use common::{TOKEN, listen, send, split, token};

const VERSION: &str = env!("CARGO_PKG_VERSION");

struct Taken(mpsc::UnboundedSender<(Peer, Connection)>);

impl Links for Taken {
    fn take(&self, server: Peer, connection: Connection) {
        self.0.send((server, connection)).unwrap();
    }
}

struct Server {
    url: String,
    engine: Engine,
    taken: mpsc::UnboundedReceiver<(Peer, Connection)>,
}

impl Server {
    async fn start() -> Self {
        let mut config = Config::new("local");
        config.settle = Settle::Inline;
        config.bootstrap_token = Some(TOKEN.to_owned());
        let runtime = Arc::new(MockRuntime::default());
        let engine = Engine::start(runtime, Arc::new(SystemClock), config)
            .await
            .unwrap();
        let (listener, url) = listen().await;
        let (take, taken) = mpsc::unbounded_channel();
        let state = AppState {
            engine: engine.clone(),
            ui: None,
            links: Some(Arc::new(Taken(take))),
        };
        tokio::spawn(havn_api::serve(listener, state, std::future::pending()));
        Self { url, engine, taken }
    }

    /// Joins as `name` with `token`: the status, and the body.
    async fn join(&self, token: &str, name: &str) -> (String, String) {
        let request = JoinRequest {
            token: token.to_owned(),
            name: name.to_owned(),
            version: VERSION.to_owned(),
            windows: false,
        };
        let body = serde_json::to_string(&request).unwrap();
        let answer = send(&self.url, "POST", paths::JOIN_SERVER, "", &body).await;
        let (head, body) = split(&answer);
        (head.lines().next().unwrap().to_owned(), body.to_owned())
    }

    fn token(&self) -> String {
        let made = self
            .engine
            .execute(&Actor::havn(), Cmd::NewJoinToken.into());
        let command = made.unwrap().value.unwrap();
        command.rsplit(' ').next().unwrap().to_owned()
    }

    /// The credential of a server that has joined as fra-2.
    async fn credential(&self) -> String {
        let (status, body) = self.join(&self.token(), "fra-2").await;
        assert!(status.contains("200"), "{status}: {body}");
        serde_json::from_str::<Joined>(&body).unwrap().credential
    }

    /// Asks for a link with `headers`: the status, and what was said.
    async fn link(&self, headers: &str) -> (String, String) {
        let answer = send(&self.url, "GET", paths::SERVER_LINK, headers, "").await;
        let (head, body) = split(&answer);
        let error: ApiError = serde_json::from_str(body).unwrap_or_else(|_| panic!("{answer}"));
        (head.lines().next().unwrap().to_owned(), error.message)
    }
}

#[tokio::test]
async fn a_server_joins_over_http_once_with_a_token() {
    let server = Server::start().await;
    let token = server.token();
    let (status, body) = server.join("guessed", "fra-2").await;
    assert!(status.contains("409"), "{status}");
    let error: ApiError = serde_json::from_str(&body).unwrap();
    assert_eq!(error.code, ErrorCode::Refused);
    assert!(error.message.contains("does not work"), "{}", error.message);

    let (status, body) = server.join(&token, "fra-2").await;
    assert!(status.contains("200"), "{status}: {body}");
    let (status, body) = server.join(&token, "fra-3").await;
    assert!(status.contains("409"), "{status}");
    assert!(body.contains("used already"), "{body}");

    let answer = send(&server.url, "POST", paths::JOIN_SERVER, "", "{}").await;
    assert!(answer.starts_with("HTTP/1.1 4"), "{answer}");
}

#[tokio::test]
async fn a_token_of_the_api_lets_no_server_in() {
    let server = Server::start().await;
    let operator = HavnClient::new(&server.url).with_token(TOKEN);
    let secret = token(&operator, "ci", TokenKind::Service, Scope::Full).await;
    let ci = HavnClient::new(&server.url).with_token(&secret);
    let refused = ci.command(1, &Cmd::NewJoinToken.into()).await.unwrap();
    assert_eq!(refused.unwrap_err().why, Why::Refused);

    // The one that the operator started Havn with does.
    let made = operator
        .command(2, &Cmd::NewJoinToken.into())
        .await
        .unwrap();
    assert!(made.unwrap().value.unwrap().starts_with("http://"));
    let seen = |state: havn_api_types::State| state.snapshot.nodes.join.is_some();
    assert!(!seen(ci.snapshot().await.unwrap()), "it opens the door");
    let (status, _) = server.join(&secret, "fra-2").await;
    assert!(status.contains("409"), "{status}");
}

#[tokio::test]
async fn an_agents_request_becomes_a_connection_to_its_server() {
    let mut server = Server::start().await;
    let credential = server.credential().await;
    let address = server.url.trim_start_matches("http://");
    let mut agent = TcpStream::connect(address).await.unwrap();
    let request = format!(
        "GET {} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {credential}\r\nX-Havn-Version: {VERSION}\r\nConnection: Upgrade\r\nUpgrade: havn-link\r\n\r\n",
        paths::SERVER_LINK
    );
    agent.write_all(request.as_bytes()).await.unwrap();
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(agent.read_u8().await.unwrap());
    }
    let head = String::from_utf8(head).unwrap().to_lowercase();
    assert!(head.starts_with("http/1.1 101"), "{head}");
    assert!(head.contains("upgrade: havn-link"), "{head}");

    let taken = tokio::time::timeout(Duration::from_secs(10), server.taken.recv());
    let (peer, mut connection) = taken.await.unwrap().unwrap();
    assert_eq!(peer.name(), "fra-2");
    connection.write_all(b"ping").await.unwrap();
    connection.flush().await.unwrap();
    let mut said = [0; 4];
    agent.read_exact(&mut said).await.unwrap();
    assert_eq!(&said, b"ping");
    agent.write_all(b"pong").await.unwrap();
    connection.read_exact(&mut said).await.unwrap();
    assert_eq!(&said, b"pong");
}

#[tokio::test]
async fn only_the_agent_of_a_server_that_joined_gets_a_link() {
    let mut server = Server::start().await;
    let credential = server.credential().await;
    let upgrade = "Upgrade: havn-link\r\n";
    let bearer = |credential: &str, version: &str| {
        format!("Authorization: Bearer {credential}\r\nX-Havn-Version: {version}\r\n")
    };
    for unknown in [String::new(), bearer("guessed", VERSION)] {
        let (status, said) = server.link(&format!("{unknown}{upgrade}")).await;
        assert!(status.contains("401"), "{status}");
        assert!(said.contains("does not know this server"), "{said}");
    }
    // A version that cannot be read counts as too old.
    let (status, said) = server
        .link(&format!("{}{upgrade}", bearer(&credential, "0.0")))
        .await;
    assert!(status.contains("409"), "{status}");
    assert!(said.contains("too far apart"), "{said}");

    // As through a proxy that knows nothing of upgrades.
    let (status, said) = server.link(&bearer(&credential, VERSION)).await;
    assert!(status.contains("426"), "{status}");
    assert!(said.contains("does not pass on"), "{said}");
    assert!(server.taken.try_recv().is_err(), "nobody was let in");
}

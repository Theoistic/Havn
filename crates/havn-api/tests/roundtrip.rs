//! Server and client together over real HTTP, on the engine and the mock
//! runtime. This is the test that catches the two sides of the wire
//! drifting apart.

#![allow(clippy::unwrap_used)] // test code; clippy only exempts `#[test]` functions

mod common;

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use flate2::read::GzDecoder;
use futures_util::stream::{self, StreamExt as _};
use havn_api::{AppState, UiAsset, UiAssets};
use havn_api_types::State;
use havn_client::{ClientError, HavnClient};
use havn_engine::builds::Pieces;
use havn_engine::host::{HostLoad, HostSurvey};
use havn_engine::{Config, Engine, GitRemote, Host, HostProbe, Settle, SystemClock};
use havn_runtime_mock::{ExecReply, MockRuntime};
use havn_ui_contract::data::admin::{self, RequestState, Scope, TokenKind};
use havn_ui_contract::data::audit;
use havn_ui_contract::data::{Command, Why, apps, databases, deploys, system};
use tokio_util::sync::CancellationToken;

use common::{TOKEN, listen, send, send_for_bytes, split, token};

/// Starts a server on a free port and returns its base URL and its engine.
async fn start_server() -> (String, Engine) {
    let engine = start_engine().await;
    let (listener, url) = listen().await;
    let state = AppState {
        engine: engine.clone(),
        ui: None,
        links: None,
    };
    tokio::spawn(havn_api::serve(listener, state, std::future::pending()));
    (url, engine)
}

/// Finds no repository anywhere.
#[derive(Debug)]
struct NoRepositories;

#[async_trait]
impl GitRemote for NoRepositories {
    async fn head(&self, _: &str, _: &str, _: Option<&str>) -> Result<String, String> {
        Err("it was not found".to_owned())
    }

    fn archive(&self, _: &str, _: &str, _: &str, _: Option<&str>) -> Pieces {
        stream::empty().boxed()
    }
}

async fn start_engine() -> Engine {
    let mut config = Config::new("test-node");
    config.settle = Settle::Inline;
    config.stop_grace = Duration::ZERO;
    config.bootstrap_token = Some(TOKEN.to_owned());
    config.git = Some(Arc::new(NoRepositories));
    Engine::start(
        Arc::new(MockRuntime::default()),
        Arc::new(SystemClock),
        config,
    )
    .await
    .unwrap()
}

fn create(name: &str) -> Command {
    Command::Apps(apps::Cmd::Create { name: name.into() })
}

#[tokio::test]
async fn someone_not_signed_in_sees_only_the_name_and_can_change_nothing() {
    let (url, _engine) = start_server().await;
    let client = HavnClient::new(&url);

    assert!(!client.health().await.unwrap().version.is_empty());
    let state = client.snapshot().await.unwrap();
    assert!(!state.snapshot.session.signed_in());
    assert_eq!(state.snapshot.cluster.name, "test-node");

    let error = client.command(1, &create("shop")).await.unwrap_err();
    assert!(error.is_unauthorized(), "{error}");

    let refused = client
        .command(2, &Command::System(system::Cmd::Attempt))
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(refused.why, Why::Refused);
    assert!(refused.message.contains("passkey"), "{}", refused.message);

    // A passkey cannot sign anyone in before the first admin exists.
    let refused = client.sign_in_options().await.unwrap().unwrap_err();
    assert!(
        refused.message.contains("setup link"),
        "{}",
        refused.message
    );
}

#[tokio::test]
async fn a_token_that_does_not_count_is_told_so_wherever_it_is_used() {
    let (url, _engine) = start_server().await;
    let wrong = HavnClient::new(&url).with_token("not-a-token");
    let cursor = HavnClient::new(&url).snapshot().await.unwrap().cursor;
    let errors = [
        wrong.snapshot().await.unwrap_err(),
        // At once, and not after the wait for news.
        tokio::time::timeout(Duration::from_secs(5), wrong.events(Some(cursor)))
            .await
            .unwrap()
            .unwrap_err(),
        wrong.command(1, &create("shop")).await.unwrap_err(),
    ];
    for error in errors {
        assert!(error.is_unauthorized(), "{error}");
        assert!(
            error.to_string().contains("does not know this token"),
            "{error}"
        );
    }

    // A secret that is not set arrives as an empty token.
    let get = async |headers| send(&url, "GET", "/api/ui/v1/snapshot", headers, "").await;
    let answer = get("Authorization: Bearer \r\n").await;
    assert!(answer.starts_with("HTTP/1.1 401"), "{answer}");
    assert!(answer.contains("Sign in first"), "{answer}");
    // The word is the same in any case.
    let right = format!("Authorization: bearer {TOKEN}\r\n");
    for (headers, status) in [
        ("Authorization: bearer not-a-token\r\n", 401),
        (right.as_str(), 200),
    ] {
        let answer = get(headers).await;
        assert!(
            answer.starts_with(&format!("HTTP/1.1 {status}")),
            "{answer}"
        );
    }
    // The browser of someone whose session ended needs what the sign-in page
    // shows, and so does one behind a proxy that asks for a password.
    for headers in [
        "Cookie: havn_session=gone\r\n",
        "Authorization: Basic YTpi\r\n",
    ] {
        let answer = get(headers).await;
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    }
}

#[tokio::test]
async fn a_wrong_method_is_told_so_in_the_usual_words() {
    let (url, _engine) = start_server().await;
    let answer = send(&url, "GET", "/api/ui/v1/commands", "", "").await;
    let (head, body) = split(&answer);
    assert!(head.starts_with("http/1.1 405"), "{head}");
    assert!(head.contains("allow: post"), "{head}");
    let error: havn_api_types::ApiError = serde_json::from_str(body).unwrap();
    assert!(error.message.contains("does not take GET"), "{error:?}");
}

#[tokio::test]
async fn a_signed_in_client_creates_and_deploys_and_sees_it_in_the_next_snapshot() {
    let (url, engine) = start_server().await;
    let client = HavnClient::new(&url).with_token(TOKEN);

    let created = client.command(1, &create("shop")).await.unwrap();
    assert!(created.is_ok(), "{created:?}");
    let image = "ghcr.io/acme/shop:1.0";
    let mut setup = deploys::Setup::new("shop");
    setup.source = deploys::Source::Image;
    setup.image = image.into();
    client
        .command(2, &Command::Deploys(deploys::Cmd::Configure { setup }))
        .await
        .unwrap()
        .unwrap();
    client
        .command(
            3,
            &Command::Deploys(deploys::Cmd::Start {
                app: "shop".into(),
                source: format!("image {image}"),
                anyway: false,
            }),
        )
        .await
        .unwrap()
        .unwrap();
    for _ in 0..3 {
        engine.tick().await;
    }

    let state = client.snapshot().await.unwrap();
    assert!(state.snapshot.session.signed_in());
    let app = state.snapshot.app("shop").unwrap();
    assert_eq!(app.releases[0].image, image);
    assert_eq!(state.snapshot.deploys.len(), 1);
    assert!(!state.snapshot.cluster.containers.is_empty());
    assert_eq!(state.snapshot.audit[0].action, "deploy");
    assert_eq!(state.snapshot.audit[0].who, "bootstrap");

    // A refusal is an answer, not an error.
    let taken = client
        .command(4, &create("shop"))
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(taken.why, Why::Conflict);
}

#[tokio::test]
async fn waiting_for_events_ends_as_soon_as_something_changes() {
    let (url, engine) = start_server().await;
    let client = HavnClient::new(&url).with_token(TOKEN);
    let cursor = client.snapshot().await.unwrap().cursor;

    let waiting = tokio::spawn({
        let client = client.clone();
        async move { client.events(Some(cursor)).await.unwrap() }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    engine.tick().await;
    let next = tokio::time::timeout(Duration::from_secs(5), waiting)
        .await
        .expect("answered well before the long poll ends")
        .unwrap();
    assert!(next.cursor > cursor);
}

#[tokio::test]
async fn stopping_answers_an_open_page_rather_than_wait_for_its_long_poll() {
    let engine = start_engine().await;
    let (listener, url) = listen().await;
    let state = AppState {
        engine: engine.clone(),
        ui: None,
        links: None,
    };
    let shutdown = CancellationToken::new();
    let serving = tokio::spawn(havn_api::serve(
        listener,
        state,
        shutdown.clone().cancelled_owned(),
    ));
    let ticking = tokio::spawn(engine.run(shutdown.clone().cancelled_owned()));
    // An open page asks for the next state as soon as it has one.
    let client = HavnClient::new(&url).with_token(TOKEN);
    tokio::spawn(async move {
        let mut cursor = None;
        while let Ok(state) = client.events(cursor).await {
            cursor = Some(state.cursor);
        }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;

    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(10), async {
        ticking.await.unwrap();
        serving.await.unwrap().unwrap();
    })
    .await
    .expect("ended well before the long poll does");
}

/// A server that gives every request `answer`, whatever it asks.
async fn always_answers(answer: &'static str) -> HavnClient {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (listener, url) = listen().await;
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let _ = stream.read(&mut [0; 4096]).await;
            let _ = stream.write_all(answer.as_bytes()).await;
        }
    });
    HavnClient::new(url)
}

#[tokio::test]
async fn an_answer_of_another_version_is_told_from_one_that_did_not_arrive() {
    let other = always_answers(
        "HTTP/1.1 200 OK\r\nContent-Length: 12\r\nConnection: close\r\n\r\n{\"cursor\":1}",
    )
    .await;
    let error = other.snapshot().await.unwrap_err();
    assert!(matches!(error, ClientError::Unreadable(_)), "{error}");

    let cut_off = always_answers(
        "HTTP/1.1 200 OK\r\nContent-Length: 90\r\nConnection: close\r\n\r\n{\"cursor\":1",
    )
    .await;
    let error = cut_off.snapshot().await.unwrap_err();
    assert!(matches!(error, ClientError::Transport(_)), "{error}");

    let proxy = always_answers(
        "HTTP/1.1 502 Bad Gateway\r\nContent-Length: 13\r\nConnection: close\r\n\r\n<h1>Oops</h1>",
    )
    .await;
    let error = proxy.snapshot().await.unwrap_err();
    let ClientError::Transport(why) = &error else {
        panic!("{error}");
    };
    assert!(why.to_string().contains("502"), "{why}");
    assert!(!error.to_string().contains("502"), "said twice: {error}");
}

#[tokio::test]
async fn a_token_revoked_while_it_waits_for_events_is_sent_nothing() {
    let (url, _engine) = start_server().await;
    let bootstrap = HavnClient::new(&url).with_token(TOKEN);
    bootstrap
        .command(1, &create("shop"))
        .await
        .unwrap()
        .unwrap();
    let secret = token(&bootstrap, "grafana", TokenKind::Service, Scope::ReadOnly).await;
    let reader = HavnClient::new(&url).with_token(secret);
    let cursor = reader.snapshot().await.unwrap().cursor;
    let waiting = tokio::spawn(async move { reader.events(Some(cursor)).await.unwrap_err() });
    tokio::time::sleep(Duration::from_millis(50)).await;
    let name = "grafana".to_owned();
    bootstrap
        .command(2, &Command::Admin(admin::Cmd::RevokeToken { name }))
        .await
        .unwrap()
        .unwrap();
    let last = tokio::time::timeout(Duration::from_secs(5), waiting)
        .await
        .expect("revoking ends the wait")
        .unwrap();
    assert!(last.is_unauthorized(), "{last}");
}

#[tokio::test]
async fn a_token_does_what_its_scope_allows_and_an_agent_asks_before_deleting() {
    let (url, engine) = start_server().await;
    let bootstrap = HavnClient::new(&url).with_token(TOKEN);
    bootstrap
        .command(1, &create("shop"))
        .await
        .unwrap()
        .unwrap();

    let reader = token(&bootstrap, "grafana", TokenKind::Service, Scope::ReadOnly).await;
    assert!(reader.starts_with("havn_service_"), "{reader}");
    let reader = HavnClient::new(&url).with_token(reader);
    let seen = reader.snapshot().await.unwrap().snapshot;
    assert_eq!(seen.session.name, "grafana");
    assert!(seen.app("shop").is_some(), "it may read");
    let refused = reader
        .command(2, &create("blog"))
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(refused.why, Why::Refused);
    assert!(
        refused.message.starts_with("Outside what its token allows"),
        "{}",
        refused.message
    );
    let data = engine.snapshot().1;
    assert!(data.app("blog").is_none());
    assert!(
        matches!(data.audit[0].result, audit::Result::Denied(_)),
        "{:?}",
        data.audit[0]
    );
    assert!(data.admin.token("grafana").unwrap().last_used.is_some());

    let agent = token(&bootstrap, "ops-agent", TokenKind::Agent, Scope::Full).await;
    let agent = HavnClient::new(&url).with_token(agent);
    // No token changes who may sign in, whatever its scope.
    let refused = agent
        .command(3, &Command::Admin(admin::Cmd::SignEveryoneOut))
        .await
        .unwrap()
        .unwrap_err();
    assert!(
        refused.message.contains("who may sign in"),
        "{}",
        refused.message
    );

    // Deleting waits for a person, with the agent's reason.
    let delete = Command::Apps(apps::Cmd::Delete { app: "shop".into() });
    let held = agent
        .clone()
        .with_reason("Nothing uses it.")
        .command(7, &delete)
        .await
        .unwrap()
        .unwrap();
    let note = held.note.unwrap_or_default();
    assert!(note.contains("Waiting for a person"), "{note}");
    let data = engine.snapshot().1;
    assert!(data.app("shop").is_some(), "nothing happened yet");
    let request = &data.admin.requests[0];
    assert_eq!(request.state, RequestState::Waiting);
    assert_eq!(request.agent, "ops-agent");
    assert_eq!(request.wants, "delete the app");
    assert_eq!(request.reason, "Nothing uses it.");
    assert_eq!(data.audit[0].via, audit::Via::Agent);
    assert_eq!(data.audit[0].result, audit::Result::Waiting);

    // The bootstrap token approves it, and it runs as the agent.
    bootstrap
        .command(
            4,
            &Command::Admin(admin::Cmd::ApproveRequest { id: request.id }),
        )
        .await
        .unwrap()
        .unwrap();
    let data = engine.snapshot().1;
    assert!(data.app("shop").is_none());
    let deleted = data
        .audit
        .iter()
        .find(|entry| entry.action == "delete_app" && entry.result == audit::Result::Succeeded)
        .unwrap();
    assert_eq!(deleted.who, "ops-agent");
    assert!(
        deleted.detail.contains("bootstrap approved"),
        "{}",
        deleted.detail
    );

    // A revoked token is refused from then on.
    bootstrap
        .command(
            5,
            &Command::Admin(admin::Cmd::RevokeToken {
                name: "grafana".into(),
            }),
        )
        .await
        .unwrap()
        .unwrap();
    assert!(
        reader
            .command(6, &create("blog"))
            .await
            .unwrap_err()
            .is_unauthorized()
    );
}

/// Posts `body` to `path` as a webhook sender would, with `headers` (each
/// ending in CRLF), and returns the whole answer.
async fn post(url: &str, path: &str, headers: &str, body: &str) -> String {
    send(url, "POST", path, headers, body).await
}

#[tokio::test]
async fn the_state_is_compressed_for_who_asks_and_reads_the_same() {
    let (url, engine) = start_server().await;
    let asking = format!("Authorization: Bearer {TOKEN}\r\nAccept-Encoding: gzip, br\r\n");
    let ask = async |headers: &str| {
        let answer = send_for_bytes(&url, "GET", "/api/ui/v1/snapshot", headers, "").await;
        let end = answer.windows(4).position(|end| end == b"\r\n\r\n");
        let (head, body) = answer.split_at(end.unwrap() + 4);
        let head = String::from_utf8(head.to_vec()).unwrap().to_lowercase();
        let length = format!("content-length: {}\r\n", body.len());
        assert!(head.contains(&length), "{length}{head}");
        (head.contains("content-encoding: gzip"), body.to_vec())
    };

    // What a stranger sees is small, and is not worth compressing.
    let (compressed, body) = ask("Accept-Encoding: gzip\r\n").await;
    assert!(!compressed);
    serde_json::from_slice::<State>(&body).unwrap();

    for index in 0..30 {
        let admin = havn_engine::Actor::havn();
        let command = create(&format!("shop-{index}"));
        engine.execute(&admin, command).unwrap();
    }
    let (compressed, small) = ask(&asking).await;
    assert!(compressed);
    let mut json = Vec::new();
    std::io::Read::read_to_end(&mut GzDecoder::new(&small[..]), &mut json).unwrap();
    let state: State = serde_json::from_slice(&json).unwrap();
    assert_eq!(state.snapshot.apps.len(), 30);
    assert!(small.len() * 2 < json.len(), "{} bytes", small.len());

    // The CLI does not ask for it.
    let (compressed, plain) = ask(&format!("Authorization: Bearer {TOKEN}\r\n")).await;
    assert!(!compressed);
    let state: State = serde_json::from_slice(&plain).unwrap();
    assert_eq!(state.snapshot.apps.len(), 30);
}

#[tokio::test]
async fn a_deploy_hook_deploys_its_app_without_anyone_signing_in() {
    let (url, engine) = start_server().await;
    let admin = havn_engine::Actor::havn();
    engine.execute(&admin, create("shop")).unwrap();
    let mut setup = deploys::Setup::new("shop");
    setup.source = deploys::Source::Image;
    setup.image = "ghcr.io/acme/shop:1.0".into();
    engine
        .execute(&admin, Command::Deploys(deploys::Cmd::Configure { setup }))
        .unwrap();
    let made = engine
        .execute(
            &admin,
            Command::Deploys(deploys::Cmd::NewHook { app: "shop".into() }),
        )
        .unwrap();
    let address = made.value.unwrap();
    let path = address.strip_prefix("http://localhost:7080").unwrap();

    let ping = post(&url, path, "X-GitHub-Event: ping\r\n", "{}").await;
    assert!(ping.starts_with("HTTP/1.1 200"), "{ping}");
    assert!(
        engine.snapshot().1.deploys.is_empty(),
        "a ping deploys nothing"
    );

    let push = r#"{"ref":"refs/heads/main","after":"4f2c1a9"}"#;
    let started = post(&url, path, "X-GitHub-Event: push\r\n", push).await;
    assert!(started.starts_with("HTTP/1.1 202"), "{started}");
    assert!(started.contains("Deploy 1 of shop started."), "{started}");
    let snapshot = engine.snapshot().1;
    assert_eq!(snapshot.deploys[0].by, "Deploy hook");
    assert_eq!(snapshot.audit[0].address, "127.0.0.1");

    let unknown = post(&url, "/api/hooks/deploy/not-a-secret", "", "").await;
    assert!(unknown.starts_with("HTTP/1.1 404"), "{unknown}");
}

/// A web UI of two files.
struct TwoFiles;

impl UiAssets for TwoFiles {
    fn get(&self, path: &str) -> Option<UiAsset> {
        let (content_type, bytes) = match path {
            "index.html" => ("text/html", "<html><head></head></html>"),
            "assets/app.js" => ("text/javascript", "start()"),
            _ => return None,
        };
        Some(UiAsset {
            content_type: content_type.to_owned(),
            bytes: bytes.as_bytes().into(),
        })
    }
}

#[tokio::test]
async fn every_answer_keeps_havn_out_of_frames_and_the_state_out_of_caches() {
    let (listener, url) = listen().await;
    let state = AppState {
        engine: start_engine().await,
        ui: Some(Arc::new(TwoFiles)),
        links: None,
    };
    tokio::spawn(havn_api::serve(listener, state, std::future::pending()));

    for (path, status, cache) in [
        ("/api/ui/v1/snapshot", 200, Some("no-store")),
        ("/api/nope", 404, Some("no-store")),
        // The page itself, at its own address and at one the UI routes.
        ("/", 200, Some("no-cache")),
        ("/apps/shop", 200, Some("no-cache")),
        ("/assets/app.js", 200, None),
    ] {
        let answer = send(&url, "GET", path, "", "").await.to_lowercase();
        let (head, _) = answer.split_once("\r\n\r\n").unwrap();
        assert!(
            head.starts_with(&format!("http/1.1 {status}")),
            "{path}: {head}"
        );
        for header in [
            "x-frame-options: deny",
            "content-security-policy: frame-ancestors 'none'",
            "x-content-type-options: nosniff",
            "referrer-policy: no-referrer",
        ] {
            assert!(head.contains(header), "{path} lacks {header}: {head}");
        }
        let said = head
            .lines()
            .find_map(|line| line.strip_prefix("cache-control: "));
        assert_eq!(said, cache, "{path}");
    }
}

#[tokio::test]
async fn a_program_that_looks_for_another_way_to_sign_in_is_not_given_the_page() {
    let (listener, url) = listen().await;
    let state = AppState {
        engine: start_engine().await,
        ui: Some(Arc::new(TwoFiles)),
        links: None,
    };
    tokio::spawn(havn_api::serve(listener, state, std::future::pending()));

    // An AI agent whose token is refused asks here next.
    for (method, path, status) in [
        ("POST", "/mcp", 401),
        ("GET", "/.well-known/oauth-protected-resource/mcp", 404),
        ("GET", "/.well-known/oauth-authorization-server", 404),
        ("POST", "/register", 404),
        ("HEAD", "/", 200),
    ] {
        let answer = send(&url, method, path, "", "{}").await;
        let (head, body) = split(&answer);
        assert!(
            head.starts_with(&format!("http/1.1 {status}")),
            "{path}: {head}"
        );
        assert!(!body.contains("<html>"), "{path}: {body}");
    }
}

#[tokio::test]
async fn a_push_deploys_only_when_it_says_the_right_branch() {
    let (url, engine) = start_server().await;
    let admin = havn_engine::Actor::havn();
    engine.execute(&admin, create("shop")).unwrap();
    let mut setup = deploys::Setup::new("shop");
    setup.source = deploys::Source::Repository;
    setup.repository = "https://github.com/acme/shop".into();
    engine
        .execute(&admin, Command::Deploys(deploys::Cmd::Configure { setup }))
        .unwrap();
    let hook = Command::Deploys(deploys::Cmd::NewHook { app: "shop".into() });
    let address = engine.execute(&admin, hook).unwrap().value.unwrap();
    let path = address.strip_prefix("http://localhost:7080").unwrap();
    let event = "X-GitHub-Event: push\r\n";
    let deploys = || engine.snapshot().1.deploys.len();

    // GitHub's other content type: the same JSON in a form.
    let form = |branch: &str| format!("payload=%7B%22ref%22%3A%22refs%2Fheads%2F{branch}%22%7D");
    let other = post(&url, path, event, &form("feature")).await;
    assert!(
        other.contains("A push to feature is not deployed"),
        "{other}"
    );
    assert_eq!(deploys(), 0);

    // A push that cannot be read is not taken for the right one, and the
    // answer is the same whether or not the address is a hook's.
    for path in [path, "/api/hooks/deploy/not-a-secret"] {
        let unread = post(&url, path, event, "<push/>").await;
        assert!(unread.starts_with("HTTP/1.1 400"), "{unread}");
        assert!(unread.contains("application/json"), "{unread}");
    }
    assert_eq!(deploys(), 0);

    let main = post(&url, path, event, &form("main")).await;
    assert!(main.starts_with("HTTP/1.1 202"), "{main}");
    assert_eq!(deploys(), 1);

    // CI says no event and need not say a branch.
    let plain = post(&url, path, "", "").await;
    assert!(
        plain.contains("Deploy 2 of shop waits its turn."),
        "{plain}"
    );
}

#[tokio::test]
async fn a_file_is_handed_over_once_and_only_to_whoever_asked() {
    let (url, _engine) = start_server().await;
    let client = HavnClient::new(&url).with_token(TOKEN);
    client.command(1, &create("shop")).await.unwrap().unwrap();
    let other = token(&client, "archive", TokenKind::Service, Scope::Full).await;
    let export = Command::Admin(admin::Cmd::ExportAudit {
        entries: 10,
        filter: audit::Filter::default(),
    });
    let file = client.command(2, &export).await.unwrap().unwrap().file;
    let address = file.unwrap().address;

    let ask = async |method: &str, path: &str, token: &str| {
        let who = format!("Authorization: Bearer {token}\r\n");
        send(&url, method, path, &who, "").await
    };
    let not_found = |answer: &str| {
        assert!(answer.starts_with("HTTP/1.1 404"), "{answer}");
        split(answer).1.to_owned()
    };
    let unknown = ask("GET", "/api/ui/v1/files/not-a-secret", TOKEN).await;
    let not_theirs = ask("GET", &address, &other).await;
    assert_eq!(not_found(&not_theirs), not_found(&unknown));
    let nobody = send(&url, "GET", &address, "", "").await;
    assert!(nobody.starts_with("HTTP/1.1 401"), "{nobody}");

    let looked = ask("HEAD", &address, TOKEN).await;
    assert!(looked.starts_with("HTTP/1.1 200"), "{looked}");
    assert_eq!(split(&looked).1, "");
    let fetched = ask("GET", &address, TOKEN).await;
    let (head, csv) = split(&fetched);
    for header in [
        "content-type: text/csv; charset=utf-8",
        "content-disposition: attachment; filename=\"havn-audit-",
        "cache-control: no-store",
        "x-content-type-options: nosniff",
        &format!("content-length: {}\r\n", csv.len()),
    ] {
        assert!(head.contains(header), "no {header} in {head}");
    }
    assert!(csv.contains(r#""create_app","shop","Succeeded""#), "{csv}");

    let used = ask("GET", &address, TOKEN).await;
    assert_eq!(not_found(&used), not_found(&unknown));
}

/// A host that says nothing of itself, so how full this machine is does
/// not matter.
struct Unreadable;

impl HostProbe for Unreadable {
    fn load(&self) -> Option<HostLoad> {
        None
    }

    fn survey(&self) -> Option<HostSurvey> {
        None
    }
}

#[tokio::test]
async fn a_backup_is_sent_from_its_file_and_one_that_went_is_not_found() {
    let dir = std::env::temp_dir().join(format!("havn-api-backup-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let dumps = dir.join("backups/pg-shop");
    // Larger than what is read at a time.
    let dump = "PGDMP a dump of the shop\n".repeat(10_000);
    let runtime = MockRuntime::default();
    runtime.respond_to_exec({
        let (dumps, dump) = (dumps.clone(), dump.clone());
        move |call| {
            let mut words = call.spec.command.iter();
            if let Some(file) = words.find_map(|word| word.strip_prefix("--file=/havn-backups/")) {
                std::fs::write(dumps.join(file), &dump).unwrap();
            }
            ExecReply::default()
        }
    });
    let mut config = Config::new("test-node");
    config.settle = Settle::Inline;
    config.stop_grace = Duration::ZERO;
    config.bootstrap_token = Some(TOKEN.to_owned());
    config.data_dir = Some(dir.clone());
    config.host = Host::new(Unreadable);
    let engine = Engine::start(Arc::new(runtime), Arc::new(SystemClock), config)
        .await
        .unwrap();
    let (listener, url) = listen().await;
    let state = AppState {
        engine: engine.clone(),
        ui: None,
        links: None,
    };
    tokio::spawn(havn_api::serve(listener, state, std::future::pending()));
    let client = HavnClient::new(&url).with_token(TOKEN);
    let kind = databases::Kind::Postgres;
    let made = Command::Databases(databases::Cmd::Create {
        name: "pg-shop".into(),
        kind,
        version: kind.versions()[0].into(),
        node: "test-node".into(),
        memory_mib: 512,
        disk_gib: 5,
        nightly: false,
        link: String::new(),
    });
    let by_hand = Command::Databases(databases::Cmd::Backup {
        name: "pg-shop".into(),
    });
    let mut database = None;
    for (id, command) in [(1, made), (2, by_hand)] {
        client.command(id, &command).await.unwrap().unwrap();
        for _ in 0..200 {
            engine.tick().await;
            database = engine.snapshot().1.databases.get("pg-shop").cloned();
            if database.as_ref().is_some_and(|d| d.operation.is_none()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    let database = database.unwrap();
    let done = database.backups.iter().find(|b| b.state.is_done());
    let backup = done.unwrap_or_else(|| panic!("{database:?}")).id;

    let download = Command::Databases(databases::Cmd::Download {
        name: "pg-shop".into(),
        backup,
    });
    let who = format!("Authorization: Bearer {TOKEN}\r\n");
    let mut fetched = Vec::new();
    for id in 3..5 {
        let file = client.command(id, &download).await.unwrap().unwrap().file;
        if id == 4 {
            std::fs::remove_dir_all(&dumps).unwrap();
        }
        fetched.push(send(&url, "GET", &file.unwrap().address, &who, "").await);
    }
    let (head, body) = split(&fetched[0]);
    assert!(head.starts_with("http/1.1 200"), "{head}");
    assert!(
        head.contains(&format!("content-length: {}\r\n", dump.len())),
        "{head}"
    );
    assert!(
        head.contains(&format!("filename=\"pg-shop-{backup}.dump\"")),
        "{head}"
    );
    assert!(body == dump, "{} bytes arrived", body.len());
    assert!(fetched[1].starts_with("HTTP/1.1 404"), "{}", fetched[1]);
    let _ = std::fs::remove_dir_all(&dir);
}

//! The CLI's client commands, run as the executable they are, against a
//! server on the mock runtime.

#![allow(clippy::unwrap_used)] // test code; clippy only exempts `#[test]` functions

mod support;

use std::path::PathBuf;
use std::process::Command as Process;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::stream::{self, StreamExt as _};
use havn_api::AppState;
use havn_api_types::paths;
use havn_engine::builds::Pieces;
use havn_engine::notify::{Failure, Mail, MailAccount, Sent};
use havn_engine::{
    Actor, Arrival, Clock, Config, Engine, GitRemote, Notifier, Proof, Settle, Updater, Updates,
};
use havn_runtime_api::{LogSource, MountSource};
use havn_runtime_mock::{ExecCall, ExecReply, MockRuntime};
use havn_types::Timestamp;
use havn_ui_contract::clock::Zone;
use havn_ui_contract::data::admin::{Cmd as AdminCmd, Scope, TokenKind};
use havn_ui_contract::data::alerts::channels::ChannelKind;
use havn_ui_contract::data::system::Cmd::SetRule;
use havn_ui_contract::data::system::{Available, Rule};
use havn_ui_contract::data::{Command, alerts, apps, databases, deploys, work};
use support::{dir, free_port, object_store};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

const TOKEN: &str = "test-token";
const DUMP: &str = "PGDMP what the shop holds";

/// Time that passes a second at every tick, however soon they follow each
/// other.
struct Fast(AtomicI64);

impl Clock for Fast {
    fn now(&self) -> Timestamp {
        Timestamp::from_millis(self.0.load(Ordering::SeqCst))
    }
}

/// Delivers everything but what goes to a host called down, and never says
/// what became of it when the host is called silent.
#[derive(Debug)]
struct Receivers;

impl Notifier for Receivers {
    fn post_json<'a>(&'a self, _channel: ChannelKind, url: &'a str, _body: &'a str) -> Sent<'a> {
        Box::pin(async move {
            if url.contains("//silent") {
                std::future::pending::<()>().await;
            }
            if url.contains("//down") {
                return Err(Failure::Channel("it could not be reached".to_owned()));
            }
            Ok(())
        })
    }

    fn send_mail<'a>(&'a self, _account: &'a MailAccount, _mail: &'a Mail) -> Sent<'a> {
        Box::pin(async { Ok(()) })
    }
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

struct Server {
    url: String,
    engine: Engine,
    mock: MockRuntime,
    /// No time passes while a test holds this, so nothing goes on.
    time: Arc<tokio::sync::Mutex<()>>,
}

impl Server {
    /// A server with an app called shop.
    async fn start() -> Self {
        Self::start_with(|_| {}).await
    }

    /// The same, that keeps itself up to date as `updates` says.
    async fn updating(updates: Updates) -> Self {
        Self::start_with(|config| config.updates = updates).await
    }

    /// The same, started with what `edit` sets.
    async fn start_with(edit: impl FnOnce(&mut Config)) -> Self {
        let mut config = Config::new("local");
        config.settle = Settle::Inline;
        config.stop_grace = Duration::ZERO;
        config.bootstrap_token = Some(TOKEN.to_owned());
        config.notifier = Some(Arc::new(Receivers));
        config.git = Some(Arc::new(NoRepositories));
        edit(&mut config);
        let mock = MockRuntime::default();
        let clock = Arc::new(Fast(AtomicI64::new(1_797_695_880_000)));
        let engine = Engine::start(Arc::new(mock.clone()), clock.clone(), config)
            .await
            .unwrap();
        let state = AppState {
            engine: engine.clone(),
            ui: None,
            links: None,
        };
        engine.ready();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(havn_api::serve(listener, state, std::future::pending()));
        let time = Arc::<tokio::sync::Mutex<()>>::default();
        tokio::spawn({
            let (engine, time) = (engine.clone(), time.clone());
            async move {
                loop {
                    let passes = time.lock().await;
                    clock.0.fetch_add(1_000, Ordering::SeqCst);
                    engine.tick().await;
                    drop(passes);
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            }
        });
        let server = Self {
            url,
            engine,
            mock,
            time,
        };
        server.execute(apps::Cmd::Create {
            name: "shop".into(),
        });
        server
    }

    fn execute(&self, command: impl Into<Command>) -> Option<String> {
        let done = self.engine.execute(&Actor::havn(), command.into());
        done.unwrap().value
    }

    /// The secret of a new token.
    fn token(&self, name: &str, scope: Scope) -> String {
        let command = AdminCmd::CreateToken {
            name: name.into(),
            kind: TokenKind::Ci,
            scope,
            days: None,
        };
        self.execute(command).unwrap()
    }

    /// Runs `havn` with `args` as `token`.
    async fn havn(&self, token: &str, args: &[&str]) -> Result<String, String> {
        havn(&self.url, token, args).await
    }

    /// Runs `havn` with `args` until what it says is `wanted`.
    async fn until(
        &self,
        args: &[&str],
        wanted: impl Fn(&Result<String, String>) -> bool,
    ) -> Result<String, String> {
        for _ in 0..120 {
            let said = self.havn(TOKEN, args).await;
            if wanted(&said) {
                return said;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("{args:?} never said what was waited for");
    }

    /// The address of a proxy in front of the server. `meddle` is shown all
    /// that is sent through it; what it returns is answered in the server's
    /// place, and the connection closed.
    async fn proxy(
        &self,
        meddle: impl Fn(&str) -> Option<&'static str> + Send + Sync + 'static,
    ) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let address = self.url.strip_prefix("http://").unwrap().to_owned();
        let meddle = Arc::new(meddle);
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let server = TcpStream::connect(&address).await.unwrap();
                let meddle = meddle.clone();
                tokio::spawn(async move { relay(client, server, &*meddle).await });
            }
        });
        url
    }

    /// Whether the audit log has an entry about `action`.
    fn has_entry(&self, action: &str) -> bool {
        let audit = self.engine.snapshot().1.audit;
        audit.iter().any(|entry| entry.action == action)
    }

    fn live(&self) -> Option<u32> {
        self.engine.snapshot().1.app("shop").unwrap().live
    }
}

/// Runs `havn` with `args` against `url` as `token`: what it printed, or
/// the error it failed with.
async fn havn(url: &str, token: &str, args: &[&str]) -> Result<String, String> {
    let mut process = Process::new(env!("CARGO_BIN_EXE_havn"));
    process
        .args(args)
        .env("HAVN_URL", url)
        .env("HAVN_TOKEN", token);
    let output = tokio::task::spawn_blocking(move || process.output().unwrap())
        .await
        .unwrap();
    let text = |bytes: Vec<u8>| String::from_utf8(bytes).unwrap();
    if output.status.success() {
        Ok(text(output.stdout))
    } else {
        Err(text(output.stderr))
    }
}

/// Passes on what `client` and `server` say to each other until one of them
/// is done, or `meddle` answers for the server.
async fn relay(
    mut client: TcpStream,
    mut server: TcpStream,
    meddle: &impl Fn(&str) -> Option<&'static str>,
) {
    let (mut asked, mut answered) = (vec![0; 65_536], vec![0; 65_536]);
    loop {
        tokio::select! {
            read = client.read(&mut asked) => {
                let Ok(read @ 1..) = read else { return };
                if let Some(answer) = meddle(&String::from_utf8_lossy(&asked[..read])) {
                    let _ = client.write_all(answer.as_bytes()).await;
                    return;
                }
                server.write_all(&asked[..read]).await.unwrap();
            }
            read = server.read(&mut answered) => {
                let Ok(read @ 1..) = read else { return };
                let _ = client.write_all(&answered[..read]).await;
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_token_for_one_app_deploys_it_and_waits_for_the_outcome() {
    let server = Server::start().await;
    let token = server.token("ci-shop", Scope::Deploy(vec!["shop".into()]));

    let deploy = |image| ["deploy", "shop", "--image", image, "--wait"];
    let said = server
        .havn(&token, &deploy("ghcr.io/acme/shop:1.0"))
        .await
        .unwrap();
    assert!(said.contains("Deploy 1 of shop started."), "{said}");
    assert!(said.contains("Running ghcr.io/acme/shop:1.0."), "{said}");
    assert_eq!(said.matches("v1 is live.").count(), 1, "{said}");
    assert_eq!(server.live(), Some(1));

    let again = server.havn(&token, &deploy("ghcr.io/acme/shop:1.0")).await;
    assert!(
        !again.unwrap().contains("Saved."),
        "the set-up did not change, so it is not sent"
    );
    let next = server.havn(&token, &deploy("ghcr.io/acme/shop:2.0")).await;
    assert!(next.unwrap().contains("v3 is live."));

    let other = ["deploy", "shop", "--git", "https://github.com/acme/shop"];
    let refused = server.havn(&token, &other).await.unwrap_err();
    assert!(
        refused.contains("which repository it comes from is a person's to change"),
        "{refused}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deploy_that_fails_fails_the_command_that_waited() {
    let server = Server::start().await;
    let deploy = ["deploy", "shop", "--git", "https://github.com/acme/shop"];
    server.havn(TOKEN, &deploy).await.unwrap();
    let mut waiting = deploy.to_vec();
    waiting.push("--wait");
    let error = server.havn(TOKEN, &waiting).await.unwrap_err();
    assert!(
        error.contains("deploy 2 of shop failed: ") && error.contains("it was not found"),
        "{error}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wait_goes_on_when_havn_cannot_be_reached_for_a_moment() {
    let server = Server::start().await;
    let asked = AtomicU32::new(0);
    let proxy = server.proxy(move |sent| {
        if !sent.contains(paths::EVENTS) {
            return None;
        }
        match asked.fetch_add(1, Ordering::SeqCst) {
            0 => Some(
                "HTTP/1.1 502 Bad Gateway\r\ncontent-length: 11\r\nconnection: close\r\n\r\nBad gateway",
            ),
            1 => Some(""),
            _ => None,
        }
    });
    let deploy = [
        "deploy",
        "shop",
        "--image",
        "ghcr.io/acme/shop:1.0",
        "--wait",
    ];
    let said = havn(&proxy.await, TOKEN, &deploy).await.unwrap();
    assert!(said.contains("v1 is live."), "{said}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wait_is_for_its_own_deploy_and_not_for_another_job_s() {
    let server = Server::start().await;
    let token = server.token("ci-shop", Scope::Deploy(vec!["shop".into()]));
    let engine = server.engine.clone();
    let job = engine
        .authenticate(Proof::Bearer(&token), &Arrival::default())
        .unwrap();
    // The other job has the same token, and its deploy comes just before.
    let proxy = server.proxy(move |sent| {
        if sent.contains("\"Start\"") {
            let start = deploys::Cmd::Start {
                app: "shop".into(),
                source: "image ghcr.io/acme/shop:1.0".into(),
                anyway: false,
            };
            engine.execute(&job, start.into()).unwrap();
        }
        None
    });
    let deploy = [
        "deploy",
        "shop",
        "--image",
        "ghcr.io/acme/shop:2.0",
        "--wait",
    ];
    let said = havn(&proxy.await, &token, &deploy).await.unwrap();
    assert!(said.contains("Deploy 2 of shop waits its turn."), "{said}");
    assert!(said.contains("v2 is live."), "{said}");
    assert!(!said.contains("v1 is live."), "{said}");
}

/// Plays the programs in a PostgreSQL container: what dumps it writes [`DUMP`].
fn postgres(call: &ExecCall) -> ExecReply {
    let command = &call.spec.command;
    if command[0] == "pg_dump" || command.iter().any(|word| word.contains("pg_dumpall")) {
        let folder = call.mounts.iter().find_map(|mount| match &mount.source {
            MountSource::HostPath(path) if mount.target == "/havn-backups" => {
                Some(PathBuf::from(path))
            }
            _ => None,
        });
        let folder = folder.unwrap();
        let words = command.iter();
        for (_, name) in words.filter_map(|word| word.split_once("/havn-backups/")) {
            std::fs::write(folder.join(name), DUMP).unwrap();
        }
    }
    ExecReply {
        code: 0,
        stdout: b"1\n".to_vec(),
        stderr: Vec::new(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_backup_is_downloaded_also_when_only_the_target_has_it() {
    let data = dir("client-download");
    let elsewhere = object_store("client-download-elsewhere").await;
    let server = Server::start_with(|config| {
        config.data_dir = Some(data.clone());
        config.remote = Some(Arc::new(havn_remote::Carrier::default()));
    })
    .await;
    server.mock.respond_to_exec(postgres);
    server.execute(databases::Cmd::Create {
        name: "pg-shop".into(),
        kind: databases::Kind::Postgres,
        version: databases::Kind::Postgres.versions()[0].into(),
        node: "local".into(),
        memory_mib: 1_024,
        disk_gib: 5,
        nightly: true,
        link: String::new(),
    });
    let to = ["db:copy-to", "s3://backups/data", "--user", "KEY"];
    let to = [
        &to[..],
        &["--secret", "the-secret", "--endpoint", &elsewhere],
    ]
    .concat();
    server.havn(TOKEN, &to).await.unwrap();
    let copied = |said: &Result<String, String>| {
        let said = said.as_ref();
        said.is_ok_and(|said| said.contains("s3://backups/data"))
    };
    let backups = ["db:backups", "pg-shop"];
    server.until(&backups, copied).await.unwrap();
    let backup = server.engine.snapshot().1.databases.list[0].backups[0].id;
    let id = backup.to_string();
    let here = data.join(format!("backups/pg-shop/{id}.dump"));
    std::fs::remove_file(&here).unwrap();

    let file = dir("client-downloaded").join("shop.dump");
    let download = ["db:download", "pg-shop", "--to", file.to_str().unwrap()];
    let download = |id: &str| [&download[..], &["--backup", id]].concat().join("\n");
    let run = async |id: &str| {
        let args = download(id);
        let args: Vec<&str> = args.split('\n').collect();
        server.havn(TOKEN, &args).await
    };
    let said = run(&id).await.unwrap();
    assert!(
        said.starts_with(&format!("Wrote backup {id} to ")),
        "{said}"
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), DUMP);
    let again = run(&id).await.unwrap_err();
    assert!(again.contains("is there already"), "{again}");
    std::fs::remove_file(&file).unwrap();
    let unknown = run("99").await.unwrap_err();
    assert!(unknown.contains("99"), "{unknown}");
    assert!(!file.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn what_is_asked_of_a_database_is_said_and_so_is_how_it_ended() {
    let server = Server::start_with(|config| {
        config.data_dir = Some(dir("client-restore-test"));
    })
    .await;
    server.mock.respond_to_exec(postgres);
    server.execute(databases::Cmd::Create {
        name: "pg-shop".into(),
        kind: databases::Kind::Postgres,
        version: databases::Kind::Postgres.versions()[0].into(),
        node: "local".into(),
        memory_mib: 1_024,
        disk_gib: 5,
        nightly: true,
        link: String::new(),
    });
    let ends = async |with: &str| {
        let backups = ["db:backups", "pg-shop"];
        let has =
            |said: &Result<String, String>| said.as_ref().is_ok_and(|said| said.contains(with));
        server.until(&backups, has).await.unwrap()
    };
    ends("pg-shop is ready.").await;
    let list = server.havn(TOKEN, &["db:list"]).await.unwrap();
    assert!(!list.contains("passed "), "{list}");

    let said = async |args: &[&str]| server.havn(TOKEN, args).await.unwrap();
    let id = server.engine.snapshot().1.databases.list[0].backups[0].id;
    let test = said(&["db:restore-test", "pg-shop"]).await;
    assert_eq!(
        test.trim_end(),
        "Restoring the newest backup of pg-shop into a throwaway copy. `havn db:backups pg-shop` says how far that is and how it ends."
    );
    let shown = ends("restores cleanly.").await;
    assert!(!shown.contains("the restore test of"), "said once: {shown}");
    let list = said(&["db:list"]).await;
    assert!(list.contains("passed "), "{list}");

    let backup = said(&["db:backup", "pg-shop"]).await;
    assert!(backup.starts_with("Backing up pg-shop. "), "{backup}");
    let shown = ends(&format!("Backup {} is done.", id + 1)).await;
    let tested = format!(": the restore test of backup {id}: The restored copy answered");
    assert!(shown.contains(&tested), "{shown}");

    let over = id.to_string();
    let over = [
        "db:restore",
        "pg-shop",
        "--backup",
        &over,
        "--over-live",
        "--yes",
    ];
    let over = said(&over).await;
    let begun = format!("Putting backup {id} over pg-shop. ");
    assert!(over.starts_with(&begun), "{over}");
    ends("pg-shop now holds what it held on").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_upgrade_is_checked_done_and_waited_for() {
    let server = Server::start_with(|config| {
        config.data_dir = Some(dir("client-upgrade"));
    })
    .await;
    server.mock.respond_to_exec(postgres);
    let versions = databases::Kind::Postgres.versions();
    let (to, from) = (versions[0], versions[1]);
    server.execute(databases::Cmd::Create {
        name: "pg-shop".into(),
        kind: databases::Kind::Postgres,
        version: from.into(),
        node: "local".into(),
        memory_mib: 1_024,
        disk_gib: 5,
        nightly: true,
        link: String::new(),
    });
    let ready = |said: &Result<String, String>| said.as_ref().is_ok_and(|said| said.contains("Z"));
    server.until(&["db:list"], ready).await.unwrap();

    let check = async |to: &str| {
        let check = ["db:upgrade-check", "pg-shop", "--to", to];
        server.havn(TOKEN, &check).await
    };
    let said = check("9.6").await.unwrap_err();
    assert!(said.contains("9.6 is not a newer version"), "{said}");
    let said = check(to).await.unwrap();
    assert!(said.contains("Nothing stands in the way"), "{said}");

    let upgrade = ["db:upgrade", "pg-shop", "--to", to];
    let said = server.havn(TOKEN, &upgrade).await.unwrap_err();
    assert!(said.contains("add --yes to do it"), "{said}");
    let upgrade = [&upgrade[..], &["--yes"]].concat();
    let said = server.havn(TOKEN, &upgrade).await.unwrap();
    let now = format!("pg-shop runs PostgreSQL {to} now.");
    assert!(said.contains(&now), "{said}");
    let backups = server.havn(TOKEN, &["db:backups", "pg-shop"]).await;
    assert!(backups.unwrap().contains(from));
    let said = server.havn(TOKEN, &upgrade).await.unwrap_err();
    assert!(said.contains("is not a newer version"), "{said}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_backup_of_havn_itself_is_waited_for_and_says_when_it_failed() {
    let data = dir("client-own");
    let elsewhere = object_store("client-own-elsewhere").await;
    let server = Server::start_with(|config| {
        config.data_dir = Some(data);
        config.remote = Some(Arc::new(havn_remote::Carrier::default()));
    })
    .await;
    let target = async |secret: &str| {
        let to = ["backup:target", "s3://backups/own", "--user", "KEY"];
        let login = ["--secret", secret, "--endpoint", &elsewhere];
        let to = [&to[..], &login[..]].concat();
        server.havn(TOKEN, &to).await.unwrap();
        // The one that setting it began may still run.
        let runs = |said: &Result<String, String>| {
            let said = said.as_ref().err();
            said.is_some_and(|said| said.contains("has been running since"))
        };
        server.until(&["backup:now"], |said| !runs(said)).await
    };
    let said = target("the-secret").await.unwrap();
    assert!(said.contains("Backed up to s3://backups/own: "), "{said}");
    let error = target("a wrong one").await.unwrap_err();
    assert!(
        error.contains("the secret does not belong to the access key. Nothing was copied."),
        "{error}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restored_havn_takes_over_when_the_operator_says_so() {
    let data = dir("client-take-over");
    std::fs::create_dir_all(&data).unwrap();
    // As `havn restore` leaves it.
    let mark = r#"{"at":1797694200000,"from":"havn-backup-20261219T140000Z.havnbak"}"#;
    std::fs::write(data.join("restored.json"), mark).unwrap();
    let server = Server::start_with(|config| config.data_dir = Some(data)).await;
    let token = server.token("ops", Scope::Full);

    let take_over = ["backup:take-over", "--yes"];
    let refused = server.havn(&token, &take_over).await.unwrap_err();
    assert!(refused.contains("a person sees to it"), "{refused}");
    let unsure = server.havn(TOKEN, &take_over[..1]).await.unwrap_err();
    assert!(unsure.contains("add --yes"), "{unsure}");
    assert!(server.engine.snapshot().1.system.holds_back());
    server.havn(TOKEN, &take_over).await.unwrap();
    assert!(!server.engine.snapshot().1.system.holds_back());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_command_that_waits_for_a_person_fails() {
    let server = Server::start().await;
    let token = server.token("ops", Scope::Full);
    for (args, request) in [
        (&["rollback", "shop", "v1"][..], 1),
        (&["ps:stop", "shop"], 2),
        // Asked again, it still waits.
        (&["ps:stop", "shop"], 2),
        (&["apps:destroy", "shop", "--yes"], 3),
    ] {
        let error = server.havn(&token, args).await.unwrap_err();
        let waits = format!(
            "Waiting for a person to approve it, as request {request}. Nothing was done yet."
        );
        assert!(error.contains(&waits), "{error}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_person_who_decides_reads_why_a_command_was_sent() {
    let server = Server::start().await;
    let token = server.token("ops", Scope::Full);
    let why = "Eingin brúkar tað longur.\nHon er flutt.";
    // Before the command or after it.
    for args in [
        &["--reason", why, "ps:stop", "shop"][..],
        &["apps:destroy", "shop", "--yes", "--reason", why],
    ] {
        let error = server.havn(&token, args).await.unwrap_err();
        assert!(error.contains("Waiting for a person"), "{error}");
    }
    let requests = server.engine.snapshot().1.admin.requests;
    assert_eq!(requests.len(), 2);
    for request in requests {
        assert_eq!(request.reason, "Eingin brúkar tað longur. Hon er flutt.");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_cannot_be_asked_is_told_about_once() {
    let url = format!("http://127.0.0.1:{}", free_port());
    let error = havn(&url, TOKEN, &["apps:list"]).await.unwrap_err();
    assert!(
        error.starts_with("error: cannot talk to the Havn server: "),
        "{error}"
    );
    assert_eq!(error.matches("error sending request").count(), 1, "{error}");

    for url in ["havn.example.com", "127.0.0.1:7080", ""] {
        let error = havn(url, TOKEN, &["apps:list"]).await.unwrap_err();
        assert!(error.contains("begins with http:// or https://"), "{error}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_token_havn_does_not_know_is_an_error_and_not_an_empty_installation() {
    let server = Server::start().await;
    for args in [&["apps:list"][..], &["fleet"], &["logs", "shop"]] {
        let error = server.havn("revoked", args).await.unwrap_err();
        assert!(error.contains("Havn does not know this token"), "{error}");
        let error = server.havn("", args).await.unwrap_err();
        assert!(error.contains("no token was given"), "{error}");
    }
    let list = server.havn(TOKEN, &["apps:list"]).await.unwrap();
    assert!(list.contains("shop"), "{list}");
}

#[tokio::test(flavor = "multi_thread")]
async fn what_a_scan_found_is_printed_and_fails_a_deploy_that_is_waited_for() {
    let server = Server::start().await;
    let v1 = [
        "deploy",
        "shop",
        "--image",
        "ghcr.io/acme/shop:1.0",
        "--wait",
    ];
    server.havn(TOKEN, &v1).await.unwrap();
    let said = server.havn(TOKEN, &["release:scan", "shop"]).await.unwrap();
    assert!(
        said.starts_with("The image of v1 was not scanned."),
        "{said}"
    );

    let rule = Rule::CriticalFindings;
    server.execute(SetRule { rule, on: true });
    server.mock.respond_to_exec(|_| ExecReply {
        stdout: br#"{"SchemaVersion": 2, "Metadata": {"OS": {"Family": "alpine", "Name": "3.9.6", "EOSL": true}}, "Results": [{
            "Target": "alpine 3.9.6",
            "Class": "os-pkgs",
            "Vulnerabilities": [{"VulnerabilityID": "CVE-1", "PkgName": "openssl",
                "InstalledVersion": "3.1.4", "FixedVersion": "3.1.5", "Severity": "CRITICAL"}]
        }]}"#
            .to_vec(),
        ..ExecReply::default()
    });
    let v2 = [
        "deploy",
        "shop",
        "--image",
        "ghcr.io/acme/shop:2.0",
        "--wait",
    ];
    let error = server.havn(TOKEN, &v2).await.unwrap_err();
    let hole = "Critical: CVE-1 in openssl 3.1.4, fixed in 3.1.5";
    assert!(
        error.contains("There is a critical hole in the image"),
        "{error}"
    );
    for release in [
        &["release:scan", "shop"][..],
        &["release:scan", "shop", "v2"],
    ] {
        let said = server.havn(TOKEN, release).await.unwrap();
        assert!(
            said.contains("No secrets of a known kind. Known holes: 1 critical. alpine 3.9.6 gets no security updates any more"),
            "{said}"
        );
        assert!(said.lines().any(|line| line == hole), "{said}");
    }
    let none = ["release:scan", "shop", "v9"];
    let error = server.havn(TOKEN, &none).await.unwrap_err();
    assert!(error.contains("shop has no release v9."), "{error}");
}

/// The operator gets people in without a browser that is signed in.
#[tokio::test(flavor = "multi_thread")]
async fn people_are_invited_and_linked_from_the_command_line() {
    let server = Server::start_with(|config| config.dev_sign_in = Some("key".into())).await;
    let arrival = Arrival::default();
    server.engine.dev_sign_in("key", &arrival).unwrap();
    let list = || server.havn(TOKEN, &["people:list"]);
    let listed = list().await.unwrap();
    assert!(
        listed.contains("Developer  developer@localhost  last active 20"),
        "{listed}"
    );

    // The link for whoever it is, alone on its line.
    let link_in = |said: &str| {
        let line = said.lines().last().unwrap().to_owned();
        assert!(line.starts_with("http://localhost:7080/#link="), "{said}");
        line
    };
    let invited = ["people:invite", "Oli@Example.net"];
    let said = server.havn(TOKEN, &invited).await.unwrap();
    assert!(said.contains("Invited oli@example.net."), "{said}");
    let first = link_in(&said);
    let listed = list().await.unwrap();
    assert!(
        listed.contains("oli@example.net      link from bootstrap, until 20"),
        "{listed}"
    );

    let link = |email| {
        let server = &server;
        async move { server.havn(TOKEN, &["people:link", email]).await }
    };
    let said = link("oli@example.net").await.unwrap();
    assert!(said.contains("The old link no longer works."), "{said}");
    assert_ne!(link_in(&said), first);
    let said = link("developer@localhost").await.unwrap();
    assert!(
        said.contains("Give this link to Developer, to make another passkey"),
        "{said}"
    );
    link_in(&said);
    let error = link("nobody@example.com").await.unwrap_err();
    assert!(
        error.contains("havn people:invite nobody@example.com"),
        "{error}"
    );

    // No other token may, whatever its scope.
    let full = server.token("ops", Scope::Full);
    for args in [invited, ["people:link", "developer@localhost"]] {
        let error = server.havn(&full, &args).await.unwrap_err();
        assert!(
            error.contains("a token never changes who may sign in"),
            "{error}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_everyday_commands_do_what_the_buttons_do() {
    let server = Server::start().await;
    for image in ["ghcr.io/acme/shop:1.0", "ghcr.io/acme/shop:2.0"] {
        let deploy = ["deploy", "shop", "--image", image, "--wait"];
        server.havn(TOKEN, &deploy).await.unwrap();
    }

    let container = &server.mock.labelled("havn.container", "shop-web-r2-0")[0];
    server
        .mock
        .write_log(container, LogSource::Stdout, "GET /cart 200")
        .unwrap();
    let mut tries = 0..200;
    loop {
        let logs = server.havn(TOKEN, &["logs", "shop"]).await.unwrap();
        if logs.contains("shop-web-r2-0  GET /cart 200") {
            break;
        }
        assert!(tries.next().is_some(), "{logs}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let error = server.havn(TOKEN, &["logs", "blog"]).await.unwrap_err();
    assert!(error.contains("There is no app called blog."), "{error}");

    for (args, answer) in [
        (&["ps:restart", "shop", "web"][..], "Restarting web."),
        (
            &["ps:stop", "shop"],
            "Stopping shop. Its releases are kept.",
        ),
        (&["ps:start", "shop"], "Starting shop."),
        (
            &["rollback", "shop", "v1"],
            "Rolling shop back to v1 as deploy 3.",
        ),
    ] {
        let said = server.havn(TOKEN, args).await.unwrap();
        assert_eq!(said.trim_end(), answer);
    }

    let migrate = "echo moved the tables && exit 0";
    for (args, answer) in [
        (
            &["release:command", "shop"][..],
            "No release command is set for shop.",
        ),
        (
            &["release:command", "shop", migrate],
            "Saved. From the next deploy on, it runs once with each deploy that brings new code, before anything goes live.",
        ),
        (&["release:command", "shop"], migrate),
        (
            &["release:stop-first", "shop"],
            "Off: the new containers of shop start beside the old ones.",
        ),
        (
            &["release:stop-first", "shop", "on"],
            "Saved. From the next deploy on, the old containers stop before the new ones start.",
        ),
        (
            &["release:stop-first", "shop"],
            "On: each deploy of shop stops the old containers before it starts the new ones.",
        ),
        (
            &["release:stop-first", "shop", "off"],
            "Saved. From the next deploy on, the new containers start beside the old ones.",
        ),
    ] {
        let said = server.havn(TOKEN, args).await.unwrap();
        assert_eq!(said.trim_end(), answer);
    }
    let deploy = ["deploy", "shop", "--image", "shop:3.0", "--wait"];
    let said = server.havn(TOKEN, &deploy).await.unwrap();
    assert!(said.contains("\nmoved the tables\n"), "{said}");
    server
        .havn(TOKEN, &["release:command", "shop", ""])
        .await
        .unwrap();

    // Each is a deploy, which the next has to wait for.
    let settled = async || {
        while server.engine.snapshot().1.active_deploy("shop").is_some() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let error = server.havn(TOKEN, &["ps:remove", "shop", "worker"]).await;
    assert!(error.unwrap_err().contains("add --yes to do it"));
    for (args, answer) in [
        (
            &["ps:add", "shop", "worker", "bin/worker --all"][..],
            "Added worker. It starts with deploy 5.",
        ),
        (
            &["ps:command", "shop", "web", "bin/server"],
            "Saved. Replicas with the new command start beside the old ones as deploy 6.",
        ),
    ] {
        settled().await;
        let said = server.havn(TOKEN, args).await.unwrap();
        assert_eq!(said.trim_end(), answer);
    }
    settled().await;
    let list = server.havn(TOKEN, &["ps:list", "shop"]).await.unwrap();
    for part in ["bin/worker --all", "bin/server", "1 (1 to 6)", "512 MiB"] {
        assert!(list.contains(part), "{part}: {list}");
    }
    for mount in ["/var/data", "/var/other"] {
        let add = ["volumes:add", "shop", "web", mount, "--size", "1"];
        let said = server.havn(TOKEN, &add).await.unwrap();
        assert!(
            said.starts_with(&format!(
                "Added the volume shop{}-",
                mount.replace('/', "-")
            )),
            "{said}"
        );
    }
    let volumes = server.engine.snapshot().1.config.get("shop").volumes;
    let [data, other] = [&volumes[0].name, &volumes[1].name].map(String::as_str);
    let list = server.havn(TOKEN, &["volumes:list", "shop"]).await.unwrap();
    assert!(
        list.contains("/var/data") && list.contains("not measured yet of 1 GiB"),
        "{list}"
    );
    let remove = ["volumes:remove", "shop", data];
    let error = server.havn(TOKEN, &remove).await.unwrap_err();
    assert!(
        error.contains("Havn has no backup of it. Add --yes to do it"),
        "{error}"
    );
    let remove = ["volumes:remove", "shop", data, "--yes"];
    let said = server.havn(TOKEN, &remove).await.unwrap();
    assert_eq!(
        said.trim_end(),
        format!("Deleting the volume {data} and what is on it.")
    );

    let remove = ["ps:remove", "shop", "worker", "--yes"];
    let said = server.havn(TOKEN, &remove).await.unwrap();
    assert_eq!(
        said.trim_end(),
        "Removed worker. Its replicas stop with deploy 7."
    );

    let error = server.havn(TOKEN, &["apps:destroy", "shop"]).await;
    let error = error.unwrap_err();
    assert!(
        error.contains(&format!(
            "deletes it with its releases, variables, domains, jobs, logs and pushed code. Everything on its volume {other} is deleted too. Havn has no backup of it. Add --yes to do it"
        )),
        "{error}"
    );
    assert!(server.engine.snapshot().1.app("shop").is_some());
    settled().await;
    let destroy = ["apps:destroy", "shop", "--yes"];
    server.havn(TOKEN, &destroy).await.unwrap();
    assert!(server.engine.snapshot().1.app("shop").is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn variables_are_saved_first_and_live_once_they_are_released() {
    let server = Server::start().await;
    let ours = |args: &[&str]| {
        let args: Vec<String> = args.iter().map(|&arg| arg.to_owned()).collect();
        let server = &server;
        async move {
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            server.havn(TOKEN, &args).await
        }
    };
    let deploy = ["deploy", "shop", "--image", "ghcr.io/acme/shop:1.0"];
    ours(&[&deploy[..], &["--wait"]].concat()).await.unwrap();

    // A secret comes from a file, or is piped in, and is never shown.
    let error = ours(&["variables:set", "shop", "API_KEY=hush-1"]).await;
    let error = error.unwrap_err();
    assert!(error.contains("Give the name alone"), "{error}");
    assert!(!error.contains("hush"), "{error}");
    let folder = dir("client-variables");
    let file = folder.join("key.txt");
    // As Windows PowerShell writes it.
    std::fs::write(&file, "\u{feff}hush-2\nhush-3\r\n").unwrap();
    let file = file.to_str().unwrap();
    let set = ["variables:set", "shop", "API_KEY", "--file", file];
    let mut said = ours(&set).await.unwrap();
    let set = ["variables:set", "shop", "GREETING=Hello", "LOG_LEVEL=debug"];
    said += &ours(&set).await.unwrap();
    assert!(said.contains("havn variables:release shop"), "{said}");
    let set = ["variables:set", "shop", "PIN", "--secret"];
    said += &piped(&server.url, &set, "hush-4\n").await;
    said += &ours(&["variables:list", "shop"]).await.unwrap();
    assert!(said.contains("set to a new secret"), "{said}");
    assert!(said.contains("set to Hello"), "{said}");

    let config = || server.engine.snapshot().1.config.get("shop");
    assert!(config().variable("API_KEY").is_none(), "nothing is live");
    assert_eq!(server.live(), Some(1));
    let release = ["variables:release", "shop", "--wait"];
    said += &ours(&release).await.unwrap();
    assert_eq!(server.live(), Some(2));
    assert!(config().variable("API_KEY").unwrap().secret);
    assert!(config().variable("PIN").unwrap().secret);
    assert_eq!(config().variable("GREETING").unwrap().value, "Hello");
    let container = &server.mock.labelled("havn.container", "shop-web-r2-0")[0];
    let given = server.mock.spec(container).unwrap().env;
    assert_eq!(given["API_KEY"], "hush-2\nhush-3", "as in the file");
    assert_eq!(given["PIN"], "hush-4");

    // Set to what it is, nothing waits. Removing waits as setting does.
    let same = ours(&["variables:set", "shop", "GREETING=Hello"]).await;
    let same = same.unwrap();
    assert!(same.contains("nothing waits"), "{same}");
    let removed = ours(&["variables:remove", "shop", "LOG_LEVEL"]).await;
    said += &removed.unwrap();
    assert!(config().variable("LOG_LEVEL").is_some());
    said += &ours(&["variables:list", "shop"]).await.unwrap();
    said += &ours(&release).await.unwrap();
    assert!(config().variable("LOG_LEVEL").is_none());
    assert!(!said.contains("hush"), "{said}");

    let error = ours(&release).await.unwrap_err();
    assert!(!error.is_empty());
    let error = ours(&["variables:list", "blog"]).await.unwrap_err();
    assert!(error.contains("There is no app called blog."), "{error}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_runs_when_the_command_line_says() {
    let server = Server::start().await;
    let deploy = ["deploy", "shop", "--image", "ghcr.io/acme/shop:1.0"];
    let deploy = [&deploy[..], &["--wait"]].concat();
    server.havn(TOKEN, &deploy).await.unwrap();
    let run = ["jobs:run", "shop", "nightly"];
    let error = server.havn(TOKEN, &run).await.unwrap_err();
    assert!(error.contains("no job called nightly"), "{error}");
    let spec = work::JobSpec {
        name: "nightly".into(),
        command: "bin/export".into(),
        cron: "0 3 1 1 *".into(),
        zone: Zone::Utc,
        overlap: work::Overlap::Skip,
        timeout_minutes: 10,
        retries: 0,
        alert: false,
        catch_up: false,
    };
    server.execute(work::Cmd::SaveJob {
        app: "shop".into(),
        original: None,
        spec,
    });
    server.havn(TOKEN, &run).await.unwrap();
    assert!(server.has_entry("run_job"));
}

/// What `havn` with `args` says when `input` is piped into it.
async fn piped(url: &str, args: &[&str], input: &'static str) -> String {
    use std::io::Write as _;
    use std::process::Stdio;
    let mut process = Process::new(env!("CARGO_BIN_EXE_havn"));
    process.args(args).env("HAVN_URL", url);
    process.env("HAVN_TOKEN", TOKEN);
    process.stdin(Stdio::piped()).stdout(Stdio::piped());
    let output = tokio::task::spawn_blocking(move || {
        let mut running = process.spawn().unwrap();
        let mut stdin = running.stdin.take().unwrap();
        stdin.write_all(input.as_bytes()).unwrap();
        drop(stdin);
        running.wait_with_output().unwrap()
    });
    let output = output.await.unwrap();
    assert!(output.status.success(), "{args:?}");
    String::from_utf8(output.stdout).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_volume_is_backed_up_and_restored_from_the_command_line() {
    let data = dir("client-volumes");
    let server = Server::start_with(|config| config.data_dir = Some(data.clone())).await;
    let shop = ["deploy", "shop", "--image", "shop:1", "--wait"];
    server.havn(TOKEN, &shop).await.unwrap();
    let add = ["volumes:add", "shop", "web", "/data", "--size", "1"];
    server.havn(TOKEN, &add).await.unwrap();
    let volume = server.engine.snapshot().1.config.get("shop").volumes[0].clone();
    let volume = volume.name.as_str();
    server
        .havn(TOKEN, &["ps:restart", "shop", "web"])
        .await
        .unwrap();
    let is_made = || {
        let data = server.engine.snapshot().1.volumes;
        data.get(volume).is_some_and(|held| held.volume.made)
    };
    while !is_made() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let idle = |engine: &Engine, volume: &str| {
        let data = engine.snapshot().1.volumes;
        data.get(volume)
            .is_some_and(|held| held.operation.is_none())
    };
    let wait = async |volume: &str| {
        while !idle(&server.engine, volume) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let in_engine = format!("havn-vol-{volume}");
    server
        .mock
        .write_to_volume(&in_engine, "note.txt", b"one")
        .unwrap();

    server
        .havn(TOKEN, &["volumes:pause-on", volume])
        .await
        .unwrap();
    let said = server
        .havn(TOKEN, &["volumes:backup", volume])
        .await
        .unwrap();
    let follow = format!("`havn volumes:backups {volume}` says how far that is and how it ends.");
    assert_eq!(said.trim_end(), format!("Backing up {volume}. {follow}"));
    wait(volume).await;
    let all = server.havn(TOKEN, &["volumes:backups"]).await.unwrap();
    assert!(all.contains("shop") && all.contains("every night"), "{all}");
    let listed = server.havn(TOKEN, &["volumes:backups", volume]).await;
    let listed = listed.unwrap();
    assert!(listed.contains("By hand"), "{listed}");
    let backup = server.engine.snapshot().1.volumes.list[0].backups[0].id;
    let id = backup.to_string();

    let file = data.join("note.tar.gz");
    let to = ["--backup", &id, "--to", file.to_str().unwrap()];
    let download = [&["volumes:download", volume][..], &to].concat();
    let said = server.havn(TOKEN, &download).await.unwrap();
    assert!(
        said.starts_with(&format!("Wrote backup {id} to ")),
        "{said}"
    );
    assert_eq!(std::fs::read(&file).unwrap()[..2], [0x1f, 0x8b], "gzipped");

    server
        .mock
        .write_to_volume(&in_engine, "note.txt", b"two")
        .unwrap();
    let restore = ["volumes:restore", volume, "--backup", &id];
    let nowhere = server.havn(TOKEN, &restore).await.unwrap_err();
    assert!(nowhere.contains("--over"), "{nowhere}");
    let over = [&restore[..], &["--over", volume]].concat();
    let asks = server.havn(TOKEN, &over).await.unwrap_err();
    assert!(
        asks.contains("its app is stopped meanwhile; add --yes to do it"),
        "{asks}"
    );
    let over = [&over[..], &["--yes"]].concat();
    // What goes on, and how it ended.
    let still = server.time.lock().await;
    let said = server.havn(TOKEN, &over).await.unwrap();
    assert_eq!(
        said.trim_end(),
        format!("Putting backup {id} on {volume}. {follow}")
    );
    let goes_on = format!("{volume} is being replaced by backup {id} since ");
    for all in [&["volumes:backups"][..], &["volumes:backups", volume]] {
        let listed = server.havn(TOKEN, all).await.unwrap();
        assert!(
            listed.contains(&goes_on) && listed.contains(" of 5: "),
            "{listed}"
        );
    }
    drop(still);
    wait(volume).await;
    let listed = server.havn(TOKEN, &["volumes:backups", volume]).await;
    let listed = listed.unwrap();
    assert!(
        listed.contains("shop was stopped meanwhile and runs again.") && !listed.contains(&goes_on),
        "{listed}"
    );
    let note = |volume: &str| {
        let files = server.mock.files_on_volume(&format!("havn-vol-{volume}"));
        files["note.txt"].clone()
    };
    assert_eq!(note(volume), b"one");

    let new = [&restore[..], &["--mount", "/old"]].concat();
    let said = server.havn(TOKEN, &new).await.unwrap();
    assert!(
        said.starts_with(&format!("Restoring backup {id} into shop-old-"))
            && said.contains("shop has it once all files are on it.")
            && said.contains(&format!(
                "If it does not work, `havn volumes:backups {volume}` says why."
            )),
        "{said}"
    );
    let made = server.engine.snapshot().1.volumes.list[1].name().to_owned();
    wait(&made).await;
    assert_eq!(note(&made), b"one");
    server.mock.refuse_copies(1);
    let fails = [&restore[..], &["--mount", "/older"]].concat();
    server.havn(TOKEN, &fails).await.unwrap();
    while server.engine.snapshot().1.volumes.list.len() > 2 {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let listed = server.havn(TOKEN, &["volumes:backups", volume]).await;
    let listed = listed.unwrap();
    assert!(
        listed.contains(&format!("No new volume was made of backup {id}: ")),
        "{listed}"
    );
    let off = ["volumes:nightly-off", &made];
    let asks = server.havn(TOKEN, &off).await.unwrap_err();
    assert!(asks.contains("add --yes to do it"), "{asks}");
    for (command, says) in [
        (
            &["volumes:nightly-off", &made, "--yes"][..],
            "is no longer backed up every night.",
        ),
        (
            &["volumes:nightly-on", &made],
            "is backed up every night from now on.",
        ),
        (&["volumes:pause-on", &made], "is stopped while"),
        (&["volumes:pause-off", &made], "goes on while"),
    ] {
        let said = server.havn(TOKEN, command).await.unwrap();
        assert!(said.contains(&made) && said.contains(says), "{said}");
    }
    let list = server.havn(TOKEN, &["volumes:list", "shop"]).await.unwrap();
    assert!(
        list.contains("/old") && list.contains("NEWEST BACKUP"),
        "{list}"
    );

    let remove = ["volumes:remove", "shop", volume];
    let asks = server.havn(TOKEN, &remove).await.unwrap_err();
    assert!(asks.contains("Its backups are kept for 30 days"), "{asks}");
}

#[tokio::test(flavor = "multi_thread")]
async fn alerts_are_sent_where_the_command_line_says() {
    let server = Server::start().await;
    let slack = "https://hooks.slack.com/services/T0/B0/verysecret";
    let said = server.havn(TOKEN, &["alerts:address", slack]).await;
    assert_eq!(
        said.unwrap().trim_end(),
        "Slack posts to hooks.slack.com/…. Send a test to see that it arrives."
    );
    let said = server.havn(TOKEN, &["alerts:test", "slack"]).await.unwrap();
    assert!(said.contains("It arrived."), "{said}");

    // What reads it is asked for when the address does not show it.
    let down = "https://down.example.net/x";
    let error = server.havn(TOKEN, &["alerts:address", down]).await;
    assert!(error.unwrap_err().contains("--channel"));
    let webhook = ["alerts:address", down, "--channel", "webhook"];
    server.havn(TOKEN, &webhook).await.unwrap();
    let error = server.havn(TOKEN, &["alerts:test", "webhook"]).await;
    let error = error.unwrap_err();
    assert!(
        error.contains("it did not arrive: it could not be reached"),
        "{error}"
    );

    let mut email = vec!["alerts:email", "--host", "smtp.example.com"];
    email.extend(["--from", "havn@example.com", "--user", "havn"]);
    let error = server.havn(TOKEN, &email).await.unwrap_err();
    assert!(error.contains("A user needs a password."), "{error}");
    email.extend(["--password", "correct horse"]);
    let said = server.havn(TOKEN, &email).await.unwrap();
    assert!(said.contains("Email goes out through smtp.example.com"));
    assert_eq!(server.engine.snapshot().1.alerts.mail.unwrap().port, 587);
    server.havn(TOKEN, &["alerts:off", "email"]).await.unwrap();

    let list = server.havn(TOKEN, &["alerts:channels"]).await.unwrap();
    let line = |name: &str| list.lines().find(|line| line.starts_with(name)).unwrap();
    assert!(line("Email").contains("smtp.example.com, from havn@example.com"));
    assert!(line("Email").contains(" off "), "{list}");
    assert!(line("Slack").contains("the last test arrived"), "{list}");
    assert!(
        line("Webhook").contains("it could not be reached"),
        "{list}"
    );
    assert!(line("Mattermost").contains("not set up"), "{list}");
    assert!(!list.contains("verysecret"), "{list}");

    let error = server.havn(TOKEN, &["alerts:remove", "Slack"]).await;
    assert!(error.unwrap_err().contains("add --yes to do it"));
    let remove = ["alerts:remove", "Slack", "--yes"];
    server.havn(TOKEN, &remove).await.unwrap();
    let list = server.havn(TOKEN, &["alerts:channels"]).await.unwrap();
    assert!(!list.contains("hooks.slack.com"), "{list}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_test_whose_channel_is_removed_meanwhile_ends() {
    let server = Server::start().await;
    let silent = "https://silent.example.net/x";
    let webhook = ["alerts:address", silent, "--channel", "webhook"];
    server.havn(TOKEN, &webhook).await.unwrap();
    let remove = async {
        // Until the test is on its way.
        while !server.has_entry("test_alert_channel") {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        server.execute(alerts::Cmd::RemoveChannel {
            name: "Webhook".into(),
        });
    };
    let (result, ()) = tokio::join!(server.havn(TOKEN, &["alerts:test", "webhook"]), remove);
    let error = result.unwrap_err();
    assert!(
        error.contains("Webhook was changed or removed meanwhile"),
        "{error}"
    );
}

// ---- updating Havn ----

/// A feed with version 99.0.0, or whatever is wrong with it, whose program
/// can be fetched and, unless it is `placed`, not put in place.
#[derive(Debug, Default)]
struct Feed {
    broken: Option<&'static str>,
    not_here: Option<&'static str>,
    placed: bool,
}

#[async_trait::async_trait]
impl Updater for Feed {
    async fn newest(&self) -> Result<Available, String> {
        match self.broken {
            Some(why) => Err(why.to_owned()),
            None => Ok(Available {
                version: "99.0.0".to_owned(),
                note: "Faster deploys".to_owned(),
                not_here: self.not_here.map(str::to_owned),
            }),
        }
    }

    async fn fetch(&self, _version: &str) -> Result<(), String> {
        Ok(())
    }

    async fn discard(&self) {}

    async fn place(&self, _version: &str) -> Result<(), String> {
        if self.placed {
            Ok(())
        } else {
            Err("The disk is full.".to_owned())
        }
    }

    async fn keep(&self) -> Result<(), String> {
        Ok(())
    }
}

fn updates(feed: Feed) -> Updates {
    Updates {
        updater: Some(Arc::new(feed)),
        ..Updates::default()
    }
}

#[tokio::test]
async fn an_update_is_offered_followed_and_its_failure_the_command_s() {
    let server = Server::updating(updates(Feed::default())).await;
    let offered = server.havn(TOKEN, &["update", "--check"]).await.unwrap();
    assert!(
        offered.contains("99.0.0 is available: Faster deploys"),
        "{offered}"
    );
    let data = server.engine.snapshot().1;
    assert_eq!(data.system.last_update, None, "only looked");

    let error = server.havn(TOKEN, &["update"]).await.unwrap_err();
    assert!(
        error.contains("the update to 99.0.0 failed: The disk is full."),
        "{error}"
    );
    assert!(error.contains("runs on as before"), "{error}");
}

#[tokio::test]
async fn an_update_that_cannot_be_looked_for_says_why() {
    let away = Feed {
        broken: Some("https://example.com/havn did not answer."),
        ..Feed::default()
    };
    let server = Server::updating(updates(away)).await;
    for args in [&["update"][..], &["update", "--check"]] {
        let error = server.havn(TOKEN, args).await.unwrap_err();
        assert!(error.contains("example.com/havn did not answer"), "{error}");
    }

    // A build without a release key.
    let server = Server::start().await;
    let told = server.havn(TOKEN, &["update", "--check"]).await.unwrap();
    assert!(told.contains("built without a release key"), "{told}");
    let error = server.havn(TOKEN, &["update"]).await.unwrap_err();
    assert!(error.contains("replace the havn executable"), "{error}");
}

#[tokio::test]
async fn a_version_that_cannot_be_installed_here_is_told_about_with_why() {
    let why = "99.0.0 was published without a program for linux-aarch64";
    let elsewhere = Feed {
        not_here: Some(why),
        ..Feed::default()
    };
    let server = Server::updating(updates(elsewhere)).await;
    let told = server.havn(TOKEN, &["update", "--check"]).await.unwrap();
    assert!(told.contains("99.0.0 is available"), "{told}");
    assert!(told.contains(why), "{told}");
    let error = server.havn(TOKEN, &["update"]).await.unwrap_err();
    assert!(error.contains(why), "{error}");
}

/// The command that waits is always the older program.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_version_that_the_waiting_command_cannot_read_is_no_failure() {
    let placed = Feed {
        placed: true,
        ..Feed::default()
    };
    let server = Server::updating(updates(placed)).await;
    // From the update on, the server answers as a later version may.
    let updating = AtomicBool::new(false);
    let url = server
        .proxy(move |asked| {
            if asked.contains("\"System\":\"Update\"") {
                updating.store(true, Ordering::SeqCst);
            }
            (updating.load(Ordering::SeqCst) && asked.starts_with("GET ")).then_some(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 21\r\n\r\n{\"news\":\"of a kind\"}\n",
            )
        })
        .await;
    let told = havn(&url, TOKEN, &["update"]).await.unwrap();
    assert!(
        told.contains("another version of Havn answers now"),
        "{told}"
    );
    assert!(told.contains("havn update --check"), "{told}");
}

/// An update runs the program it fetched with `--version`, and compares what
/// that prints.
#[test]
fn the_program_says_its_version_as_an_update_reads_it() {
    let output = Process::new(env!("CARGO_BIN_EXE_havn"))
        .arg("--version")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().trim_end(),
        concat!("havn ", env!("CARGO_PKG_VERSION"))
    );
}

#[tokio::test]
async fn an_update_to_the_version_that_runs_does_nothing() {
    #[derive(Debug)]
    struct Same;

    #[async_trait::async_trait]
    impl Updater for Same {
        async fn newest(&self) -> Result<Available, String> {
            Ok(Available {
                version: env!("CARGO_PKG_VERSION").to_owned(),
                ..Available::default()
            })
        }

        async fn fetch(&self, _: &str) -> Result<(), String> {
            panic!("nothing is fetched");
        }

        async fn discard(&self) {
            panic!("nothing was fetched");
        }

        async fn place(&self, _: &str) -> Result<(), String> {
            panic!("nothing is put in place");
        }

        async fn keep(&self) -> Result<(), String> {
            panic!("nothing was updated");
        }
    }

    let updates = Updates {
        updater: Some(Arc::new(Same)),
        ..Updates::default()
    };
    let server = Server::updating(updates).await;
    let told = server.havn(TOKEN, &["update"]).await.unwrap();
    assert!(told.contains("Havn is up to date"), "{told}");
}

#[tokio::test]
async fn a_server_is_cleaned_up_from_the_command_line() {
    let server = Server::start().await;
    let havn = async |args: &[&str]| server.havn(TOKEN, args).await;
    let clean = "servers:auto-clean";
    let said = havn(&[clean]).await.unwrap();
    assert_eq!(
        said.trim_end(),
        "Havn cleans up a server by itself once its disk is 85% full, and keeps the newest 5 builds of each app."
    );
    let said = havn(&[clean, "off", "--keep", "3"]).await.unwrap();
    assert_eq!(
        said.trim_end(),
        "Saved. Havn does not clean up by itself. Whoever does so by hand keeps the newest 3 builds of each app."
    );
    let refused = havn(&[clean, "--from", "20"]).await.unwrap_err();
    assert!(refused.contains("from 50% to 95% full"), "{refused}");

    let refused = havn(&["servers:clean-up", "nowhere"]).await.unwrap_err();
    assert!(refused.contains("nowhere"), "{refused}");
    for image in ["shop:1.0", "shop:2.0"] {
        let deploy = ["deploy", "shop", "--image", image, "--wait"];
        havn(&deploy).await.unwrap();
    }
    let looked = || {
        let data = server.engine.snapshot().1;
        let detail = data.nodes.detail("local").cloned();
        detail.is_some_and(|detail| detail.leftovers.iter().any(|left| !left.items.is_empty()))
    };
    while !looked() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let asked = havn(&["servers:clean-up", "local"]).await.unwrap_err();
    assert!(asked.contains("Add --yes to do it"), "{asked}");
    let images = || {
        let detail = server.engine.snapshot().1.nodes.detail("local").cloned();
        let left = detail.unwrap().leftovers;
        left.into_iter()
            .flat_map(|left| left.items)
            .map(|(name, _)| name)
    };
    assert_eq!(images().collect::<Vec<_>>(), ["shop:1.0"]);
    let said = havn(&["servers:clean-up", "local", "--yes"]).await.unwrap();
    assert!(said.contains("of unused images from local"), "{said}");
    let said = havn(&["servers:clean-up", "local"]).await.unwrap();
    assert_eq!(said.trim_end(), "There is nothing to remove on local.");
}

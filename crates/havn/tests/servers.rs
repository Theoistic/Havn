//! `havn server` and `havn agent` as two programs that find each other over
//! this computer's loopback address, on the mock runtime.

#![allow(clippy::unwrap_used)] // test code; clippy only exempts `#[test]` functions

mod support;

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command as Process, Output, Stdio};
use std::time::{Duration, Instant};

use havn_client::HavnClient;
use havn_ui_contract::data::cluster::{ContainerState, NodeState};
use havn_ui_contract::data::nodes::Cmd;
use havn_ui_contract::data::{Command, Snapshot, apps, deploys};
use support::{dir, free_port};

const TOKEN: &str = "the-operators-token";

/// A program that is killed when this is dropped.
struct Running(Child);

impl Running {
    /// `havn` with `args`, which writes what it says to `log`.
    fn start(args: &[&str], log: &Path) -> Self {
        let mut havn = havn(args);
        havn.stdout(Stdio::null());
        havn.stderr(fs::File::create(log).unwrap());
        Self(havn.spawn().unwrap())
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn havn(args: &[&str]) -> Process {
    let mut havn = Process::new(env!("CARGO_BIN_EXE_havn"));
    havn.args(args)
        .env("HAVN_BOOTSTRAP_TOKEN", TOKEN)
        .env_remove("HAVN_DATA_DIR")
        // As it is for a service of systemd.
        .env_remove("HOSTNAME")
        .env_remove("COMPUTERNAME")
        .stdin(Stdio::null());
    havn
}

/// Runs `havn` with `args` to its end: whether it succeeded, and what it said.
fn said(args: &[&str]) -> (bool, String) {
    outcome(havn(args).output().unwrap())
}

fn outcome(output: Output) -> (bool, String) {
    let said = [output.stdout, output.stderr].concat();
    let said = String::from_utf8_lossy(&said).into_owned();
    (output.status.success(), said)
}

/// Havn on this computer, and the folder of the agent of another server.
struct Installation {
    dir: PathBuf,
    port: u16,
    client: HavnClient,
}

impl Installation {
    fn new(test: &str) -> Self {
        let port = free_port();
        let dir = dir(&format!("servers-{test}"));
        Self {
            dir,
            port,
            client: HavnClient::new(format!("http://127.0.0.1:{port}")).with_token(TOKEN),
        }
    }

    fn path(&self, name: &str) -> String {
        self.dir.join(name).to_str().unwrap().to_owned()
    }

    async fn server(&self) -> Running {
        self.server_with(&["--node-name", "ams-1"]).await
    }

    async fn server_with(&self, more: &[&str]) -> Running {
        let (listen, data) = (format!("127.0.0.1:{}", self.port), self.path("data"));
        let args = ["server", "--runtime", "mock", "--dev", "--listen", &listen];
        let args = [&args[..], &["--data-dir", &data], more].concat();
        let server = Running::start(&args, &self.dir.join("server.log"));
        let begun = Instant::now();
        while self.client.health().await.is_err() {
            assert!(
                begun.elapsed() < Duration::from_secs(60),
                "Havn does not answer: {}",
                self.log("server.log")
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        server
    }

    fn agent(&self) -> Running {
        let folder = self.path("agent");
        let args = ["agent", "--runtime", "mock", "--data-dir", &folder];
        Running::start(&args, &self.dir.join("agent.log"))
    }

    fn log(&self, name: &str) -> String {
        fs::read_to_string(self.dir.join(name)).unwrap_or_default()
    }

    async fn run(&self, command: impl Into<Command>) -> Option<String> {
        let outcome = self.client.command(1, &command.into()).await.unwrap();
        outcome.unwrap().value
    }

    /// Runs what `havn servers:token` prints for Linux, as the installer does,
    /// on a server called `name`.
    fn join(&self, name: &str) -> (bool, String) {
        let made = self.cli(&["servers:token"]);
        let mut lines = made.lines();
        let command = lines.find_map(|line| line.strip_prefix("echo "));
        let (token, address) = command
            .and_then(|command| command.split_once(" | sudo ./install.sh --join "))
            .expect(&made);
        self.join_typing(address, name, token)
    }

    /// Joins the Havn at `address` and gives the token when asked for it.
    fn join_typing(&self, address: &str, name: &str, token: &str) -> (bool, String) {
        let folder = self.path("agent");
        let args = ["join", address, "--name", name, "--data-dir", &folder];
        let mut joining = havn(&args);
        joining.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut joining = joining.stderr(Stdio::piped()).spawn().unwrap();
        let mut typed = joining.stdin.take().unwrap();
        writeln!(typed, "{token}").unwrap();
        drop(typed);
        outcome(joining.wait_with_output().unwrap())
    }

    /// Runs `havn` with `args` as the operator does.
    fn says(&self, args: &[&str]) -> (bool, String) {
        let url = format!("http://127.0.0.1:{}", self.port);
        said(&[&["--url", &url, "--token", TOKEN], args].concat())
    }

    /// What it says to `args`, which it can do.
    fn cli(&self, args: &[&str]) -> String {
        let (ran, text) = self.says(args);
        assert!(ran, "{args:?}: {text}");
        text
    }

    fn join_with(&self, words: &[&str], name: &str) -> (bool, String) {
        let folder = self.path("agent");
        said(&[words, &["--name", name, "--data-dir", &folder]].concat())
    }

    /// Waits until the state is as `wanted` says.
    async fn until(&self, what: &str, wanted: impl Fn(&Snapshot) -> bool) -> Snapshot {
        let begun = Instant::now();
        loop {
            let state = self.client.snapshot().await.map(|state| state.snapshot);
            if state.as_ref().is_ok_and(&wanted) {
                return state.unwrap();
            }
            assert!(
                begun.elapsed() < Duration::from_secs(90),
                "not {what}: {:#?}\nserver: {}\nagent: {}",
                state.map(|state| state.cluster),
                self.log("server.log"),
                self.log("agent.log")
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

fn is_ready(state: &Snapshot) -> bool {
    let node = state.node("fra-2");
    node.is_some_and(|node| node.state == NodeState::Ready)
}

fn is_silent(state: &Snapshot) -> bool {
    let node = state.node("fra-2");
    node.is_some_and(|node| !node.state.is_reporting())
}

/// Whether there are containers on fra-2, and all are as `wanted`.
fn are(state: &Snapshot, wanted: ContainerState) -> bool {
    let containers = state.cluster.containers.iter();
    let mut states = containers
        .filter(|container| container.node == "fra-2")
        .map(|container| container.state)
        .peekable();
    states.peek().is_some() && states.all(|state| state == wanted)
}

#[tokio::test]
async fn an_agent_connects_its_server_and_again_after_either_was_gone() {
    let there = Installation::new("two");
    let server = there.server().await;
    let (joined, text) = there.join("fra-2");
    assert!(joined, "{text}");
    assert!(text.contains("This server is fra-2 now"), "{text}");
    there.until("joined", is_silent).await;

    let agent = there.agent();
    let state = there
        .until("connected", |state| {
            // What its own operating system says has come over the link.
            is_ready(state) && state.node("fra-2").unwrap().disk.bytes() > 0
        })
        .await;
    let node = state.node("fra-2").unwrap();
    assert_eq!(node.agent_version, env!("CARGO_PKG_VERSION"));

    // It gets containers, and what they use is measured.
    let listed = there.cli(&["servers:list"]);
    assert_eq!(listed.matches(" ready ").count(), 2, "{listed}");
    there.cli(&["servers:close", "ams-1"]);
    there
        .run(apps::Cmd::Create {
            name: "shop".into(),
        })
        .await;
    there
        .run(deploys::Cmd::Start {
            app: "shop".into(),
            source: "image ghcr.io/acme/shop:1.0".into(),
            anyway: false,
        })
        .await;
    there
        .until("running there", |state| {
            are(state, ContainerState::Running)
                && state.app("shop").is_some_and(|app| app.live.is_some())
                && state.active_deploy("shop").is_none()
        })
        .await;

    drop(agent);
    there
        .until("silent", |state| {
            is_silent(state) && are(state, ContainerState::Unknown)
        })
        .await;
    let agent = there.agent();
    there
        .until("back", |state| {
            is_ready(state) && are(state, ContainerState::Running)
        })
        .await;

    // Havn is gone for a while: the agent finds it again by itself.
    drop(server);
    tokio::time::sleep(Duration::from_secs(1)).await;
    let _server = there.server().await;
    there
        .until("connected to the new one", |state| {
            is_ready(state) && are(state, ContainerState::Running)
        })
        .await;

    // It is taken out: what it runs goes to the other first.
    there.cli(&["servers:open", "ams-1"]);
    there
        .until("a place for its containers", |state| {
            let detail = state.nodes.detail("fra-2").unwrap();
            detail.moves.iter().any(|one| one.to.is_some())
        })
        .await;
    let (ran, text) = there.says(&["servers:remove", "fra-2"]);
    assert!(!ran && text.contains("Add --yes to do it"), "{text}");
    assert!(text.contains(": to ams-1\n"), "{text}");
    let said = there.cli(&["servers:remove", "fra-2", "--yes"]);
    assert!(said.contains("It is removed once that is done"), "{said}");
    let state = there
        .until("removed", |state| state.node("fra-2").is_none())
        .await;
    let mut left = state.cluster.containers.iter();
    assert!(left.any(|c| c.node == "ams-1" && c.state == ContainerState::Running));
    let (ran, text) = there.says(&["servers:history", "fra-2"]);
    assert!(!ran && text.contains("fra-2"), "{text}");
    drop(agent);
}

/// What Havn is called, and its only server with all that is on it.
fn names(state: &Snapshot) -> (&str, &str) {
    let [node] = &state.cluster.nodes[..] else {
        panic!("not one server: {:?}", state.cluster.nodes);
    };
    let mut containers = state.cluster.containers.iter();
    assert!(containers.all(|container| container.node == node.name));
    (&state.cluster.name, &node.name)
}

#[tokio::test]
async fn a_server_is_called_what_its_system_says_unless_it_is_local_already() {
    let new = Installation::new("named");
    let _server = new.server_with(&[]).await;
    let state = new.client.snapshot().await.unwrap().snapshot;
    let own = havn_engine::host::name().unwrap();
    assert_eq!(names(&state), (own.as_str(), own.as_str()));

    // One from when the system was not asked.
    let old = Installation::new("local");
    let config = old.path("havn.toml");
    fs::write(&config, "cluster_name = \"local\"\n").unwrap();
    let server = old
        .server_with(&["--node-name", "local", "--config", &config])
        .await;
    old.cli(&["apps:create", "shop"]);
    let deploy = ["deploy", "shop", "--image", "ghcr.io/acme/shop:1.0"];
    old.cli(&[&deploy[..], &["--wait"]].concat());
    old.cli(&["volumes:add", "shop", "web", "/data", "--size", "1"]);
    old.cli(&["ps:restart", "shop", "web"]);
    let volume = |state: &Snapshot| {
        let volumes = state.config.get("shop").volumes;
        volumes.first().map(|volume| volume.node.clone())
    };
    let runs = |state: &Snapshot| {
        let mut containers = state.cluster.containers.iter();
        containers.any(|container| container.state == ContainerState::Running)
    };
    old.until("saved", |state| {
        runs(state) && volume(state).as_deref() == Some("local")
    })
    .await;
    // Longer than a change takes to be on the disk.
    tokio::time::sleep(Duration::from_secs(3)).await;
    drop(server);

    let _server = old.server_with(&[]).await;
    let state = old.until("running again", runs).await;
    assert_eq!(names(&state), ("local", "local"));
    assert_eq!(volume(&state).as_deref(), Some("local"));
}

#[tokio::test]
async fn a_server_that_may_not_join_is_told_why_and_keeps_nothing() {
    let there = Installation::new("refused");
    let _server = there.server().await;
    let arguments = there.run(Cmd::NewJoinToken).await.unwrap();
    let words: Vec<&str> = ["join"].into_iter().chain(arguments.split(' ')).collect();
    let kept = there.dir.join("agent/server.json");

    let (joined, text) = there.join_with(&words, "ams-1");
    assert!(!joined && text.contains("called ams-1 already"), "{text}");
    let (joined, text) = there.join_with(&[words[0], words[1], "guessed"], "fra-2");
    assert!(!joined && text.contains("does not work"), "{text}");
    let elsewhere = [words[0], "http://havn.example.com", words[2]];
    let (joined, text) = there.join_with(&elsewhere, "fra-2");
    assert!(!joined && text.contains("not reached over https"), "{text}");
    assert!(!kept.exists());

    let (joined, text) = there.join_typing(words[1], "fra-2", " ");
    assert!(
        !joined && text.contains("no join token was given"),
        "{text}"
    );

    let folder = there.path("agent");
    let (ran, text) = said(&["agent", "--runtime", "mock", "--data-dir", &folder]);
    assert!(!ran && text.contains("havn join"), "{text}");

    let (joined, text) = there.join_with(&words, "fra-2");
    assert!(joined, "{text}");
    assert!(kept.exists());
    let (joined, text) = there.join_with(&words, "fra-3");
    assert!(!joined && text.contains("used already"), "{text}");
    let identity = fs::read_to_string(kept).unwrap();
    assert!(identity.contains("fra-2"), "the first one stays");
}

#[tokio::test]
async fn an_agent_that_havn_does_not_know_says_so() {
    let there = Installation::new("unknown");
    let _server = there.server().await;
    let folder = there.dir.join("agent");
    fs::create_dir_all(&folder).unwrap();
    let identity = format!(
        r#"{{"address":"http://127.0.0.1:{}","name":"fra-2","credential":"of another Havn"}}"#,
        there.port
    );
    fs::write(folder.join("server.json"), identity).unwrap();
    let _agent = there.agent();
    let begun = Instant::now();
    while !there.log("agent.log").contains("does not know this server") {
        assert!(
            begun.elapsed() < Duration::from_secs(60),
            "{}",
            there.log("agent.log")
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

//! `git push` to Havn, with this computer's own git and the `havn`
//! executable, on the mock runtime.
//!
//! Without git on this computer the tests say so and check nothing.

#![allow(clippy::unwrap_used)] // test code; clippy only exempts `#[test]` functions

mod support;

use std::io::{Read as _, Write as _};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command as Process, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use std::{fs, thread};

use havn_client::HavnClient;
use havn_ui_contract::data::admin::{Cmd as AdminCmd, Scope, TokenKind};
use havn_ui_contract::data::deploys::{Cmd, DeployState, Setup, Source};
use havn_ui_contract::data::{Command, Snapshot, apps};
use support::{dir, free_port};

const TOKEN: &str = "the-operators-token";

/// `git` with none of this computer's settings.
fn git() -> Process {
    let mut git = Process::new("git");
    git.env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C");
    for who in ["AUTHOR", "COMMITTER"] {
        git.env(format!("GIT_{who}_NAME"), "Marin")
            .env(format!("GIT_{who}_EMAIL"), "marin@example.com");
    }
    git
}

fn git_is_missing() -> bool {
    let missing = git().arg("--version").output().is_err();
    if missing {
        eprintln!("SKIPPED: there is no git on this computer to push with");
    }
    missing
}

/// Runs `process`: whether it succeeded, and everything it said.
fn said(process: &mut Process) -> (bool, String) {
    begin(process)()
}

/// Starts `process`, which goes on by itself. What comes back waits for its
/// end: whether it succeeded, and everything it said.
fn begin(process: &mut Process) -> impl FnOnce() -> (bool, String) + use<> {
    let process = process.stdout(Stdio::piped()).stderr(Stdio::piped());
    let process = process.stdin(Stdio::null()).spawn().unwrap();
    move || {
        let output = process.wait_with_output().unwrap();
        let said = [output.stdout, output.stderr].concat();
        (
            output.status.success(),
            String::from_utf8_lossy(&said).into_owned(),
        )
    }
}

/// `havn server`, stopped when this is dropped.
struct Server {
    dir: PathBuf,
    port: u16,
    process: Child,
    client: HavnClient,
}

impl Server {
    /// A server with an app called shop, and its data in a folder of its own.
    async fn start(test: &str) -> Self {
        let server = Self::start_with(test, |_| {}).await;
        server.create("shop").await;
        server
    }

    async fn start_with(test: &str, edit: impl FnOnce(&mut Process)) -> Self {
        Self::open(dir(&format!("push-{test}")), free_port(), edit).await
    }

    async fn open(dir: PathBuf, port: u16, edit: impl FnOnce(&mut Process)) -> Self {
        let log = fs::File::create(dir.join("havn.log")).unwrap();
        let mut process = Process::new(env!("CARGO_BIN_EXE_havn"));
        process
            .args(["server", "--runtime", "mock", "--dev"])
            .args(["--listen", &format!("127.0.0.1:{port}")])
            .arg("--data-dir")
            .arg(dir.join("data"))
            .current_dir(&dir)
            .env("HAVN_BOOTSTRAP_TOKEN", TOKEN)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(log);
        edit(&mut process);
        let process = process.spawn().unwrap();
        let client = HavnClient::new(format!("http://127.0.0.1:{port}")).with_token(TOKEN);
        let server = Self {
            dir,
            port,
            process,
            client,
        };
        let begun = Instant::now();
        while server.client.health().await.is_err() {
            assert!(
                begun.elapsed() < Duration::from_secs(60),
                "Havn does not answer: {}",
                fs::read_to_string(server.dir.join("havn.log")).unwrap()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        server
    }

    /// Havn is killed, and started again on the same data.
    async fn restart(self) -> Self {
        let (dir, port) = (self.dir.clone(), self.port);
        drop(self);
        Self::open(dir, port, |_| {}).await
    }

    async fn run(&self, command: impl Into<Command>) -> Option<String> {
        let outcome = self.client.command(1, &command.into()).await.unwrap();
        outcome.unwrap().value
    }

    async fn create(&self, app: &str) {
        self.run(apps::Cmd::Create { name: app.into() }).await;
    }

    async fn token(&self, name: &str, scope: Scope) -> String {
        let command = AdminCmd::CreateToken {
            name: name.into(),
            kind: TokenKind::Ci,
            scope,
            days: None,
        };
        self.run(command).await.unwrap()
    }

    async fn state(&self) -> Snapshot {
        self.client.snapshot().await.unwrap().snapshot
    }

    /// Waits until the state is as `wanted` says.
    async fn until(&self, what: &str, wanted: impl Fn(&Snapshot) -> bool) -> Snapshot {
        let begun = Instant::now();
        loop {
            let state = self.state().await;
            if wanted(&state) {
                return state;
            }
            assert!(
                begun.elapsed() < Duration::from_secs(60),
                "not {what}: {:#?}",
                state.deploys
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Where `app` is pushed to by whoever holds `token`.
    fn address(&self, token: &str, app: &str) -> String {
        address(self.port, token, app)
    }

    /// Runs `havn` with `args` as the operator.
    fn havn(&self, args: &[&str]) -> (bool, String) {
        self.havn_as(TOKEN, args)
    }

    /// Runs `havn` with `args` as whoever holds `token`.
    fn havn_as(&self, token: &str, args: &[&str]) -> (bool, String) {
        said(
            Process::new(env!("CARGO_BIN_EXE_havn"))
                .args(args)
                .env("HAVN_URL", format!("http://127.0.0.1:{}", self.port))
                .env("HAVN_TOKEN", token),
        )
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

fn address(port: u16, token: &str, app: &str) -> String {
    format!("http://anyone:{token}@127.0.0.1:{port}/git/{app}.git")
}

/// Someone's working copy, on `main`.
struct Copy {
    dir: PathBuf,
}

impl Copy {
    /// A copy with one commit: a Dockerfile and a page.
    fn new(server: &Server) -> Self {
        let copy = Self {
            dir: server.dir.join("copy"),
        };
        fs::create_dir_all(&copy.dir).unwrap();
        copy.git(&["init", "--quiet"]);
        copy.git(&["symbolic-ref", "HEAD", "refs/heads/main"]);
        fs::write(copy.dir.join("Dockerfile"), "FROM busybox\n").unwrap();
        copy.commit("index.html", b"one");
        copy
    }

    fn command(&self, args: &[&str]) -> Process {
        let mut git = git();
        git.arg("-C").arg(&self.dir).args(args);
        git
    }

    #[track_caller]
    fn git(&self, args: &[&str]) -> String {
        let (done, said) = said(&mut self.command(args));
        assert!(done, "git {args:?}: {said}");
        said
    }

    /// Commits `content` as `file`, and returns the commit as people see it.
    fn commit(&self, file: &str, content: &[u8]) -> String {
        fs::write(self.dir.join(file), content).unwrap();
        self.git(&["add", "--all"]);
        self.git(&["commit", "--quiet", "--message", file]);
        self.git(&["rev-parse", "HEAD"])[..7].to_owned()
    }

    #[track_caller]
    fn push(&self, address: &str, what: &str) -> String {
        self.git(&["push", address, what])
    }

    #[track_caller]
    fn refused(&self, address: &str) -> String {
        let (done, said) = said(&mut self.command(&["push", address, "main"]));
        assert!(!done, "it was not refused: {said}");
        said
    }
}

/// Bytes that do not get smaller when they are packed.
fn noise(length: usize) -> Vec<u8> {
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state.to_le_bytes()[3]
    };
    (0..length).map(|_| next()).collect()
}

#[track_caller]
fn has(said: &str, expected: &str) {
    assert!(said.contains(expected), "{expected}: {said}");
}

#[tokio::test]
async fn a_push_is_built_and_deployed_and_shown_as_it_goes() {
    if git_is_missing() {
        return;
    }
    let server = Server::start("first").await;
    let token = server.token("ci", Scope::Deploy(vec!["shop".into()])).await;
    let shop = server.address(&token, "shop");
    let copy = Copy::new(&server);
    let first = copy.git(&["rev-parse", "HEAD"])[..7].to_owned();

    let told = copy.push(&shop, "main");
    has(
        &told,
        &format!("remote: Deploying main at {first} as deploy 1."),
    );
    has(&told, "/apps/shop/deploys/1");
    has(
        &told,
        &format!("remote: Building commit {first} of main from Dockerfile."),
    );
    has(&told, "remote: Taken in: 2 files");
    has(&told, "remote: v1 is live.");
    has(&told, "* [new branch]      main -> main");
    let state = server.state().await;
    assert_eq!(state.deploys[0].by, "ci");
    assert_eq!(state.app("shop").unwrap().live, Some(1));

    // Large enough that git sends it in pieces, and asks first whether it
    // may.
    let second = copy.commit("photo.jpg", &noise(3 * 1024 * 1024));
    let told = copy.push(&shop, "main");
    has(
        &told,
        &format!("remote: Deploying main at {second} as deploy 2."),
    );
    has(&told, "remote: Taken in: 3 files");
    has(&told, "remote: v2 is live.");

    let told = copy.push(&shop, "main:refs/heads/next");
    has(
        &told,
        "remote: next is kept and not deployed: shop deploys main.",
    );
    assert_eq!(server.state().await.deploys.len(), 2);

    // The branch that is deployed stays.
    let (done, told) = said(&mut copy.command(&["push", &shop, "--delete", "main"]));
    assert!(!done, "{told}");

    // As people type a folder, which is not how Git names one.
    let elsewhere = ["deploy", "shop", "--push", "--context", "./web", "--wait"];
    let (done, told) = server.havn(&elsewhere);
    assert!(!done, "{told}");
    has(&told, &format!("commit {second} has no folder web."));
    fs::create_dir(copy.dir.join("web")).unwrap();
    copy.commit("web/Dockerfile", b"FROM busybox\n");
    let told = copy.push(&shop, "main");
    has(&told, "remote: Taken in: 1 files");
}

#[tokio::test]
async fn the_code_can_be_fetched_with_the_same_token() {
    if git_is_missing() {
        return;
    }
    let server = Server::start("fetch").await;
    let shop = server.address(TOKEN, "shop");
    let copy = Copy::new(&server);
    copy.push(&shop, "main:refs/heads/next");

    let other = Copy {
        dir: server.dir.join("other"),
    };
    let cloned = ["clone", "--quiet", "--branch", "next", &shop];
    let (done, told) = said(git().args(cloned).arg(&other.dir));
    assert!(done, "{told}");
    assert_eq!(fs::read(other.dir.join("index.html")).unwrap(), b"one");

    // So much to compare that git packs its question.
    for number in 0..80 {
        other.commit("notes.txt", format!("{number}").as_bytes());
    }
    let newest = copy.commit("index.html", b"two");
    copy.push(&shop, "main:refs/heads/next");
    other.git(&["fetch", "--quiet", "origin"]);
    let fetched = other.git(&["rev-parse", "origin/next"]);
    assert!(fetched.starts_with(&newest), "{fetched}");
}

#[tokio::test]
async fn a_push_that_is_not_allowed_says_why() {
    if git_is_missing() {
        return;
    }
    let server = Server::start("refused").await;
    server.create("docs").await;
    let copy = Copy::new(&server);

    let told = copy.refused(&server.address("wrong", "shop"));
    has(&told, "Authentication failed");
    // Nobody is there to type one.
    let none = format!("http://127.0.0.1:{}/git/shop.git", server.port);
    has(&copy.refused(&none), "could not read Username");

    let token = server.token("ci", Scope::Deploy(vec!["shop".into()])).await;
    let told = copy.refused(&server.address(&token, "docs"));
    has(&told, "remote: ");
    has(&told, "ci may only deploy to shop");
    let reader = server.token("nightly", Scope::ReadOnly).await;
    has(&copy.refused(&server.address(&reader, "shop")), "remote: ");

    let told = copy.refused(&server.address(TOKEN, "blog"));
    has(
        &told,
        "remote: There is no app called blog. Create it first: havn apps:create blog",
    );
    assert!(server.state().await.deploys.is_empty());
    let made = fs::read_dir(server.dir.join("data").join("git")).unwrap();
    assert_eq!(made.count(), 0, "nothing was made for any of them");
}

#[tokio::test]
async fn setting_up_an_app_that_is_not_there_says_so_and_does_not_wait() {
    if git_is_missing() {
        return;
    }
    let server = Server::start("nobody").await;
    server.create("docs").await;
    let (done, told) = server.havn(&["deploy", "shpo", "--push"]);
    assert!(!done, "{told}");
    has(&told, "There is no app called shpo");
    assert!(!told.contains("git remote add"), "{told}");
    let token = server.token("ci", Scope::Deploy(vec!["shop".into()])).await;
    let (done, told) = server.havn_as(&token, &["deploy", "docs", "--push"]);
    assert!(!done, "{told}");
    has(&told, "ci may only deploy to shop");
}

#[tokio::test]
async fn git_can_keep_a_token_for_each_app() {
    if git_is_missing() {
        return;
    }
    let server = Server::start("credentials").await;
    server.create("docs").await;
    let copy = Copy::new(&server);
    let mut kept = String::new();
    for app in ["shop", "docs"] {
        let token = server.token(app, Scope::Deploy(vec![app.into()])).await;
        kept += &format!("http://{app}:{token}@localhost:{}\n", server.port);
    }
    let file = server.dir.join("credentials");
    fs::write(&file, kept).unwrap();
    let file = file.to_str().unwrap().replace('\\', "/");
    copy.git(&[
        "config",
        "credential.helper",
        &format!("store --file={file}"),
    ]);

    for app in ["shop", "docs"] {
        let (_, told) = server.havn(&["deploy", app, "--push"]);
        // What it says to run, as it says it.
        let mut commands = told.lines().filter_map(|line| line.strip_prefix("git "));
        let add: Vec<_> = commands.next().unwrap().split(' ').collect();
        copy.git(&add);
        let push: Vec<_> = commands.next().unwrap().split(' ').collect();
        has(&copy.git(&push), "remote: v1 is live.");
        copy.git(&["remote", "remove", "havn"]);
    }
}

#[tokio::test]
async fn a_push_waits_behind_a_deploy_and_goes_on_without_its_terminal() {
    if git_is_missing() {
        return;
    }
    let server = Server::start("queue").await;
    let shop = server.address(TOKEN, "shop");
    let copy = Copy::new(&server);
    let mut first = copy
        .command(&["push", "--quiet", &shop, "main"])
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    server
        .until("deploying", |state| !state.deploys.is_empty())
        .await;
    // Ctrl+C.
    first.kill().unwrap();
    first.wait().unwrap();

    copy.commit("index.html", b"two");
    let told = copy.push(&shop, "main");
    has(&told, "remote: Another deploy of this app is under way.");
    has(&told, "remote: v2 is live.");
    let deploys = server.state().await.deploys;
    assert_eq!(deploys.len(), 2);
    assert!(deploys.iter().all(|d| d.state == DeployState::Succeeded));
}

/// A way to `port` that passes on what a client sends while `goes_on`,
/// which is told each piece and how many bytes there were with it.
fn way_to(port: u16, goes_on: impl Fn(&[u8], usize) -> bool + Send + Sync + 'static) -> u16 {
    fn pass_on(mut from: TcpStream, mut to: TcpStream, goes_on: impl Fn(&[u8], usize) -> bool) {
        let (mut piece, mut passed) = (vec![0; 16 * 1024], 0);
        while let Ok(read @ 1..) = from.read(&mut piece) {
            passed += read;
            if !goes_on(&piece[..read], passed) || to.write_all(&piece[..read]).is_err() {
                break;
            }
        }
        for end in [from, to] {
            let _ = end.shutdown(Shutdown::Both);
        }
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let way = listener.local_addr().unwrap().port();
    let goes_on = Arc::new(goes_on);
    thread::spawn(move || {
        for client in listener.incoming() {
            let client = client.unwrap();
            let server = TcpStream::connect(("127.0.0.1", port)).unwrap();
            let back = (server.try_clone().unwrap(), client.try_clone().unwrap());
            let goes_on = Arc::clone(&goes_on);
            thread::spawn(move || pass_on(client, server, |piece, passed| goes_on(piece, passed)));
            thread::spawn(move || pass_on(back.0, back.1, |_, _| true));
        }
    });
    way
}

/// Holds up whoever comes to it until it is opened.
#[derive(Default)]
struct Gate {
    reached: AtomicBool,
    open: AtomicBool,
}

impl Gate {
    fn pass(&self) {
        self.reached.store(true, Ordering::SeqCst);
        Self::wait(&self.open);
    }

    fn until_reached(&self) {
        Self::wait(&self.reached);
    }

    fn open(&self) {
        self.open.store(true, Ordering::SeqCst);
    }

    fn wait(flag: &AtomicBool) {
        let begun = Instant::now();
        while !flag.load(Ordering::SeqCst) {
            assert!(begun.elapsed() < Duration::from_secs(60), "nobody came");
            thread::sleep(Duration::from_millis(10));
        }
    }
}

/// A way to `port` on which a push has asked what is there, and waits at
/// the gate before it sends anything.
fn gated(port: u16) -> (u16, Arc<Gate>) {
    let gate = Arc::new(Gate::default());
    let held = Arc::clone(&gate);
    let way = way_to(port, move |piece, _| {
        if piece.starts_with(b"POST ") {
            held.pass();
        }
        true
    });
    (way, gate)
}

#[tokio::test]
async fn a_push_refused_after_it_was_begun_says_why() {
    if git_is_missing() {
        return;
    }
    let server = Server::start("at-once").await;
    let copy = Copy::new(&server);
    let push = |way: u16, what: &str| {
        let address = address(way, TOKEN, "shop");
        begin(&mut copy.command(&["push", &address, what]))
    };
    // Two at once: neither is there yet when the other asks.
    let (way, second_gate) = gated(server.port);
    let second = push(way, "main:refs/heads/next");
    second_gate.until_reached();
    copy.commit("photo.jpg", &noise(4 * 1024 * 1024));
    let first_gate = Arc::new(Gate::default());
    let held = Arc::clone(&first_gate);
    let way = way_to(server.port, move |_, passed| {
        if passed > 2 * 1024 * 1024 {
            held.pass();
        }
        true
    });
    let first = push(way, "main");
    first_gate.until_reached();
    second_gate.open();
    let (done, told) = second();
    assert!(!done, "{told}");
    has(
        &told,
        "remote: Another push to shop is still arriving. Push again when it is done.",
    );
    assert!(!told.contains("Everything up-to-date"), "{told}");
    first_gate.open();
    let (done, told) = first();
    assert!(done, "{told}");
    has(&told, "remote: v1 is live.");

    // Something is wrong on the server.
    let (way, gate) = gated(server.port);
    let push = push(way, "main:refs/heads/next");
    gate.until_reached();
    fs::remove_file(server.dir.join("data/git/shop.git/HEAD")).unwrap();
    gate.open();
    let (done, told) = push();
    assert!(!done, "{told}");
    has(&told, "remote: Havn's own Git failed: ");
}

#[tokio::test]
async fn a_push_that_is_cut_off_changes_nothing() {
    if git_is_missing() {
        return;
    }
    let server = Server::start("cut").await;
    let copy = Copy::new(&server);
    copy.commit("photo.jpg", &noise(4 * 1024 * 1024));
    let way = way_to(server.port, |_, passed| passed <= 2 * 1024 * 1024);
    copy.refused(&address(way, TOKEN, "shop"));
    assert!(server.state().await.deploys.is_empty());

    let shop = server.address(TOKEN, "shop");
    let told = said(&mut copy.command(&["ls-remote", &shop])).1;
    assert_eq!(told, "", "no branch of it is there");
    has(&copy.push(&shop, "main"), "remote: v1 is live.");
    let objects = server.dir.join("data/git/shop.git/objects");
    let half = fs::read_dir(objects).unwrap().filter(|entry| {
        let name = entry.as_ref().unwrap().file_name();
        name.to_string_lossy().contains("incoming")
    });
    assert_eq!(half.count(), 0, "what had arrived is gone");
}

#[tokio::test]
async fn what_a_power_cut_left_does_not_stop_the_next_push() {
    if git_is_missing() {
        return;
    }
    let server = Server::start("power").await;
    let shop = server.address(TOKEN, "shop");
    let copy = Copy::new(&server);
    copy.push(&shop, "main:refs/heads/next");
    let repository = server.dir.join("data/git/shop.git");
    let plant = |path: &str| fs::write(repository.join(path), "").unwrap();
    plant("HEAD.lock");
    plant("refs/heads/main.lock");
    // With it there Git would never tidy up again, and not say so.
    plant("objects/maintenance.lock");
    fs::create_dir(repository.join("objects/tmp_objdir-incoming-x")).unwrap();
    plant("objects/tmp_objdir-incoming-x/half");
    has(&copy.push(&shop, "main"), "remote: v1 is live.");
    assert!(!repository.join("objects/maintenance.lock").exists());
}

#[tokio::test]
async fn what_was_pushed_is_deployed_after_a_restart() {
    if git_is_missing() {
        return;
    }
    let server = Server::start("restart").await;
    let (done, told) = server.havn(&["deploy", "shop", "--push"]);
    assert!(done, "{told}");
    let remote = format!(
        "git remote add havn http://shop@localhost:{}/git/shop.git\ngit push havn main",
        server.port
    );
    has(&told.replace("\r\n", "\n"), &remote);
    has(&told, "Nothing was pushed to main yet");
    let (done, told) = server.havn(&["deploy", "shop", "--push", "--wait"]);
    assert!(!done && told.contains("Nothing was pushed"), "{told}");

    let mut setup = Setup::new("shop");
    setup.source = Source::Image;
    setup.image = "ghcr.io/acme/shop:1.0".into();
    server.run(Cmd::Configure { setup }).await;
    let copy = Copy::new(&server);
    let told = copy.push(&server.address(TOKEN, "shop"), "main");
    has(
        &told,
        "remote: Kept and not deployed: the source of shop is \"Image\".",
    );

    let server = server.restart().await;
    let (done, told) = server.havn(&["deploy", "shop", "--push", "--wait"]);
    assert!(done, "{told}");
    has(&told, "v1 is live.");
    assert!(
        server.state().await.deploys[0]
            .source
            .starts_with("git main ")
    );
}

#[tokio::test]
async fn an_app_is_deleted_with_its_code() {
    if git_is_missing() {
        return;
    }
    let server = Server::start("delete").await;
    let shop = server.address(TOKEN, "shop");
    let copy = Copy::new(&server);
    copy.push(&shop, "main:refs/heads/next");
    let repository = server.dir.join("data/git/shop.git");
    assert!(repository.join("HEAD").is_file());
    server.run(apps::Cmd::Delete { app: "shop".into() }).await;
    assert!(!repository.exists());
    has(&copy.refused(&shop), "remote: There is no app called shop.");

    let begun = Instant::now();
    while entries(&server.dir.join("data/git")) > 0 {
        assert!(
            begun.elapsed() < Duration::from_secs(20),
            "it is still there"
        );
        thread::sleep(Duration::from_millis(50));
    }
}

fn entries(folder: &Path) -> usize {
    fs::read_dir(folder).unwrap().count()
}

#[tokio::test]
async fn a_server_without_git_refuses_a_push_in_plain_words() {
    if git_is_missing() {
        return;
    }
    let nowhere = |process: &mut Process| {
        process.env("PATH", "");
    };
    let server = Server::start_with("no-git", nowhere).await;
    server.create("shop").await;
    let copy = Copy::new(&server);
    let told = copy.refused(&server.address(TOKEN, "shop"));
    has(
        &told,
        "remote: Havn cannot build from code: git is not installed on its server.",
    );
    let (done, told) = server.havn(&["deploy", "shop", "--push"]);
    assert!(!done);
    has(&told, "Install git there and start Havn again");
}

//! The engine on the mock runtime, as a [`Backend`] the UI's test harness
//! can drive: commands are answered at once, and each second of waiting is
//! one tick of the engine with its ops carried out before the next.
//!
//! Time is a clock of the test's own, so a test that waits a minute takes
//! no time at all and runs the same every time.

#![allow(dead_code)] // each test file uses its own part of this

pub mod authenticator;
pub mod logs;
pub mod objects;
pub mod people;
pub mod servers;
pub mod tls;

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::stream::{self, StreamExt as _};
use havn_engine::builds::Pieces;
use havn_engine::host::{HostLoad, HostSurvey};
use havn_engine::notify::{Failure, Mail, MailAccount, Sent};
use havn_engine::remote::{Files, Opened, Place, Remote, Stored};
use havn_engine::{
    Actor, Admission, Clock, Config, Engine, GitRemote, Host, HostProbe, Notifier, Offer, Settle,
    Through, backup,
};
use havn_runtime_api::{ContainerRuntime, ListFilter};
use havn_runtime_mock::MockRuntime;
use havn_types::Timestamp;
use havn_ui_contract::data::alerts::channels::ChannelKind;
use havn_ui_contract::data::audit::Via;
use havn_ui_contract::data::{Backend, Command, Download, Event, Outcome, Snapshot, system};
use havn_ui_core::Route;
use havn_ui_demo::Harness;

/// Saturday 19 December 2026, 15:58 UTC, like the simulation.
const START: i64 = 1_797_695_880_000;

pub struct ManualClock(AtomicI64);

impl ManualClock {
    fn advance(&self, millis: u64) {
        self.0
            .fetch_add(i64::try_from(millis).unwrap_or(i64::MAX), Ordering::SeqCst);
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Timestamp {
        Timestamp::from_millis(self.0.load(Ordering::SeqCst))
    }
}

/// A host that cannot be read: the engine shows only what the runtime
/// says, the same on every machine the tests run on.
pub struct Unreadable;

impl HostProbe for Unreadable {
    fn load(&self) -> Option<HostLoad> {
        None
    }

    fn survey(&self) -> Option<HostSurvey> {
        None
    }
}

/// A Git host that answers as the test tells it: every branch of every
/// repository is at [`FakeGit::head`], except in a repository whose address
/// holds `missing`. What is in one whose address holds `fail` does not
/// build. It remembers the tokens it was given.
#[derive(Debug, Default)]
pub struct FakeGit {
    pub head: Mutex<String>,
    pub tokens: Mutex<Vec<Option<String>>>,
}

impl FakeGit {
    pub fn at(commit: &str) -> Arc<Self> {
        let git = Self::default();
        commit.clone_into(&mut git.head.lock().unwrap());
        Arc::new(git)
    }

    pub fn moves_to(&self, commit: &str) {
        commit.clone_into(&mut self.head.lock().unwrap());
    }
}

#[async_trait::async_trait]
impl GitRemote for FakeGit {
    async fn head(
        &self,
        repository: &str,
        _reference: &str,
        token: Option<&str>,
    ) -> Result<String, String> {
        self.tokens.lock().unwrap().push(token.map(str::to_owned));
        if repository.contains("missing") {
            return Err("it was not found".to_owned());
        }
        Ok(self.head.lock().unwrap().clone())
    }

    fn archive(&self, repository: &str, commit: &str, folder: &str, token: Option<&str>) -> Pieces {
        self.tokens.lock().unwrap().push(token.map(str::to_owned));
        let mut files = vec!["Dockerfile", "Dockerfile.debug", "Dockerfile.other"];
        files.extend(repository.contains("fail").then_some("fail"));
        tar_of(&files, &format!("{commit}:{folder}"))
    }
}

/// A tar of `files`, each of which holds `content`.
pub fn tar_of(files: &[&str], content: &str) -> Pieces {
    let mut tar = tar::Builder::new(Vec::new());
    for file in files {
        let mut header = tar::Header::new_gnu();
        header.set_size(content.len() as u64);
        tar.append_data(&mut header, file, content.as_bytes())
            .unwrap();
    }
    stream::iter([Ok(tar.into_inner().unwrap())]).boxed()
}

/// Writes down what it is asked to send, and answers as told.
#[derive(Debug, Default)]
pub struct Capture {
    /// Each POST: the address and the body.
    pub sent: Mutex<Vec<(String, String)>>,
    pub mails: Mutex<Vec<(MailAccount, Mail)>>,
    /// Why nothing posted arrives, if nothing does.
    pub failure: Mutex<Option<String>>,
    /// The same for email.
    pub mail_failure: Mutex<Option<Failure>>,
    /// The address email is refused for, while the others get theirs.
    pub refused: Mutex<Option<String>>,
}

impl Notifier for Capture {
    fn post_json<'a>(&'a self, _channel: ChannelKind, url: &'a str, body: &'a str) -> Sent<'a> {
        let post = (url.to_owned(), body.to_owned());
        self.sent.lock().unwrap().push(post);
        let answer = self.failure.lock().unwrap().clone();
        Box::pin(async move { answer.map_or(Ok(()), |why| Err(Failure::Channel(why))) })
    }

    fn send_mail<'a>(&'a self, account: &'a MailAccount, mail: &'a Mail) -> Sent<'a> {
        let sent = (account.clone(), mail.clone());
        self.mails.lock().unwrap().push(sent);
        let refused = self.refused.lock().unwrap().clone();
        let refused = refused.filter(|address| mail.to.contains(address));
        let refused = refused.map(|address| Failure::Reader(format!("no such user: {address}")));
        let answer = self.mail_failure.lock().unwrap().clone().or(refused);
        Box::pin(async move { answer.map_or(Ok(()), Err) })
    }
}

/// Storage on another server: a folder of the test's own, whatever the
/// place asked for.
#[derive(Debug)]
pub struct FakeRemote {
    pub folder: PathBuf,
    /// While set, nobody gets in, for this reason.
    pub trouble: Mutex<Option<String>>,
    /// The key may not delete anything.
    pub keeps_all: AtomicBool,
    /// The key may not read a file.
    pub gives_nothing: AtomicBool,
    /// The connection breaks in the middle of every file sent.
    pub breaks_off: AtomicBool,
    /// Where Havn went, and how.
    pub visits: Mutex<Vec<Place>>,
}

/// The key the fake server shows.
pub const HOST_KEY: &str = "SHA256:the-first-key";

impl FakeRemote {
    pub fn new(test: &str) -> Arc<Self> {
        let folder = fresh_dir(&format!("{test}-elsewhere"));
        std::fs::create_dir_all(&folder).unwrap();
        Arc::new(Self {
            folder,
            trouble: Mutex::default(),
            keeps_all: AtomicBool::new(false),
            gives_nothing: AtomicBool::new(false),
            breaks_off: AtomicBool::new(false),
            visits: Mutex::default(),
        })
    }

    pub fn fails_with(&self, why: &str) {
        *self.trouble.lock().unwrap() = Some(why.to_owned());
    }

    pub fn works_again(&self) {
        *self.trouble.lock().unwrap() = None;
    }

    /// Another Havn puts `contents` there as `name`, `at` that time.
    pub fn leave(&self, name: &str, contents: &str, at: Timestamp) -> PathBuf {
        let path = self.folder.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, contents).unwrap();
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        let since = Duration::from_millis(at.as_millis().unsigned_abs());
        file.set_modified(std::time::UNIX_EPOCH + since).unwrap();
        path
    }

    /// The files in `folder` there, sorted.
    pub fn names(&self, folder: &str) -> Vec<String> {
        let entries = std::fs::read_dir(self.folder.join(folder));
        let mut names: Vec<String> = entries
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| entry.path().is_file())
            .map(|entry| entry.file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}

#[async_trait::async_trait]
impl Remote for FakeRemote {
    async fn open(&self, place: &Place) -> Result<Opened, String> {
        self.visits.lock().unwrap().push(place.clone());
        if let Some(why) = self.trouble.lock().unwrap().clone() {
            return Err(why);
        }
        let host_key = matches!(place, Place::Sftp { .. }).then(|| HOST_KEY.to_owned());
        Ok(Opened {
            files: Box::new(FakeFiles {
                folder: self.folder.clone(),
                keeps_all: self.keeps_all.load(Ordering::SeqCst),
                gives_nothing: self.gives_nothing.load(Ordering::SeqCst),
                breaks_off: self.breaks_off.load(Ordering::SeqCst),
            }),
            host_key,
        })
    }
}

/// What a [`FakeRemote`] was like when Havn got in.
struct FakeFiles {
    folder: PathBuf,
    keeps_all: bool,
    gives_nothing: bool,
    breaks_off: bool,
}

/// What the name of a file that is not whole yet ends with.
const PARTIAL: &str = ".partial";

#[async_trait::async_trait]
impl Files for FakeFiles {
    async fn put(&self, file: &Path, name: &str) -> Result<(), String> {
        let to = self.folder.join(name);
        std::fs::create_dir_all(to.parent().unwrap()).unwrap();
        if self.breaks_off {
            std::fs::write(self.folder.join(format!("{name}{PARTIAL}")), "half").unwrap();
            return Err("the connection broke".to_owned());
        }
        std::fs::copy(file, to).map_err(|error| error.to_string())?;
        Ok(())
    }

    async fn get(&self, name: &str, file: &Path) -> Result<(), String> {
        if self.gives_nothing {
            return Err("the key may not read".to_owned());
        }
        std::fs::copy(self.folder.join(name), file)
            .map_err(|_| format!("there is no file called {name} there"))?;
        Ok(())
    }

    async fn list(&self, folder: &str) -> Result<Vec<Stored>, String> {
        let entries = std::fs::read_dir(self.folder.join(folder));
        Ok(entries
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| entry.path().is_file())
            .map(|entry| Stored {
                name: entry.file_name().into_string().unwrap(),
                size: entry.metadata().unwrap().len(),
                modified: entry
                    .metadata()
                    .unwrap()
                    .modified()
                    .ok()
                    .map(Timestamp::from_system_time),
            })
            .filter(|file| !file.name.ends_with(PARTIAL))
            .collect())
    }

    async fn delete(&self, name: &str) -> Result<(), String> {
        if self.keeps_all {
            return Err("the key may not delete".to_owned());
        }
        let _ = std::fs::remove_file(self.folder.join(name));
        Ok(())
    }

    async fn clear_unfinished(&self, start: &str) -> Result<(), String> {
        let (folder, start) = start.rsplit_once('/').unwrap_or(("", start));
        let folder = self.folder.join(folder);
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            let name = entry.file_name().into_string().unwrap();
            if name.starts_with(start) && name.ends_with(PARTIAL) {
                std::fs::remove_file(entry.path()).unwrap();
            }
        }
        Ok(())
    }
}

pub struct Sim {
    pub engine: Engine,
    /// Who the UI in front of this engine is: [`admin`] unless a test
    /// signs someone in.
    pub actor: Actor,
    /// The runtime, to look at and to make things go wrong in.
    pub mock: MockRuntime,
    pub dir: PathBuf,
    config: Config,
    clock: Arc<ManualClock>,
    tokio: tokio::runtime::Runtime,
    queue: Vec<(u64, Command)>,
    carry: u64,
}

thread_local! {
    /// The folders of the test that runs on this thread. They go with it.
    static FOLDERS: Folders = const { Folders(RefCell::new(Vec::new())) };
}

struct Folders(RefCell<Vec<PathBuf>>);

impl Drop for Folders {
    fn drop(&mut self) {
        for folder in self.0.take() {
            let _ = std::fs::remove_dir_all(folder);
        }
    }
}

/// A data directory of its own for each test, empty at the start and gone
/// after its end.
pub fn fresh_dir(test: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("havn-engine-{test}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    FOLDERS.with(|folders| folders.0.borrow_mut().push(dir.clone()));
    dir
}

pub fn admin() -> Actor {
    Actor {
        name: "admin".to_owned(),
        via: Via::WebUi,
        address: "127.0.0.1".to_owned(),
        through: Through::Trusted,
    }
}

impl Sim {
    /// A fresh installation, kept in `dir`.
    pub fn start(dir: &Path) -> Self {
        Self::start_with(dir, |_| {})
    }

    /// A fresh installation on a host that says what `host` says.
    pub fn start_on(dir: &Path, host: Host) -> Self {
        Self::start_with(dir, |config| config.host = host)
    }

    /// A fresh installation, kept in `dir`, started with what `edit` sets.
    pub fn start_with(dir: &Path, edit: impl FnOnce(&mut Config)) -> Self {
        let mut config = Config::new("local");
        config.data_dir = Some(dir.to_owned());
        config.stop_grace = Duration::ZERO;
        config.settle = Settle::Inline;
        config.host = Host::new(Unreadable);
        edit(&mut config);
        Self::open(config, MockRuntime::default(), START)
    }

    /// The same as this one was at its start, in the empty folder `dir`, on
    /// an engine that does not answer yet.
    pub fn anew_on_a_silent_engine(&self, dir: &Path) -> Self {
        let mut config = self.config.clone();
        config.data_dir = Some(dir.to_owned());
        let mock = MockRuntime::default();
        mock.go_silent(true);
        Self::open(config, mock, START)
    }

    fn open(config: Config, mock: MockRuntime, at: i64) -> Self {
        let tokio = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let clock = Arc::new(ManualClock(AtomicI64::new(at)));
        let runtime: Arc<dyn ContainerRuntime> = Arc::new(mock.clone());
        let engine = tokio
            .block_on(Engine::start(runtime, clock.clone(), config.clone()))
            .unwrap();
        Self {
            engine,
            actor: admin(),
            mock,
            dir: config.data_dir.clone().unwrap_or_default(),
            config,
            clock,
            tokio,
            queue: Vec::new(),
            carry: 0,
        }
    }

    /// Another Havn, a fresh one kept in `dir`, on the same container engine.
    pub fn beside(&self, dir: &Path) -> Self {
        let mut config = self.config.clone();
        config.data_dir = Some(dir.to_owned());
        let at = self.clock.now().as_millis();
        Self::open(config, self.mock.clone(), at)
    }

    /// Havn stops and starts again from its file. With `same_runtime` the
    /// containers are still there, as with Docker; without, they are gone,
    /// as with the mock runtime, and must be started again.
    pub fn restart(self, same_runtime: bool) -> Self {
        self.restart_as(same_runtime, |_| {})
    }

    /// The same, started with what `edit` sets.
    pub fn restart_as(self, same_runtime: bool, edit: impl FnOnce(&mut Config)) -> Self {
        let at = self.clock.now().as_millis();
        let mock = if same_runtime {
            self.mock.clone()
        } else {
            MockRuntime::default()
        };
        let mut config = self.config.clone();
        edit(&mut config);
        let actor = self.actor.clone();
        drop(self);
        let mut sim = Self::open(config, mock, at);
        // Sessions are kept on disk, so whoever was signed in still is.
        sim.actor = actor;
        sim
    }

    /// The next saves of the state fail, until [`Sim::can_save`].
    pub fn cannot_save(&self) {
        std::fs::create_dir(self.dir.join("state.json.partial")).unwrap();
    }

    pub fn can_save(&self) {
        std::fs::remove_dir(self.dir.join("state.json.partial")).unwrap();
    }

    /// Havn's own backup is brought back on another server, which has nothing,
    /// and Havn starts there. Nothing is heard of the old one from then on.
    pub fn moved(mut self, test: &str) -> Self {
        let own = fresh_dir(&format!("{test}-own"));
        std::fs::create_dir_all(&own).unwrap();
        let set = system::Cmd::SetBackupTarget {
            address: own.to_str().unwrap().into(),
            login: None,
        };
        self.engine.execute(&admin(), set.into()).unwrap();
        self.pass(3);
        let fresh = fresh_dir(&format!("{test}-fresh"));
        let key = self.dir.join(havn_engine::secrets::KEY_FILE);
        backup::restore(&own, &key, &fresh, self.clock.now()).unwrap();
        self.restart_as(false, |config| config.data_dir = Some(fresh))
    }

    /// Havn is killed and starts again from the copy of its files in `dir`,
    /// its containers still there.
    pub fn restart_in(self, dir: PathBuf) -> Self {
        self.restart_set(|config| config.data_dir = Some(dir))
    }

    /// Havn stops and starts again with the settings that `edit` changed.
    pub fn restart_set(mut self, edit: impl FnOnce(&mut Config)) -> Self {
        edit(&mut self.config);
        self.restart(true)
    }

    /// Asks Havn to stop, the way a server is stopped, and waits for that.
    pub fn stop(&self) {
        let run = self.engine.clone().run(std::future::ready(()));
        self.tokio.block_on(run);
    }

    /// Sends `command` as the API does: admitted first, and answered as
    /// `actor`, whose reason is `reason`.
    pub fn ask_as(&self, actor: &Actor, command: Command, reason: Option<&str>) -> Outcome {
        match self.engine.admit(actor, &command) {
            Admission::Go => self.tokio.block_on(self.engine.answer(actor, command)),
            Admission::Deny(refusal) => self.engine.deny(actor, &command, refusal),
            Admission::Hold => self.engine.hold(actor, command, reason),
        }
    }

    /// The same as whoever the UI in front of this engine belongs to.
    pub fn ask(&self, command: impl Into<Command>) -> Outcome {
        self.ask_as(&self.actor, command.into(), None)
    }

    /// The state as the UI in front of this engine is shown it.
    pub fn data(&self) -> Snapshot {
        self.engine.view(&self.actor).1
    }

    /// Fetches `file` as `actor`'s browser would, which uses it up.
    pub fn fetch(&self, actor: &Actor, file: &Download) -> Option<Offer> {
        let secret = file.address.strip_prefix("/api/ui/v1/files/").unwrap();
        self.engine.download(actor, secret, true)
    }

    /// Lets `seconds` pass, a tick each.
    pub fn pass(&mut self, seconds: u64) {
        for _ in 0..seconds {
            self.clock.advance(1_000);
            self.tokio.block_on(self.engine.tick());
        }
    }

    /// One tick, in which what waits for something outside waits for as long
    /// as it is ready to.
    pub fn outwait(&mut self) {
        self.clock.advance(1_000);
        self.tokio.block_on(async {
            tokio::time::pause();
            let tick = self.engine.tick();
            tokio::pin!(tick);
            loop {
                tokio::select! {
                    biased;
                    () = &mut tick => break,
                    () = tokio::time::advance(Duration::from_secs(10)) => {}
                }
            }
            tokio::time::resume();
        });
    }

    /// Waits for `future`, with a second passing whenever it waits too.
    pub fn drive<T>(&self, future: impl Future<Output = T>) -> T {
        self.tokio.block_on(async {
            tokio::pin!(future);
            loop {
                tokio::select! {
                    biased;
                    done = &mut future => return done,
                    () = tokio::time::sleep(Duration::from_millis(1)) => {}
                }
                self.clock.advance(1_000);
                self.engine.tick().await;
            }
        })
    }

    /// Lets `seconds` pass at once, with one tick at the end: for days
    /// going by, when only the clock matters.
    pub fn jump(&mut self, seconds: u64) {
        self.clock.advance(seconds * 1_000);
        self.tokio.block_on(self.engine.tick());
    }

    /// The server's clock turns out to be `seconds` ahead, and is set right.
    pub fn set_back(&mut self, seconds: i64) {
        self.clock.0.fetch_sub(seconds * 1_000, Ordering::SeqCst);
        self.tokio.block_on(self.engine.tick());
    }

    /// Makes the runtime container behind `id` exit as if it crashed.
    pub fn crash(&self, id: &str, exit_code: i64) {
        let containers = self
            .tokio
            .block_on(self.mock.list(&ListFilter {
                include_stopped: true,
                ..ListFilter::default()
            }))
            .unwrap();
        let container = containers
            .into_iter()
            .find(|info| info.labels.get("havn.container").map(String::as_str) == Some(id))
            .unwrap_or_else(|| panic!("the runtime has no container {id}"));
        self.mock.crash(&container.id, exit_code).unwrap();
    }

    /// How many containers the runtime has, running or not.
    pub fn runtime_containers(&self) -> usize {
        self.tokio
            .block_on(self.mock.list(&ListFilter {
                include_stopped: true,
                ..ListFilter::default()
            }))
            .unwrap()
            .len()
    }

    /// Stops Havn, changes the `world` in its state file with `edit`, and
    /// starts it again. How a state that an earlier Havn saved is loaded.
    pub fn restart_with(self, edit: impl FnOnce(&mut serde_json::Value)) -> Self {
        let file = self.dir.join("state.json");
        let mut state: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        edit(&mut state["world"]);
        std::fs::write(&file, serde_json::to_vec(&state).unwrap()).unwrap();
        self.restart(true)
    }

    /// A UI in front of this engine, signed in, at `route`.
    pub fn harness(self, route: Route) -> Harness<Sim> {
        let data = self.data();
        Harness::over(self, data, route)
    }
}

impl Backend for Sim {
    fn submit(&mut self, id: u64, command: Command) {
        self.queue.push((id, command));
    }

    fn advance(&mut self, millis: u64) -> Vec<Event> {
        let answers: Vec<Event> = std::mem::take(&mut self.queue)
            .into_iter()
            .map(|(id, command)| {
                let outcome = self.ask(command);
                Event::Done { id, outcome }
            })
            .collect();
        self.carry += millis;
        while self.carry >= 1_000 {
            self.carry -= 1_000;
            self.clock.advance(1_000);
            self.tokio.block_on(self.engine.tick());
        }
        // The state first, so an answer is read against what it changed.
        let mut events = vec![Event::Snapshot(Arc::new(self.data()))];
        events.extend(answers);
        events
    }
}

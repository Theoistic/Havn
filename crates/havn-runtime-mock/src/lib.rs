//! An in-memory [`ContainerRuntime`] with no engine behind it.
//!
//! It exists for two reasons:
//! - it is the second backend that keeps the plug-in boundary honest:
//!   `havn-engine` and the conformance suite run against it in CI;
//! - `havn server --runtime mock` gives UI and API work a fleet with moving
//!   metrics on a machine without Docker.
//!
//! Containers "run" as records in a map and report synthetic load. Images
//! and volumes have made-up sizes derived from their names. What
//! containers write is described in [`output`]: one-off commands are
//! played by a few simple rules, and services can be made to chatter. A
//! command run inside a container answers from a short script (see
//! [`scripted`]), and can put what it is sent into a file there.

mod archive;
mod output;
mod scripted;
mod synthetic;
mod volume;

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use async_trait::async_trait;
use futures_util::{StreamExt, TryStreamExt, stream};
use havn_runtime_api::{
    ArchiveStream, BuildContext, BuildEvent, BuildStream, ContainerInfo, ContainerRuntime,
    ContainerSpec, ContainerUsage, DiskUsage, Event, EventKind, EventStream, ExecEvent, ExecInput,
    ExecSession, ExecSpec, ImageRef, ImageUsage, ListFilter, LogLine, LogOpts, LogSource,
    LogStream, Mount, MountSource, RegistryAuth, Result, RuntimeCaps, RuntimeConfig, RuntimeError,
    RuntimeFactory, RuntimeInfo, StatsSample, StatsStream, TtySize, VolumeUsage, labels,
};
use havn_types::{ByteSize, ContainerId, ContainerState, HealthState, ImageId, Timestamp};
use tokio::sync::{broadcast, watch};
use tokio_stream::wrappers::{BroadcastStream, IntervalStream};

use crate::output::{Cursor, Output};
use crate::synthetic::{SyntheticLoad, stable_hash};
use crate::volume::Volume;

/// The name that selects this backend in a [`havn_runtime_api::RuntimeRegistry`].
pub const RUNTIME_NAME: &str = "mock";

#[derive(Clone, Debug)]
pub struct MockConfig {
    /// How often a stats stream yields a sample per container.
    pub stats_interval: Duration,
}

impl Default for MockConfig {
    fn default() -> Self {
        Self {
            stats_interval: Duration::from_secs(1),
        }
    }
}

/// Cheap to clone; clones share the same containers.
#[derive(Clone, Default)]
pub struct MockRuntime {
    inner: Arc<Inner>,
}

struct Inner {
    config: MockConfig,
    state: Mutex<State>,
    events: broadcast::Sender<Event>,
    /// Counts every line written and every change of state, so a reader
    /// following a log knows when to look again.
    written: watch::Sender<u64>,
}

#[derive(Default)]
struct State {
    next_id: u64,
    /// Pulled and built images by reference. One image can have several.
    images: BTreeMap<String, ImageId>,
    containers: BTreeMap<ContainerId, Entry>,
    /// Named volumes. Like Docker, a volume is made when a container that
    /// mounts it is created, and stays when the container goes.
    volumes: BTreeMap<String, Volume>,
    /// How often a running service writes a made-up line. `None`: never.
    chatter: Option<Duration>,
    /// Decides what commands run in containers print, when a test asks.
    exec: Option<Responder>,
    /// Programs that never end when they are run in a container.
    hanging: BTreeSet<String>,
    /// The answer to the next command with this in it is lost, when a test
    /// asks.
    answer_lost: Option<String>,
    /// Containers that cannot be removed, when a test asks.
    stuck: BTreeSet<ContainerId>,
    /// Containers whose log does not open, when a test asks.
    sealed: BTreeSet<ContainerId>,
    /// Pulls wait, when a test asks.
    pulls_held: bool,
    /// Pulls fail, when a test asks.
    pulls_refused: bool,
    reserved_names: BTreeSet<String>,
    /// Nobody is told which containers there are, when a test asks.
    silent: bool,
    /// How much of what is copied out of a container comes before the tar
    /// ends without a word, when a test asks.
    copies_cut: Option<usize>,
    /// The next copy out of a container stops coming half-way without
    /// ending, when a test asks.
    copy_stalls: bool,
    /// How many of the next copies into a container break off half-way, when
    /// a test asks.
    copies_refused: usize,
    /// Whoever asks which containers there are waits, when a test asks.
    hangs: bool,
    /// What commands run in containers were given to read, by the command.
    typed: BTreeMap<Vec<String>, Vec<u8>>,
}

struct Entry {
    info: ContainerInfo,
    /// What it was created from, for tests to look at.
    spec: ContainerSpec,
    load: SyntheticLoad,
    output: Output,
    /// What commands in it put into files, by path.
    files: BTreeMap<String, Vec<u8>>,
}

impl Entry {
    /// The named volumes it mounts.
    fn volumes(&self) -> impl Iterator<Item = &str> {
        self.spec
            .mounts
            .iter()
            .filter_map(|mount| match &mount.source {
                MountSource::Volume(name) => Some(name.as_str()),
                MountSource::HostPath(_) => None,
            })
    }
}

/// What an exported image begins with; its name follows.
const EXPORTED: &str = "mock image ";

/// How long a reader following a log waits before looking again by
/// itself, for what containers do as real time passes (a command's sleep
/// ending, chatter).
const FOLLOW_POLL: Duration = Duration::from_millis(250);

/// A command run in a mock container, as a responder sees it.
#[derive(Clone, Debug)]
pub struct ExecCall {
    pub container: ContainerInfo,
    /// What the container mounts, so a responder can stand in for a
    /// command that writes to a mounted directory.
    pub mounts: Vec<Mount>,
    /// The files earlier commands in the container wrote, by path.
    pub files: BTreeMap<String, Vec<u8>>,
    pub spec: ExecSpec,
}

/// What a command run in a mock container prints, and how it ends.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExecReply {
    pub code: i64,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

type Responder = Arc<dyn Fn(&ExecCall) -> ExecReply + Send + Sync>;

impl MockRuntime {
    pub fn new(config: MockConfig) -> Self {
        Self {
            inner: Arc::new(Inner::new(config)),
        }
    }

    /// Makes a running container exit as if its process had crashed.
    /// For tests of restart handling and rollbacks.
    pub fn crash(&self, id: &ContainerId, exit_code: i64) -> Result<()> {
        let mut state = self.inner.state();
        let entry = state.entry(id)?;
        if !entry.info.state.is_running() {
            return Ok(());
        }
        entry.info.state = ContainerState::Exited;
        entry.info.exit_code = Some(exit_code);
        drop(state);
        self.inner.emit(id, EventKind::Died { exit_code });
        Ok(())
    }

    /// Makes every removal of container `id` fail, as when an engine cannot
    /// let go of one, until it is let go.
    pub fn refuse_removal(&self, id: &ContainerId, refuse: bool) {
        let stuck = &mut self.inner.state().stuck;
        if refuse {
            stuck.insert(id.clone());
        } else {
            stuck.remove(id);
        }
    }

    /// Makes the engine refuse to say which containers there are, as one that
    /// restarts. The containers go on.
    pub fn go_silent(&self, silent: bool) {
        self.inner.state().silent = silent;
    }

    /// Makes everyone who asks which containers there are wait for an answer,
    /// as with an engine that hangs, until it is let go.
    pub fn hang(&self, hang: bool) {
        self.inner.state().hangs = hang;
        self.inner.touch();
    }

    /// Makes whoever opens the log of `id` wait, as with one that an engine
    /// takes long to read, or lets them have it again.
    pub fn seal_log(&self, id: &ContainerId, seal: bool) {
        let sealed = &mut self.inner.state().sealed;
        if seal {
            sealed.insert(id.clone());
        } else {
            sealed.remove(id);
        }
        self.inner.touch();
    }

    /// Puts something else under the name of `image`, as whoever has got into
    /// a server can.
    pub fn swap_image(&self, image: &ImageRef) {
        let id = ImageId::new("mock:something-else");
        let images = &mut self.inner.state().images;
        images.insert(image.as_str().to_owned(), id);
    }

    /// Makes every pull of an image wait until it is let go, as with a
    /// registry that is slow.
    pub fn hold_pulls(&self, hold: bool) {
        self.inner.state().pulls_held = hold;
        self.inner.touch();
    }

    /// Makes every pull of an image fail, as when there is no way to the
    /// registry, until that is over. The images that are here stay.
    pub fn refuse_pulls(&self, refuse: bool) {
        self.inner.state().pulls_refused = refuse;
    }

    /// Has `name` taken by a container that is not listed, as while an
    /// engine is still making it.
    pub fn reserve_name(&self, name: &str, reserved: bool) {
        let names = &mut self.inner.state().reserved_names;
        if reserved {
            names.insert(name.to_owned());
        } else {
            names.remove(name);
        }
    }

    /// Makes running services write a made-up line every `every`, or stop
    /// doing so with `None`. Off unless asked for, so tests stay the same
    /// on every run.
    pub fn set_chatter(&self, every: Option<Duration>) {
        self.inner.state().chatter = every;
    }

    /// Writes `line` to the log of container `id`, as its process would.
    pub fn write_log(&self, id: &ContainerId, source: LogSource, line: &str) -> Result<()> {
        self.inner.state().entry(id)?.output.write(source, line);
        self.inner.touch();
        Ok(())
    }

    /// The containers carrying the label `key` with `value`, running or not.
    pub fn labelled(&self, key: &str, value: &str) -> Vec<ContainerId> {
        self.inner
            .state()
            .containers
            .values()
            .filter(|entry| entry.info.labels.get(key).map(String::as_str) == Some(value))
            .map(|entry| entry.info.id.clone())
            .collect()
    }

    /// What container `id` was created from: its environment, limits and
    /// the rest. For tests of what Havn asks a runtime for.
    pub fn spec(&self, id: &ContainerId) -> Result<ContainerSpec> {
        Ok(self.inner.state().entry(id)?.spec.clone())
    }

    /// Decides what commands run in its containers print. Without one, a
    /// few shell builtins answer (see [`scripted`]) and every other command
    /// succeeds and prints nothing: nothing really runs.
    pub fn respond_to_exec(
        &self,
        responder: impl Fn(&ExecCall) -> ExecReply + Send + Sync + 'static,
    ) {
        self.inner.state().exec = Some(Arc::new(responder));
    }

    /// From now on `program` never ends when it is run in a container.
    pub fn hang_exec(&self, program: &str) {
        self.inner.state().hanging.insert(program.to_owned());
    }

    /// Loses the answer to the next command with `text` in it, as when the
    /// connection ends meanwhile: the command has done its work.
    pub fn lose_answer(&self, text: &str) {
        self.inner.state().answer_lost = Some(text.to_owned());
    }

    /// Writes a file onto the volume `name`, as a container of an app would.
    pub fn write_to_volume(&self, name: &str, path: &str, contents: &[u8]) -> Result<()> {
        let mut state = self.inner.state();
        let volume = state.volumes.get_mut(name);
        let volume = volume.ok_or_else(|| RuntimeError::not_found("volume", name))?;
        volume.write(path, contents);
        Ok(())
    }

    /// The files on the volume `name`, by path. None if there is no such
    /// volume.
    pub fn files_on_volume(&self, name: &str) -> BTreeMap<String, Vec<u8>> {
        let state = self.inner.state();
        let volume = state.volumes.get(name);
        volume.map(Volume::contents).unwrap_or_default()
    }

    /// Ends what is copied out of a container after `most` bytes without a
    /// word, as an engine does when a file becomes shorter meanwhile, until
    /// it is told `None`.
    pub fn cut_copies(&self, most: Option<usize>) {
        self.inner.state().copies_cut = most;
    }

    /// Makes the next copy out of a container stop coming half-way without
    /// ending, as from an engine that hangs.
    pub fn stall_next_copy(&self) {
        self.inner.state().copy_stalls = true;
    }

    /// Makes the next `times` copies into a container break off after the
    /// first file.
    pub fn refuse_copies(&self, times: usize) {
        self.inner.state().copies_refused = times;
    }

    /// What commands run in its containers were given to read, by the
    /// command.
    pub fn typed(&self) -> BTreeMap<Vec<String>, Vec<u8>> {
        self.inner.state().typed.clone()
    }

    /// Says from now on that what container `id` serves is published at
    /// `endpoint`. Nothing listens there but what a test puts there.
    pub fn publish(&self, id: &ContainerId, endpoint: SocketAddr) -> Result<()> {
        self.inner.state().entry(id)?.info.endpoint = Some(endpoint);
        Ok(())
    }

    /// The named volumes that exist, by name.
    pub fn volumes(&self) -> Vec<String> {
        self.inner.state().volumes.keys().cloned().collect()
    }

    fn input(&self, spec: &ExecSpec) -> Box<dyn ExecInput> {
        Box::new(Typed {
            inner: Arc::clone(&self.inner),
            command: spec.command.clone(),
        })
    }
}

/// Keeps what a command is given to read, which nothing reads.
struct Typed {
    inner: Arc<Inner>,
    command: Vec<String>,
}

#[async_trait]
impl ExecInput for Typed {
    async fn write(&mut self, data: &[u8]) -> Result<()> {
        let mut state = self.inner.state();
        let typed = state.typed.entry(self.command.clone()).or_default();
        typed.extend_from_slice(data);
        Ok(())
    }

    async fn resize(&mut self, _size: TtySize) -> Result<()> {
        Ok(())
    }
}

impl Default for Inner {
    fn default() -> Self {
        Self::new(MockConfig::default())
    }
}

impl Inner {
    fn new(config: MockConfig) -> Self {
        let (events, _) = broadcast::channel(256);
        let (written, _) = watch::channel(0);
        Self {
            config,
            state: Mutex::default(),
            events,
            written,
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        // The state stays consistent even if a holder panicked: every
        // critical section is a few field writes.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Tells readers following a log to look again.
    fn touch(&self) {
        self.written.send_modify(|count| *count += 1);
    }

    async fn wait_while(&self, held: impl Fn(&State) -> bool) {
        let mut changes = self.written.subscribe();
        while held(&self.state()) {
            // Fails only when the runtime is gone, and then nobody waits.
            let _ = changes.changed().await;
        }
    }

    fn emit(&self, container: &ContainerId, kind: EventKind) {
        self.touch();
        let event = Event {
            at: now(),
            container: container.clone(),
            kind,
        };
        // Sending fails only when nobody is subscribed, which is fine.
        let _ = self.events.send(event);
    }

    fn sample(&self, ids: &[ContainerId]) -> Vec<StatsSample> {
        let at = now();
        let instant = Instant::now();
        let mut state = self.state();
        ids.iter()
            .filter_map(|id| {
                let entry = state.containers.get_mut(id)?;
                entry.info.state.is_running().then(|| {
                    entry
                        .load
                        .sample(instant, at, id, entry.info.resources.memory)
                })
            })
            .collect()
    }

    /// Lets real time pass for what containers do by themselves: commands
    /// play on and may end, chatty services write.
    fn advance(&self) {
        let now = Instant::now();
        let mut state = self.state();
        let chatter = state.chatter;
        let mut ended = Vec::new();
        let mut wrote = false;
        for (id, entry) in &mut state.containers {
            if !entry.info.state.is_running() {
                continue;
            }
            let before = entry.output.end();
            if let Some(exit_code) = entry.output.play(now) {
                entry.info.state = ContainerState::Exited;
                entry.info.exit_code = Some(exit_code);
                ended.push((id.clone(), exit_code));
            } else if let Some(every) = chatter {
                entry.output.chatter(&entry.info.name, every, now);
            }
            wrote |= entry.output.end() != before;
        }
        drop(state);
        if wrote {
            self.touch();
        }
        for (id, exit_code) in ended {
            self.emit(&id, EventKind::Died { exit_code });
        }
    }

    /// What a reader of `id`'s log at `cursor` gets next.
    fn next_line(&self, id: &ContainerId, cursor: Cursor) -> Next {
        self.advance();
        let state = self.state();
        let Some(entry) = state.containers.get(id) else {
            return Next::End;
        };
        match entry.output.line(cursor) {
            Some((line, next)) => Next::Line(line, next),
            None if entry.info.state.is_running() => Next::Wait,
            None => Next::End,
        }
    }
}

/// What a log reader gets next.
enum Next {
    Line(LogLine, Cursor),
    /// Nothing yet; the container runs and may write more.
    Wait,
    /// Nothing more will come: the container stopped or is gone.
    End,
}

impl State {
    fn entry(&mut self, id: &ContainerId) -> Result<&mut Entry> {
        self.containers
            .get_mut(id)
            .ok_or_else(|| RuntimeError::not_found("container", id.as_str()))
    }

    fn mounting(&self, volume: &str) -> u32 {
        count(
            self.containers
                .values()
                .filter(|e| e.volumes().any(|name| name == volume)),
        )
    }

    fn made_from(&self, reference: &str) -> u32 {
        count(
            self.containers
                .values()
                .filter(|e| e.info.image.as_str() == reference),
        )
    }
}

fn count<T>(items: impl Iterator<Item = T>) -> u32 {
    u32::try_from(items.count()).unwrap_or(u32::MAX)
}

/// A made-up size between `least` and `least + spread` MiB, the same for
/// the same name every time.
fn made_up_size(name: &str, least: u64, spread: u64) -> ByteSize {
    ByteSize::mib(least + stable_hash(name.as_bytes()) % spread)
}

fn now() -> Timestamp {
    Timestamp::from_system_time(SystemTime::now())
}

#[async_trait]
impl ContainerRuntime for MockRuntime {
    fn caps(&self) -> RuntimeCaps {
        RuntimeCaps {
            exec: true,
            build: true,
            ..RuntimeCaps::default()
        }
    }

    async fn info(&self) -> Result<RuntimeInfo> {
        Ok(RuntimeInfo {
            engine: RUNTIME_NAME.to_owned(),
            engine_version: env!("CARGO_PKG_VERSION").to_owned(),
            // The operating system containers run as, like Docker's
            // `OSType`, not the host's: the synthetic containers stand in
            // for Linux ones, the usual kind, whatever machine runs this.
            os: "linux".to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
            cpus: 8,
            memory: ByteSize::gib(16),
        })
    }

    async fn pull(&self, image: &ImageRef, _auth: Option<&RegistryAuth>) -> Result<ImageId> {
        self.inner.wait_while(|state| state.pulls_held).await;
        if self.inner.state().pulls_refused {
            return Err(RuntimeError::engine("no such host"));
        }
        let id = ImageId::new(format!(
            "mock:{:016x}",
            stable_hash(image.as_str().as_bytes())
        ));
        self.inner
            .state()
            .images
            .insert(image.as_str().to_owned(), id.clone());
        Ok(id)
    }

    /// Builds nothing: says a few lines and keeps the tag as an image, so
    /// containers can be made from it. Files among which one is called
    /// `fail` fail to build, after the first lines; so do files without the
    /// Dockerfile, as with any engine. The same files built the same way are
    /// the same image, under whatever tag.
    async fn build(&self, context: BuildContext) -> Result<BuildStream> {
        let tag = context.tag.as_str().to_owned();
        let taken = archive::read(context.files).await;
        let taken = taken.map_err(RuntimeError::engine)?;
        if !taken.names.contains(&context.dockerfile) {
            return Err(RuntimeError::engine(format!(
                "Cannot locate specified Dockerfile: {}",
                context.dockerfile
            )));
        }
        let mut events = vec![
            Ok(BuildEvent::Log(format!(
                "Taken in: {} files",
                taken.names.len()
            ))),
            Ok(BuildEvent::Log(format!(
                "Step 1/2 : FROM busybox (from {})",
                context.dockerfile
            ))),
        ];
        if taken.names.iter().any(|name| name == "fail") {
            events.push(Err(RuntimeError::engine(
                "The command '/bin/sh -c make' returned a non-zero code: 2",
            )));
        } else {
            let code = format!("{:016x} {}", taken.hash, context.dockerfile);
            let id = ImageId::new(format!("mock:{:016x}", stable_hash(code.as_bytes())));
            self.inner.state().images.insert(tag.clone(), id.clone());
            events.push(Ok(BuildEvent::Log(format!("Successfully tagged {tag}"))));
            events.push(Ok(BuildEvent::Built(id)));
        }
        Ok(stream::iter(events).boxed())
    }

    async fn create(&self, spec: &ContainerSpec) -> Result<ContainerId> {
        if spec.name.is_empty() {
            return Err(RuntimeError::InvalidSpec(
                "container name must not be empty".to_owned(),
            ));
        }
        let mut state = self.inner.state();
        if !state.images.contains_key(spec.image.as_str()) {
            return Err(RuntimeError::not_found("image", spec.image.as_str()));
        }
        let mut containers = state.containers.values();
        if containers.any(|e| e.info.name == spec.name) || state.reserved_names.contains(&spec.name)
        {
            return Err(RuntimeError::Conflict(format!(
                "container name `{}` is already in use",
                spec.name
            )));
        }
        state.next_id += 1;
        let id = ContainerId::new(format!("mock-{:08x}", state.next_id));
        let info = ContainerInfo {
            endpoint: None,
            id: id.clone(),
            name: spec.name.clone(),
            image: spec.image.clone(),
            state: ContainerState::Created,
            health: HealthState::Unknown,
            labels: spec.labels.clone(),
            resources: spec.resources,
            exit_code: None,
        };
        let started = Instant::now();
        let load = SyntheticLoad::new(&spec.name, started);
        // Only a one-off container plays its command; a service's command
        // (a database server, say) just keeps it running.
        let line = [&spec.entrypoint, &spec.command];
        let line: Vec<String> = line.into_iter().flatten().flatten().cloned().collect();
        let plays = spec.labels.contains_key(labels::ONCE) && !line.is_empty();
        let output = Output::new(plays.then_some(line.as_slice()), started);
        let entry = Entry {
            info,
            spec: spec.clone(),
            load,
            output,
            files: BTreeMap::new(),
        };
        let volumes: Vec<String> = entry.volumes().map(str::to_owned).collect();
        for volume in volumes {
            state.volumes.entry(volume).or_insert_with(|| {
                let mut labels = spec.labels.clone();
                labels.retain(|label, _| label == labels::INSTALLATION);
                Volume::new(now(), labels)
            });
        }
        state.containers.insert(id.clone(), entry);
        drop(state);
        self.inner.emit(&id, EventKind::Created);
        Ok(id)
    }

    async fn start(&self, id: &ContainerId) -> Result<()> {
        let mut state = self.inner.state();
        let entry = state.entry(id)?;
        if entry.info.state.is_running() {
            return Ok(());
        }
        let now = Instant::now();
        entry.info.state = ContainerState::Running;
        entry.info.exit_code = None;
        entry.load.resume(now);
        entry.output.resume(now);
        // A command that does not sleep is over at once.
        let ended = entry.output.play(now);
        if let Some(exit_code) = ended {
            entry.info.state = ContainerState::Exited;
            entry.info.exit_code = Some(exit_code);
        }
        drop(state);
        self.inner.emit(id, EventKind::Started);
        if let Some(exit_code) = ended {
            self.inner.emit(id, EventKind::Died { exit_code });
        }
        Ok(())
    }

    async fn stop(&self, id: &ContainerId, _grace: Duration) -> Result<()> {
        let mut state = self.inner.state();
        let entry = state.entry(id)?;
        if !entry.info.state.is_running() {
            return Ok(());
        }
        entry.info.state = ContainerState::Exited;
        entry.info.exit_code = Some(0);
        drop(state);
        self.inner.emit(id, EventKind::Died { exit_code: 0 });
        Ok(())
    }

    async fn remove(&self, id: &ContainerId, force: bool) -> Result<()> {
        let mut state = self.inner.state();
        let was_running = state.entry(id)?.info.state.is_running();
        if was_running && !force {
            return Err(RuntimeError::Conflict(format!(
                "container `{id}` is running; stop it or remove it with force"
            )));
        }
        if state.stuck.contains(id) {
            return Err(RuntimeError::engine(format!(
                "container `{id}` cannot be removed"
            )));
        }
        state.containers.remove(id);
        drop(state);
        if was_running {
            // 137 = killed, which is what a forced removal does.
            self.inner.emit(id, EventKind::Died { exit_code: 137 });
        }
        self.inner.emit(id, EventKind::Removed);
        Ok(())
    }

    async fn inspect(&self, id: &ContainerId) -> Result<ContainerInfo> {
        self.inner.advance();
        Ok(self.inner.state().entry(id)?.info.clone())
    }

    async fn list(&self, filter: &ListFilter) -> Result<Vec<ContainerInfo>> {
        self.inner.wait_while(|state| state.hangs).await;
        self.inner.advance();
        let state = self.inner.state();
        if state.silent {
            return Err(RuntimeError::Unavailable("it is silent".to_owned()));
        }
        Ok(state
            .containers
            .values()
            .map(|entry| &entry.info)
            .filter(|info| filter.matches(info))
            .cloned()
            .collect())
    }

    async fn stats(&self, ids: &[ContainerId]) -> Result<StatsStream> {
        {
            let mut state = self.inner.state();
            for id in ids {
                state.entry(id)?;
            }
        }
        let inner = Arc::clone(&self.inner);
        let ids = ids.to_vec();
        // `interval` rejects a zero period.
        let period = self
            .inner
            .config
            .stats_interval
            .max(Duration::from_millis(1));
        let samples = IntervalStream::new(tokio::time::interval(period))
            .flat_map(move |_| stream::iter(inner.sample(&ids).into_iter().map(Ok)));
        Ok(samples.boxed())
    }

    async fn events(&self) -> Result<EventStream> {
        // A subscriber that falls too far behind skips events; it gets no error.
        let events = BroadcastStream::new(self.inner.events.subscribe())
            .filter_map(|event| async move { event.ok().map(Ok) });
        Ok(events.boxed())
    }

    async fn logs(&self, id: &ContainerId, opts: LogOpts) -> Result<LogStream> {
        self.inner
            .wait_while(|state| state.sealed.contains(id))
            .await;
        self.inner.advance();
        let start = self
            .inner
            .state()
            .entry(id)?
            .output
            .start(opts.tail, opts.since);
        let written = self.inner.written.subscribe();
        let reader = (Arc::clone(&self.inner), id.clone(), start, written);
        let lines = stream::unfold(reader, move |(inner, id, cursor, mut written)| async move {
            loop {
                written.borrow_and_update();
                match inner.next_line(&id, cursor) {
                    Next::Line(line, next) => {
                        return Some((Ok(line), (inner, id, next, written)));
                    }
                    Next::Wait if opts.follow => {
                        // Woken by a write, or after a while to let time pass.
                        let _ = tokio::time::timeout(FOLLOW_POLL, written.changed()).await;
                    }
                    Next::Wait | Next::End => return None,
                }
            }
        });
        Ok(lines.boxed())
    }

    async fn exec(&self, id: &ContainerId, command: ExecSpec) -> Result<ExecSession> {
        let (call, responder, is_lost) = {
            let mut state = self.inner.state();
            let is_it =
                |text: &mut String| command.command.iter().any(|word| word.contains(&**text));
            let is_lost = state.answer_lost.take_if(is_it).is_some();
            let hangs = (command.command.first()).is_some_and(|name| state.hanging.contains(name));
            let entry = state.entry(id)?;
            if !entry.info.state.is_running() {
                return Err(RuntimeError::Conflict(format!(
                    "container `{id}` is not running"
                )));
            }
            if hangs {
                let input = self.input(&command);
                return Ok(ExecSession {
                    output: stream::pending().boxed(),
                    input,
                });
            }
            if let Some(file) = scripted::taking_in(&command.command) {
                entry.files.insert(file.clone(), Vec::new());
                // It goes on for as long as more may come.
                return Ok(ExecSession {
                    output: stream::pending().boxed(),
                    input: Box::new(Taking {
                        inner: Arc::clone(&self.inner),
                        container: id.clone(),
                        file,
                    }),
                });
            }
            let call = ExecCall {
                container: entry.info.clone(),
                mounts: entry.spec.mounts.clone(),
                files: entry.files.clone(),
                spec: command,
            };
            (call, state.exec.clone(), is_lost)
        };
        let input = self.input(&call.spec);
        let reply = match responder {
            Some(respond) => respond(&call),
            None => scripted::run(&call.spec.command, &call.files),
        };
        if is_lost {
            let lost = RuntimeError::Unavailable("the connection is gone".to_owned());
            return Ok(ExecSession {
                output: stream::iter([Err(lost)]).boxed(),
                input,
            });
        }
        let mut events = Vec::new();
        if !reply.stdout.is_empty() {
            events.push(Ok(ExecEvent::Stdout(reply.stdout)));
        }
        if !reply.stderr.is_empty() {
            events.push(Ok(ExecEvent::Stderr(reply.stderr)));
        }
        events.push(Ok(ExecEvent::Exited { code: reply.code }));
        Ok(ExecSession {
            output: stream::iter(events).boxed(),
            input,
        })
    }

    async fn disk_usage(&self) -> Result<DiskUsage> {
        let state = self.inner.state();
        let mut images: Vec<ImageUsage> = Vec::new();
        for (reference, id) in &state.images {
            let known = images.iter().position(|image| image.id == *id);
            let place = known.unwrap_or_else(|| {
                images.push(ImageUsage {
                    id: id.clone(),
                    tags: Vec::new(),
                    digests: Vec::new(),
                    size: made_up_size(reference, 20, 480),
                    containers: 0,
                });
                images.len() - 1
            });
            let image = &mut images[place];
            // An image pulled by its digest has no tag, as with Docker.
            let names = if reference.contains('@') {
                &mut image.digests
            } else {
                &mut image.tags
            };
            names.push(reference.clone());
            image.containers += state.made_from(reference);
        }
        let containers = state
            .containers
            .values()
            .map(|entry| ContainerUsage {
                id: entry.info.id.clone(),
                name: entry.info.name.clone(),
                running: entry.info.state.is_running(),
                size: made_up_size(&entry.info.name, 1, 64),
                labels: entry.info.labels.clone(),
            })
            .collect();
        let volumes = state
            .volumes
            .iter()
            .map(|(name, volume)| VolumeUsage {
                name: name.clone(),
                size: Some(made_up_size(name, 1, 2_000)),
                containers: state.mounting(name),
                created: Some(volume.made),
                labels: volume.labels.clone(),
            })
            .collect();
        Ok(DiskUsage {
            images,
            containers,
            volumes,
            // Nothing is ever built here.
            build_cache: None,
        })
    }

    async fn remove_image(&self, id: &ImageId) -> Result<()> {
        let mut state = self.inner.state();
        let mut names = state.images.iter().filter(|(_, image)| *image == id);
        let used = names.clone().find(|(name, _)| state.made_from(name) > 0);
        if let Some((name, _)) = used {
            return Err(RuntimeError::Conflict(format!(
                "image `{name}` is used by a container"
            )));
        }
        if names.next().is_none() {
            return Err(RuntimeError::not_found("image", id.as_str()));
        }
        state.images.retain(|_, image| image != id);
        Ok(())
    }

    /// The archive is its id and its name, and nothing else.
    async fn export_image(&self, image: &ImageRef) -> Result<ArchiveStream> {
        let name = image.as_str();
        let id = self.inner.state().images.get(name).cloned();
        let id = id.ok_or_else(|| RuntimeError::not_found("image", name))?;
        let pieces = [EXPORTED, id.as_str(), " ", name];
        let pieces = pieces.map(|piece| Ok(piece.as_bytes().to_vec()));
        Ok(stream::iter(pieces).boxed())
    }

    async fn import_image(
        &self,
        image: &ImageRef,
        known: &[ImageId],
        archive: ArchiveStream,
    ) -> Result<Vec<ImageId>> {
        let archive = archive.try_concat().await.map_err(RuntimeError::engine)?;
        let (id, name) = std::str::from_utf8(&archive)
            .ok()
            .and_then(|archive| archive.strip_prefix(EXPORTED)?.split_once(' '))
            .ok_or_else(|| RuntimeError::engine("it is no archive of an image"))?;
        let id = ImageId::new(id);
        if name != image.as_str() || !known.contains(&id) {
            return Err(RuntimeError::engine(format!(
                "the archive is refused: it is not the image Havn knows as {image}"
            )));
        }
        let mut state = self.inner.state();
        state.images.insert(name.to_owned(), id.clone());
        Ok(vec![id])
    }

    /// Only what is on volumes is there to be copied.
    async fn copy_out(&self, id: &ContainerId, path: &str) -> Result<ArchiveStream> {
        let mut state = self.inner.state();
        let mounts = &state.entry(id)?.spec.mounts;
        let volume = mounts.iter().find_map(|mount| match &mount.source {
            MountSource::Volume(name) if mount.target == path => Some(name.clone()),
            _ => None,
        });
        let volume = volume.and_then(|name| state.volumes.get(&name));
        let volume = volume.ok_or_else(|| RuntimeError::not_found("file", path))?;
        let name = path.rsplit('/').next().unwrap_or(path);
        let mut tar = volume.packed(name).map_err(RuntimeError::engine)?;
        if let Some(most) = state.copies_cut {
            tar.truncate(most);
        }
        let stalls = std::mem::take(&mut state.copy_stalls);
        if stalls {
            tar.truncate(tar.len() / 2);
        }
        let pieces: Vec<_> = tar
            .chunks(64 * 1024)
            .map(|piece| Ok(piece.to_vec()))
            .collect();
        let pieces = stream::iter(pieces);
        Ok(if stalls {
            pieces.chain(stream::pending()).boxed()
        } else {
            pieces.boxed()
        })
    }

    async fn copy_in(&self, id: &ContainerId, path: &str, tar: ArchiveStream) -> Result<()> {
        self.inner.state().entry(id)?;
        let tar = tar.try_concat().await.map_err(RuntimeError::engine)?;
        let mut files = volume::unpack(&tar, path).map_err(RuntimeError::engine)?;
        let mut state = self.inner.state();
        let mounts = state.entry(id)?.spec.mounts.clone();
        let refused = state.copies_refused > 0;
        if refused {
            state.copies_refused -= 1;
            files.truncate(1);
        }
        for file in files {
            let on = mounts
                .iter()
                .find(|mount| file.path.starts_with(&mount.target));
            let Some((mount, MountSource::Volume(name))) = on.map(|mount| (mount, &mount.source))
            else {
                continue;
            };
            if mount.read_only {
                return Err(RuntimeError::engine("mounted volume is marked read-only"));
            }
            if let Some(volume) = state.volumes.get_mut(name) {
                file.onto(volume, &mount.target);
            }
        }
        if refused {
            return Err(RuntimeError::engine("no space left on device"));
        }
        Ok(())
    }

    async fn volume_labels(&self, name: &str) -> Result<BTreeMap<String, String>> {
        let state = self.inner.state();
        let volume = state.volumes.get(name);
        volume
            .map(|volume| volume.labels.clone())
            .ok_or_else(|| RuntimeError::not_found("volume", name))
    }

    async fn remove_volume(&self, name: &str) -> Result<()> {
        let mut state = self.inner.state();
        if !state.volumes.contains_key(name) {
            return Err(RuntimeError::not_found("volume", name));
        }
        if state.mounting(name) > 0 {
            return Err(RuntimeError::Conflict(format!(
                "volume `{name}` is in use by a container"
            )));
        }
        state.volumes.remove(name);
        Ok(())
    }

    async fn prune_build_cache(&self) -> Result<ByteSize> {
        Ok(ByteSize(0))
    }
}

/// The input of a command that writes it into a file.
struct Taking {
    inner: Arc<Inner>,
    container: ContainerId,
    file: String,
}

#[async_trait]
impl ExecInput for Taking {
    async fn write(&mut self, data: &[u8]) -> Result<()> {
        let mut state = self.inner.state();
        let files = &mut state.entry(&self.container)?.files;
        let file = files.entry(self.file.clone()).or_default();
        file.extend_from_slice(data);
        Ok(())
    }

    async fn resize(&mut self, _size: TtySize) -> Result<()> {
        Ok(())
    }
}

/// How often a service on `havn server --runtime mock` writes a line.
const CHATTER_EVERY: Duration = Duration::from_secs(3);

/// Registers the mock runtime under [`RUNTIME_NAME`].
#[derive(Clone, Copy, Debug, Default)]
pub struct MockFactory;

#[async_trait]
impl RuntimeFactory for MockFactory {
    fn name(&self) -> &'static str {
        RUNTIME_NAME
    }

    async fn connect(&self, _config: &RuntimeConfig) -> Result<Arc<dyn ContainerRuntime>> {
        let runtime = MockRuntime::default();
        // Something to read on the log pages of `havn server --runtime mock`.
        runtime.set_chatter(Some(CHATTER_EVERY));
        Ok(Arc::new(runtime))
    }
}

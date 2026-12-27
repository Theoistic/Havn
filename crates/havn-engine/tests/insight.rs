//! Alerts, the advisor and analytics on the real engine, over the mock
//! runtime: the flows of `ui/demo/tests/insight.rs` that the engine makes
//! real, down to what the runtime does and what is sent.
//!
//! The runtime is wrapped so a test can make it stop answering (the server
//! is then not reporting) or refuse to start containers (an app then has
//! nothing running), and load figures are fed in each second the way the
//! server's sampler feeds them. The advisor runs on shortened windows: the
//! product's durations are hours, the rules are the same.

#![allow(clippy::unwrap_used)]

mod support;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use havn_advisor::Thresholds;
use havn_engine::backup;
use havn_engine::observe::{Listed, Listing, Observation, Reading};
use havn_engine::secrets::KEY_FILE;
use havn_engine::world::World;
use havn_engine::{Actor, Clock, Config, Engine, InsightSettings, Notifier, Settle, Usage};
use havn_runtime_api::{
    ArchiveStream, BuildContext, BuildStream, ContainerInfo, ContainerRuntime, ContainerSpec,
    DiskUsage, EventStream, ExecSession, ExecSpec, ImageRef, ListFilter, LogOpts, LogStream,
    RegistryAuth, Result, RuntimeCaps, RuntimeError, RuntimeInfo, StatsStream, labels,
};
use havn_runtime_mock::MockRuntime;
use havn_types::{ByteSize, ContainerId, ImageId, Timestamp};
use havn_ui_contract::clock::Zone;
use havn_ui_contract::data::advice::{
    self, Change, Kind, Status as AdviceStatus, Verdict, Waiting,
};
use havn_ui_contract::data::alerts::channels::ChannelKind;
use havn_ui_contract::data::alerts::{self, Alert, RuleKind, Status};
use havn_ui_contract::data::analytics::{Cause, Effect};
use havn_ui_contract::data::audit::Via;
use havn_ui_contract::data::cluster::{ContainerState, NodeState};
use havn_ui_contract::data::deploys::DeployState;
use havn_ui_contract::data::work::{self, JobSpec, Overlap, RunState};
use havn_ui_contract::data::{
    Backend, Command, Event, Outcome, Snapshot, Why, apps, config, deploys, system,
};
use havn_ui_core::Route;
use havn_ui_core::route::AttentionTab;
use havn_ui_demo::Harness;
use support::Capture;

/// Saturday 19 December 2026, 15:58 UTC, like the simulation.
const START: i64 = 1_797_695_880_000;
const IMAGE: &str = "image ghcr.io/acme/shop:1.0";
const WEBHOOK: &str = "https://hooks.example.com/services/secret";

// ---- the rig ----

/// The mock runtime, with switches to make it go wrong.
#[derive(Clone, Default)]
struct Flaky {
    mock: MockRuntime,
    silent: Arc<AtomicBool>,
    refuse_starts: Arc<AtomicBool>,
    clock: Arc<ManualClock>,
    /// Milliseconds the next look at the containers takes.
    stall: Arc<AtomicI64>,
}

impl Flaky {
    fn answer(&self) -> Result<()> {
        if self.silent.load(Ordering::SeqCst) {
            Err(RuntimeError::Unavailable(
                "switched off by the test".to_owned(),
            ))
        } else {
            Ok(())
        }
    }
}

#[async_trait]
impl ContainerRuntime for Flaky {
    fn caps(&self) -> RuntimeCaps {
        self.mock.caps()
    }
    async fn info(&self) -> Result<RuntimeInfo> {
        self.answer()?;
        self.mock.info().await
    }
    async fn pull(&self, image: &ImageRef, auth: Option<&RegistryAuth>) -> Result<ImageId> {
        self.answer()?;
        self.mock.pull(image, auth).await
    }
    async fn build(&self, context: BuildContext) -> Result<BuildStream> {
        self.mock.build(context).await
    }
    async fn create(&self, spec: &ContainerSpec) -> Result<ContainerId> {
        self.answer()?;
        self.mock.create(spec).await
    }
    async fn start(&self, id: &ContainerId) -> Result<()> {
        self.answer()?;
        if self.refuse_starts.load(Ordering::SeqCst) {
            return Err(RuntimeError::Conflict(
                "the test refuses to start it".to_owned(),
            ));
        }
        self.mock.start(id).await
    }
    async fn stop(&self, id: &ContainerId, grace: Duration) -> Result<()> {
        self.answer()?;
        self.mock.stop(id, grace).await
    }
    async fn remove(&self, id: &ContainerId, force: bool) -> Result<()> {
        self.answer()?;
        self.mock.remove(id, force).await
    }
    async fn inspect(&self, id: &ContainerId) -> Result<ContainerInfo> {
        self.answer()?;
        self.mock.inspect(id).await
    }
    async fn list(&self, filter: &ListFilter) -> Result<Vec<ContainerInfo>> {
        self.answer()?;
        let stall = self.stall.swap(0, Ordering::SeqCst);
        self.clock.0.fetch_add(stall, Ordering::SeqCst);
        self.mock.list(filter).await
    }
    async fn stats(&self, ids: &[ContainerId]) -> Result<StatsStream> {
        self.mock.stats(ids).await
    }
    async fn events(&self) -> Result<EventStream> {
        self.mock.events().await
    }
    async fn logs(&self, id: &ContainerId, opts: LogOpts) -> Result<LogStream> {
        self.mock.logs(id, opts).await
    }
    async fn exec(&self, id: &ContainerId, command: ExecSpec) -> Result<ExecSession> {
        self.mock.exec(id, command).await
    }
    async fn disk_usage(&self) -> Result<DiskUsage> {
        self.answer()?;
        self.mock.disk_usage().await
    }
    async fn remove_image(&self, id: &ImageId) -> Result<()> {
        self.answer()?;
        self.mock.remove_image(id).await
    }
    async fn export_image(&self, image: &ImageRef) -> Result<ArchiveStream> {
        self.mock.export_image(image).await
    }
    async fn import_image(
        &self,
        image: &ImageRef,
        known: &[ImageId],
        archive: ArchiveStream,
    ) -> Result<Vec<ImageId>> {
        self.mock.import_image(image, known, archive).await
    }
    async fn copy_out(&self, id: &ContainerId, path: &str) -> Result<ArchiveStream> {
        self.mock.copy_out(id, path).await
    }
    async fn copy_in(&self, id: &ContainerId, path: &str, tar: ArchiveStream) -> Result<()> {
        self.mock.copy_in(id, path, tar).await
    }
    async fn volume_labels(&self, name: &str) -> Result<BTreeMap<String, String>> {
        self.answer()?;
        self.mock.volume_labels(name).await
    }
    async fn remove_volume(&self, name: &str) -> Result<()> {
        self.answer()?;
        self.mock.remove_volume(name).await
    }
    async fn prune_build_cache(&self) -> Result<ByteSize> {
        self.answer()?;
        self.mock.prune_build_cache().await
    }
}

#[derive(Default)]
struct ManualClock(AtomicI64);

impl Clock for ManualClock {
    fn now(&self) -> Timestamp {
        Timestamp::from_millis(self.0.load(Ordering::SeqCst))
    }
}

/// The engine on the flaky runtime, with a clock of the test's own.
struct Rig {
    engine: Engine,
    runtime: Flaky,
    capture: Arc<Capture>,
    clock: Arc<ManualClock>,
    tokio: tokio::runtime::Runtime,
    dir: PathBuf,
    webhook: bool,
    /// Each app's CPU, as a share of its limit, and memory in use.
    load: BTreeMap<String, (f64, f64)>,
    queue: Vec<(u64, Command)>,
    carry: u64,
}

fn settings(webhook: bool) -> InsightSettings {
    InsightSettings {
        watch: Duration::from_secs(120),
        sustain: Duration::from_secs(60),
        withdraw_after: Duration::from_secs(60),
        measure_after: Duration::from_secs(120),
        measure_memory_after: Duration::from_secs(120),
        thresholds: Thresholds {
            scale_out_window: Duration::from_secs(180),
            scale_in_window: Duration::from_secs(300),
            memory_window: Duration::from_secs(600),
            ..Thresholds::default()
        },
        webhook: webhook.then(|| WEBHOOK.to_owned()),
    }
}

fn admin() -> Actor {
    Actor {
        name: "admin".to_owned(),
        via: Via::WebUi,
        address: "127.0.0.1".to_owned(),
        ..Actor::havn()
    }
}

impl Rig {
    fn start(test: &str, webhook: bool) -> Self {
        let dir = support::fresh_dir(&format!("insight-{test}"));
        let runtime = Flaky::default();
        runtime.clock.0.store(START, Ordering::SeqCst);
        Self::open(&dir, runtime, Arc::default(), webhook)
    }

    fn open(dir: &Path, runtime: Flaky, capture: Arc<Capture>, webhook: bool) -> Self {
        let tokio = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let clock = runtime.clock.clone();
        let mut config = Config::new("local");
        config.data_dir = Some(dir.to_owned());
        config.stop_grace = Duration::ZERO;
        config.settle = Settle::Inline;
        // Feed only the scripted samples. Surveying the real host thousands
        // of times makes virtual hours depend on unrelated host processes.
        config.host = havn_engine::Host::new(support::Unreadable);
        config.insight = settings(webhook);
        let notifier: Arc<dyn Notifier> = capture.clone();
        config.notifier = Some(notifier);
        let shared: Arc<dyn ContainerRuntime> = Arc::new(runtime.clone());
        let engine = tokio
            .block_on(Engine::start(shared, clock.clone(), config))
            .unwrap();
        Self {
            engine,
            runtime,
            capture,
            clock,
            tokio,
            dir: dir.to_owned(),
            webhook,
            load: BTreeMap::new(),
            queue: Vec::new(),
            carry: 0,
        }
    }

    /// Havn stops and starts again from its file; the containers stay.
    fn restart(self) -> Self {
        let (dir, runtime, capture, webhook) = (
            self.dir.clone(),
            self.runtime.clone(),
            self.capture.clone(),
            self.webhook,
        );
        drop(self);
        Self::open(&dir, runtime, capture, webhook)
    }

    fn data(&self) -> Snapshot {
        self.engine.snapshot().1
    }

    fn ask(&self, command: impl Into<Command>) -> Outcome {
        self.engine.execute(&admin(), command.into())
    }

    /// Feeds this second's figures, as the sampler does, then ticks.
    fn second(&mut self) {
        if !self.runtime.silent.load(Ordering::SeqCst) {
            let containers = self
                .tokio
                .block_on(self.runtime.mock.list(&ListFilter::default()))
                .unwrap();
            for info in containers {
                let Some((share, memory)) = info
                    .labels
                    .get(labels::APP)
                    .and_then(|app| self.load.get(app))
                else {
                    continue;
                };
                let limit = info.resources.cpu.map_or(1.0, |cpu| cpu.cores());
                self.engine.record_usage(
                    "local",
                    info.id,
                    Usage {
                        cores: Some(share * limit),
                        memory: Some(*memory),
                    },
                );
            }
        }
        self.clock.0.fetch_add(1_000, Ordering::SeqCst);
        self.tokio.block_on(self.engine.tick());
    }

    fn wait(&mut self, seconds: u64) {
        for _ in 0..seconds {
            self.second();
        }
    }

    /// Makes the runtime container behind `id` exit as if it crashed.
    fn crash(&self, id: &str, exit_code: i64) {
        let containers = self
            .tokio
            .block_on(self.runtime.mock.list(&ListFilter {
                include_stopped: true,
                ..ListFilter::default()
            }))
            .unwrap();
        let container = containers
            .into_iter()
            .find(|info| info.labels.get("havn.container").map(String::as_str) == Some(id))
            .unwrap_or_else(|| panic!("the runtime has no container {id}"));
        self.runtime.mock.crash(&container.id, exit_code).unwrap();
    }

    /// The first running container of shop.
    fn shop_container(&self) -> String {
        self.data()
            .cluster
            .of_app("shop")
            .next()
            .map(|c| c.id.clone())
            .unwrap()
    }

    /// Crashes shop's container `times` times, letting Havn start it again
    /// each time.
    fn crash_loop(&mut self, times: usize, exit_code: i64) {
        for _ in 0..times {
            self.crash(&self.shop_container(), exit_code);
            self.wait(7);
        }
    }

    /// An app called shop with v1 live, one replica.
    fn shop(mut self) -> Self {
        self.ask(apps::Cmd::Create {
            name: "shop".into(),
        })
        .unwrap();
        self.ask(deploys::Cmd::Start {
            app: "shop".into(),
            source: IMAGE.into(),
            anyway: false,
        })
        .unwrap();
        self.wait(10);
        assert_eq!(self.data().app("shop").unwrap().live, Some(1));
        self
    }

    fn alert(&self, key: &str) -> Option<Alert> {
        self.data()
            .alerts
            .alerts
            .into_iter()
            .find(|alert| alert.key == key)
    }

    fn advice(&self, kind: Kind) -> Option<advice::Advice> {
        self.data()
            .advice
            .advice
            .into_iter()
            .find(|advice| advice.kind == kind && advice.app == "shop")
    }

    fn replicas(&self) -> u32 {
        self.data()
            .app("shop")
            .unwrap()
            .process("web")
            .unwrap()
            .replicas
    }

    /// Sets the CPU limit and the most replicas of shop / web by hand.
    fn set_process(&self, cpu_millis: u32, max: u32) {
        self.ask(config::Cmd::SetProcess {
            app: "shop".into(),
            process: "web".into(),
            min: 1,
            max,
            cpu_millis,
            memory_mib: 512,
        })
        .unwrap();
    }

    fn sent(&self) -> Vec<(String, String)> {
        self.capture.sent.lock().unwrap().clone()
    }
}

impl Backend for Rig {
    fn submit(&mut self, id: u64, command: Command) {
        self.queue.push((id, command));
    }

    fn advance(&mut self, millis: u64) -> Vec<Event> {
        let answers: Vec<Event> = std::mem::take(&mut self.queue)
            .into_iter()
            .map(|(id, command)| Event::Done {
                id,
                outcome: self.engine.execute(&admin(), command),
            })
            .collect();
        self.carry += millis;
        while self.carry >= 1_000 {
            self.carry -= 1_000;
            self.second();
        }
        let mut events = vec![Event::Snapshot(Arc::new(self.data()))];
        events.extend(answers);
        events
    }
}

fn refused(outcome: Outcome) -> (Why, String) {
    let refusal = outcome.expect_err("it should have been refused");
    (refusal.why, refusal.message)
}

fn resolved_how(alert: &Alert) -> String {
    match &alert.status {
        Status::Resolved { how, .. } => how.clone(),
        other => panic!("not resolved: {other:?}"),
    }
}

// ---- alerts ----

#[test]
fn a_fresh_installation_has_rules_but_reaches_nobody_and_says_so() {
    let rig = Rig::start("fresh", false);
    let data = rig.data();
    assert_eq!(data.alerts.rules.len(), RuleKind::ALL.len());
    assert!(data.alerts.rules.iter().all(|rule| rule.on));
    assert!(data.alerts.alerts.is_empty(), "nothing is made up");
    assert!(
        data.alerts.on_call.is_empty(),
        "nobody can be put on call yet"
    );
    let names: Vec<&str> = data
        .alerts
        .channels
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    assert_eq!(names, ChannelKind::ALL.map(ChannelKind::label));
    assert!(!data.alerts.reaches_someone());
    assert_eq!(
        refused(rig.ask(alerts::Cmd::SetChannel {
            name: "Email".into(),
            on: true
        })),
        (
            Why::Refused,
            "Email is not set up, so it cannot be switched on.".to_owned()
        )
    );
    assert_eq!(
        refused(rig.ask(alerts::Cmd::TestChannel {
            name: "Slack".into()
        })),
        (
            Why::Refused,
            "Slack is not set up, so there is nowhere to send a test.".to_owned()
        )
    );
    assert_eq!(
        refused(rig.ask(alerts::Cmd::TestChannel {
            name: "Pager".into()
        }))
        .1,
        "There is no channel called Pager."
    );

    let h = Harness::over(rig, data, Route::Attention(AttentionTab::Settings));
    assert!(h.problems().is_empty(), "{:?}", h.problems());
}

#[test]
fn a_restart_loop_is_an_alert_an_incident_and_advice_until_it_stops() {
    let mut rig = Rig::start("restart-loop", false).shop();
    rig.crash_loop(2, 1);
    assert!(
        rig.alert("restart-loop:shop/web").is_none(),
        "two is not a loop"
    );
    rig.crash_loop(1, 1);

    let alert = rig.alert("restart-loop:shop/web").unwrap();
    assert_eq!(alert.title, "shop / web is in a restart loop");
    assert!(
        alert.text.starts_with(
            "3 restarts of a container in the last 10 minutes, the last ending with exit code 1."
        ),
        "{}",
        alert.text
    );
    assert_eq!(alert.status, Status::Open);

    let looping = rig.advice(Kind::RestartLoop).expect("said at once");
    assert_eq!(looping.change, Change::Nothing);
    assert!(looping.urgent);
    assert_eq!(
        refused(rig.ask(advice::Cmd::Apply { id: looping.id })),
        (
            Why::Refused,
            "There is nothing here that Havn can change by itself.".to_owned()
        )
    );

    let incident = rig
        .data()
        .analytics
        .incidents
        .into_iter()
        .find(|incident| incident.cause == Cause::RestartLoop)
        .unwrap();
    assert_eq!(incident.restarts, 3);
    assert!(incident.to.is_none());

    // Ten quiet minutes later it no longer counts as a loop, and a minute
    // after that the advice is withdrawn.
    rig.wait(600);
    let alert = rig.alert("restart-loop:shop/web").unwrap();
    assert_eq!(
        resolved_how(&alert),
        "It no longer restarts often enough to count as a loop."
    );
    assert!(
        rig.data()
            .analytics
            .incidents
            .iter()
            .all(|i| i.to.is_some())
    );
    rig.wait(70);
    let data = rig.data();
    let looping = data.advice.get(looping.id).unwrap();
    assert!(
        matches!(&looping.status, AdviceStatus::Withdrawn { why, .. } if why == "It stopped restarting."),
        "{:?}",
        looping.status
    );
}

#[test]
fn an_app_with_nothing_running_is_down_and_says_so() {
    let mut rig = Rig::start("down", false).shop();
    rig.runtime.refuse_starts.store(true, Ordering::SeqCst);
    rig.crash(&rig.shop_container(), 1);
    rig.wait(30);
    assert!(rig.alert("app-down:shop").is_none(), "not for a minute yet");
    let incident = rig
        .data()
        .analytics
        .incidents
        .into_iter()
        .find(|incident| incident.cause == Cause::AppDown)
        .expect("an incident after ten seconds");
    assert_eq!(incident.affected, vec![("shop".to_owned(), Effect::Down)]);

    rig.wait(35);
    let down = rig.alert("app-down:shop").unwrap();
    assert_eq!(down.title, "shop has nothing running");
    assert_eq!(down.level, alerts::Level::Critical);
    assert!(down.told.is_empty(), "no channel is on, so nobody is told");

    rig.runtime.refuse_starts.store(false, Ordering::SeqCst);
    rig.wait(10);
    assert_eq!(
        resolved_how(&rig.alert("app-down:shop").unwrap()),
        "It has containers running again."
    );
    let incidents = rig.data().analytics.incidents;
    assert!(
        incidents
            .iter()
            .filter(|i| i.cause == Cause::AppDown)
            .all(|i| i.to.is_some())
    );
}

#[test]
fn a_silence_does_not_look_like_a_restart() {
    let mut rig = Rig::start("silence-restart", false).shop();
    rig.crash_loop(1, 1);
    let id = rig.shop_container();
    let before = rig.data().container(&id).unwrap().restarted;
    assert!(before.is_some());
    rig.runtime.silent.store(true, Ordering::SeqCst);
    rig.wait(30);
    rig.runtime.silent.store(false, Ordering::SeqCst);
    rig.wait(2);
    let data = rig.data();
    let container = data.container(&id).unwrap();
    assert_eq!(container.state, ContainerState::Running);
    assert!(
        Some(container.since) > before,
        "it is known again since then"
    );
    assert_eq!(container.restarted, before);
}

#[test]
fn an_app_somebody_stopped_is_not_said_to_run_again() {
    let mut rig = Rig::start("down-then-stopped", false).shop();
    rig.runtime.refuse_starts.store(true, Ordering::SeqCst);
    rig.crash(&rig.shop_container(), 1);
    rig.wait(70);
    assert_eq!(rig.alert("app-down:shop").unwrap().status, Status::Open);
    let resolved = |rig: &Rig| resolved_how(&rig.alert("app-down:shop").unwrap());
    rig.ask(deploys::Cmd::Start {
        app: "shop".into(),
        source: "image ghcr.io/acme/shop:2.0".into(),
        anyway: false,
    })
    .unwrap();
    // Neither the deploy, which fails, nor a silent server brings it back.
    for silent in [false, true, false] {
        rig.runtime.silent.store(silent, Ordering::SeqCst);
        for _ in 0..80 {
            rig.wait(1);
            let down = rig.alert("app-down:shop").unwrap();
            assert_eq!((down.status, down.flapped), (Status::Open, 0));
        }
    }
    rig.ask(apps::Cmd::Stop { app: "shop".into() }).unwrap();
    rig.wait(1);
    assert_eq!(resolved(&rig), "It was stopped.");
}

#[test]
fn nobody_hears_that_it_is_over_while_a_deploy_waits_for_approval() {
    let mut rig = Rig::start("down-then-waiting", true).shop();
    rig.runtime.refuse_starts.store(true, Ordering::SeqCst);
    rig.crash(&rig.shop_container(), 1);
    rig.wait(70);
    let rule = system::Rule::SecondAdmin;
    rig.ask(system::Cmd::SetRule { rule, on: true }).unwrap();
    rig.ask(deploys::Cmd::Start {
        app: "shop".into(),
        source: "image ghcr.io/acme/shop:2.0".into(),
        anyway: false,
    })
    .unwrap();
    rig.wait(1_300);
    let data = rig.data();
    let deploy = data.deploys.iter().max_by_key(|it| it.id).unwrap();
    assert_eq!(deploy.state, DeployState::WaitingForApproval);
    let about_shop = |rig: &Rig| -> Vec<String> {
        rig.sent()
            .into_iter()
            .map(|(_, body)| serde_json::from_str::<serde_json::Value>(&body).unwrap())
            .filter(|body| body["alert"]["title"] == "shop has nothing running")
            .map(|body| body["event"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(about_shop(&rig), ["raised"]);
    assert_eq!(rig.alert("app-down:shop").unwrap().status, Status::Open);

    // The waits between starts have grown by now.
    rig.runtime.refuse_starts.store(false, Ordering::SeqCst);
    rig.wait(1_200);
    assert_eq!(
        resolved_how(&rig.alert("app-down:shop").unwrap()),
        "It has containers running again."
    );
    assert_eq!(about_shop(&rig), ["raised", "resolved"]);
}

#[test]
fn a_silent_runtime_raises_one_alert_and_never_calls_its_apps_down() {
    let mut rig = Rig::start("silent", false).shop();
    rig.runtime.silent.store(true, Ordering::SeqCst);
    rig.wait(2);
    let data = rig.data();
    assert!(matches!(
        data.cluster.nodes[0].state,
        NodeState::NotReporting { .. }
    ));
    let incident = data
        .analytics
        .incidents
        .iter()
        .find(|incident| incident.cause == Cause::ServerSilent)
        .expect("the incident starts at once");
    assert_eq!(incident.affected, vec![("shop".to_owned(), Effect::NoData)]);
    assert!(matches!(
        &data.advice.watching[..],
        [watching] if watching.why == Waiting::Gap { node: "local".to_owned() }
    ));

    rig.wait(70);
    let silent = rig.alert("server-silent:local").unwrap();
    assert_eq!(silent.title, "local is not reporting");
    assert!(
        silent.text.contains("shop runs only there"),
        "{}",
        silent.text
    );
    assert!(
        rig.alert("app-down:shop").is_none(),
        "unknown is never down"
    );

    rig.runtime.silent.store(false, Ordering::SeqCst);
    rig.wait(3);
    assert_eq!(
        resolved_how(&rig.alert("server-silent:local").unwrap()),
        "It is reporting again."
    );
    let data = rig.data();
    assert!(matches!(
        &data.advice.watching[..],
        [watching] if watching.why == Waiting::AfterGap
    ));
}

#[test]
fn a_failed_deploy_raises_an_alert_and_an_incident_and_a_good_one_closes_it() {
    let mut rig = Rig::start("deploy-failed", false).shop();
    rig.runtime.refuse_starts.store(true, Ordering::SeqCst);
    rig.ask(deploys::Cmd::Start {
        app: "shop".into(),
        source: "image ghcr.io/acme/shop:2.0".into(),
        anyway: false,
    })
    .unwrap();
    rig.wait(10);
    let data = rig.data();
    let deploy = data.deploys.iter().max_by_key(|d| d.id).unwrap();
    assert!(
        matches!(deploy.state, DeployState::Failed { .. }),
        "{:?}",
        deploy.state
    );
    let key = format!("deploy-failed:shop:{}", deploy.id);
    let alert = rig.alert(&key).unwrap();
    assert_eq!(alert.title, "shop: the deploy of v2 failed");
    assert!(
        alert.text.ends_with("v1 was not touched and still serves."),
        "{}",
        alert.text
    );
    assert!(data.analytics.incidents.iter().any(|incident| {
        incident.cause == Cause::DeployFailed
            && incident.to.is_some()
            && incident
                .what
                .starts_with("The deploy of shop v2 failed; v1 stayed live.")
    }));

    rig.runtime.refuse_starts.store(false, Ordering::SeqCst);
    rig.ask(deploys::Cmd::Start {
        app: "shop".into(),
        source: "image ghcr.io/acme/shop:3.0".into(),
        anyway: false,
    })
    .unwrap();
    rig.wait(15);
    assert_eq!(rig.data().app("shop").unwrap().live, Some(3));
    assert_eq!(
        resolved_how(&rig.alert(&key).unwrap()),
        "A later deploy of it went through."
    );
}

#[test]
fn a_failed_deploy_of_a_token_is_for_every_admin_and_so_is_its_reminder() {
    let mut rig = Rig::start("deploy-reminder", true).shop();
    rig.runtime.refuse_starts.store(true, Ordering::SeqCst);
    let source = "image ghcr.io/acme/shop:2.0".into();
    let (app, anyway) = ("shop".into(), false);
    rig.ask(deploys::Cmd::Start {
        app,
        source,
        anyway,
    })
    .unwrap();
    rig.wait(10);
    rig.clock.0.fetch_add(86_400_000, Ordering::SeqCst);
    rig.wait(2);
    let sent: Vec<(String, String)> = rig
        .sent()
        .iter()
        .map(|(_, body)| serde_json::from_str::<serde_json::Value>(body).unwrap())
        .filter(|body| body["alert"]["rule"] == RuleKind::DeployFailed.label())
        .map(|body| (body["event"].to_string(), body["for"].to_string()))
        .collect();
    let everyone = || "\"Every admin\"".to_owned();
    assert_eq!(
        sent,
        [
            ("\"raised\"".to_owned(), everyone()),
            ("\"still_open\"".to_owned(), everyone())
        ]
    );
}

#[test]
fn a_restart_loop_ends_also_when_the_clock_is_set_back() {
    let mut rig = Rig::start("restart-loop-clock", false).shop();
    rig.crash_loop(3, 1);
    assert_eq!(
        rig.alert("restart-loop:shop/web").unwrap().status,
        Status::Open
    );
    rig.clock.0.fetch_sub(3_600_000, Ordering::SeqCst);
    rig.wait(605);
    let alert = rig.alert("restart-loop:shop/web").unwrap();
    assert!(alert.is_over(), "{alert:?}");
}

#[test]
fn a_second_failed_deploy_is_an_alert_of_its_own_and_told() {
    let mut rig = Rig::start("deploy-failed-twice", true).shop();
    rig.runtime.refuse_starts.store(true, Ordering::SeqCst);
    let push = |rig: &Rig, version: &str| {
        rig.ask(deploys::Cmd::Start {
            app: "shop".into(),
            source: format!("image ghcr.io/acme/shop:{version}"),
            anyway: false,
        })
        .unwrap();
        let id = rig.data().deploys.iter().map(|d| d.id).max().unwrap();
        format!("deploy-failed:shop:{id}")
    };
    let first = push(&rig, "2.0");
    rig.wait(10);
    assert_eq!(rig.alert(&first).unwrap().status, Status::Open);
    assert_eq!(rig.sent().len(), 1);

    // The retry has not gone through yet, so nothing is resolved by it.
    let second = push(&rig, "3.0");
    rig.wait(1);
    assert!(rig.data().active_deploy("shop").is_some());
    assert_eq!(rig.alert(&first).unwrap().status, Status::Open);

    rig.wait(10);
    assert_eq!(
        resolved_how(&rig.alert(&first).unwrap()),
        "A later deploy of it failed too."
    );
    let alert = rig.alert(&second).unwrap();
    assert_eq!(alert.status, Status::Open);
    assert_eq!(alert.title, "shop: the deploy of v3 failed");
    assert_eq!(rig.sent().len(), 2, "whoever deployed hears of it");
}

#[test]
fn an_update_of_havn_does_not_tell_of_a_failed_deploy_again() {
    let mut rig = Rig::start("deploy-failed-update", true).shop();
    rig.runtime.refuse_starts.store(true, Ordering::SeqCst);
    for version in ["2.0", "3.0"] {
        rig.ask(deploys::Cmd::Start {
            app: "shop".into(),
            source: format!("image ghcr.io/acme/shop:{version}"),
            anyway: false,
        })
        .unwrap();
        rig.wait(10);
    }
    let told = rig.sent().len();
    // An earlier Havn had one alert for both, raised for the first.
    let mut old = state(&rig.dir);
    let list = &mut old["world"]["data"]["alerts"]["alerts"];
    let first = list[1]["subject"].clone();
    let mut alert = list[0].take();
    let key = alert["key"].as_str().unwrap().to_owned();
    alert["key"] = "deploy-failed:shop".into();
    assert_ne!(alert["subject"], first);
    alert["subject"] = first;
    *list = vec![alert].into();
    write_state(&rig.dir, &old);

    let mut rig = rig.restart();
    rig.wait(5);
    assert_eq!(rig.data().alerts.alerts.len(), 1);
    let alert = rig.alert(&key).unwrap();
    assert_eq!(alert.status, Status::Open);
    assert_eq!(alert.title, "shop: the deploy of v3 failed");
    assert_eq!(rig.sent().len(), told, "nobody hears of it again");
}

/// Saves shop's one job, due every minute.
fn save_job(rig: &Rig, command: &str, retries: u32, alert: bool) {
    let known = rig.data().work.job("shop", "export").is_some();
    rig.ask(work::Cmd::SaveJob {
        app: "shop".into(),
        original: known.then(|| "export".into()),
        spec: JobSpec {
            name: "export".into(),
            command: command.into(),
            cron: "* * * * *".into(),
            zone: Zone::Utc,
            overlap: Overlap::Skip,
            timeout_minutes: 10,
            retries,
            alert,
            catch_up: false,
        },
    })
    .unwrap();
}

#[test]
fn a_job_that_fails_for_good_is_an_alert_until_a_run_succeeds() {
    const KEY: &str = "job-failed:shop/export";
    let mut rig = Rig::start("job-failed", true).shop();
    save_job(&rig, "exit 3", 1, false);
    rig.wait(70);
    let last = rig.data().work.runs_of("shop", "export").next().cloned();
    assert_eq!(last.unwrap().state, RunState::Failed { exit: 3 });
    assert!(rig.alert(KEY).is_none(), "it asks for no alert");

    save_job(&rig, "exit 3", 1, true);
    rig.wait(60);
    let alert = rig.alert(KEY).unwrap();
    assert_eq!(alert.title, "shop: the job export failed");
    assert_eq!(
        alert.text,
        "Its last run ended with exit code 3, at try 2. It runs again at its next time on the schedule."
    );
    assert!(
        rig.sent()
            .iter()
            .any(|(_, body)| body.contains(&alert.title))
    );

    // A run that is going, or a first try, does not end it: the person who
    // acknowledged it is not asked again for the same failure.
    rig.ask(alerts::Cmd::Acknowledge { id: alert.id }).unwrap();
    rig.wait(120);
    let same = rig.alert(KEY).unwrap();
    assert_eq!(same.id, alert.id);
    assert!(matches!(same.status, Status::Acknowledged { .. }));

    save_job(&rig, "echo done", 1, true);
    rig.wait(70);
    let over = rig.alert(KEY).unwrap();
    assert_eq!(resolved_how(&over), "A later run of it succeeded.");
}

#[test]
fn a_job_that_cannot_start_is_an_alert_whatever_its_tries() {
    const KEY: &str = "job-failed:shop/export";
    let mut rig = Rig::start("job-missed", false).shop();
    save_job(&rig, "echo done", 3, true);
    rig.wait(70);
    assert!(rig.alert(KEY).is_none());
    rig.runtime.refuse_starts.store(true, Ordering::SeqCst);
    rig.wait(60);
    let alert = rig.alert(KEY).unwrap();
    assert!(
        alert.text.starts_with("Its last run could not start:"),
        "{}",
        alert.text
    );

    rig.ask(work::Cmd::DeleteJob {
        app: "shop".into(),
        job: "export".into(),
    })
    .unwrap();
    rig.wait(1);
    let over = rig.alert(KEY).unwrap();
    assert_eq!(resolved_how(&over), "The job was deleted or renamed.");
}

#[test]
fn a_job_that_never_ends_in_time_is_an_alert_though_the_next_run_is_going() {
    let mut rig = Rig::start("job-hangs", false).shop();
    save_job(&rig, "sleep 100000", 0, true);
    let mut spec = rig.data().work.job("shop", "export").unwrap().spec.clone();
    spec.overlap = Overlap::Wait;
    spec.timeout_minutes = 2;
    rig.ask(work::Cmd::SaveJob {
        app: "shop".into(),
        original: Some("export".into()),
        spec,
    })
    .unwrap();
    rig.wait(180);
    let work = rig.data().work;
    let states: Vec<_> = work
        .runs_of("shop", "export")
        .map(|run| &run.state)
        .collect();
    assert_eq!(states[..2], [&RunState::Running, &RunState::TimedOut]);
    let alert = rig.alert("job-failed:shop/export").unwrap();
    assert_eq!(alert.status, Status::Open);
}

#[test]
fn a_job_made_again_is_not_judged_by_the_one_it_replaces() {
    const KEY: &str = "job-failed:shop/export";
    let mut rig = Rig::start("job-again", false).shop();
    save_job(&rig, "exit 3", 0, true);
    rig.wait(60);
    assert_eq!(rig.alert(KEY).unwrap().status, Status::Open);
    rig.ask(work::Cmd::DeleteJob {
        app: "shop".into(),
        job: "export".into(),
    })
    .unwrap();
    rig.wait(2);
    save_job(&rig, "echo done", 0, true);
    for _ in 0..70 {
        rig.wait(1);
        let alert = rig.alert(KEY).unwrap();
        assert_eq!(resolved_how(&alert), "The job was deleted or renamed.");
    }
    let last = rig.data().work.runs_of("shop", "export").next().cloned();
    assert_eq!(last.unwrap().state, RunState::Succeeded);
}

#[test]
fn a_job_made_again_owes_no_retry_for_the_one_it_replaces() {
    let mut rig = Rig::start("job-again-retry", false).shop();
    save_job(&rig, "sleep 100000", 2, true);
    let runs = |rig: &Rig| rig.data().work.runs_of("shop", "export").count();
    while runs(&rig) == 0 {
        rig.wait(1);
    }
    rig.ask(work::Cmd::DeleteJob {
        app: "shop".into(),
        job: "export".into(),
    })
    .unwrap();
    rig.wait(2);
    save_job(&rig, "echo done", 2, true);
    rig.wait(11 * 60);
    let data = rig.data();
    let runs: Vec<_> = data.work.runs_of("shop", "export").collect();
    assert!(runs.iter().any(|run| run.state.went_wrong()), "{runs:?}");
    assert!(runs.iter().all(|run| run.attempt == 1), "{runs:?}");
}

#[test]
fn acknowledging_muting_and_reopening() {
    let mut rig = Rig::start("acknowledge", false).shop();
    rig.crash_loop(3, 1);
    let id = rig.alert("restart-loop:shop/web").unwrap().id;

    assert_eq!(
        rig.ask(alerts::Cmd::Acknowledge { id })
            .unwrap()
            .note
            .unwrap(),
        "Acknowledged. It stays listed until its cause is gone, and nobody is told again before that."
    );
    assert_eq!(
        rig.ask(alerts::Cmd::Acknowledge { id })
            .unwrap()
            .note
            .unwrap(),
        "admin had acknowledged it already."
    );
    rig.ask(alerts::Cmd::Reopen { id }).unwrap();
    assert_eq!(
        refused(rig.ask(alerts::Cmd::Reopen { id })),
        (Why::Conflict, "It is open already.".to_owned())
    );
    rig.ask(alerts::Cmd::Mute { id }).unwrap();
    assert!(matches!(
        rig.alert("restart-loop:shop/web").unwrap().status,
        Status::Acknowledged { until: Some(_), .. }
    ));
    assert_eq!(
        refused(rig.ask(alerts::Cmd::Acknowledge { id: 999 })),
        (Why::Missing, "That alert is no longer there.".to_owned())
    );

    rig.wait(600);
    assert_eq!(
        rig.ask(alerts::Cmd::Acknowledge { id })
            .unwrap()
            .note
            .unwrap(),
        "It resolved by itself just before you got to it. There is nothing more to do."
    );
    assert_eq!(
        refused(rig.ask(alerts::Cmd::Reopen { id })).1,
        "Its cause is gone, so it cannot be reopened. It opens by itself if the cause comes back."
    );

    // Back within ten minutes: the same alert, flapping, nobody told again.
    rig.crash_loop(3, 1);
    let again = rig.alert("restart-loop:shop/web").unwrap();
    assert_eq!(again.id, id);
    assert_eq!(again.flapped, 1);
    assert_eq!(again.status, Status::Open);
}

#[test]
fn thresholds_and_rules_are_checked_kept_and_survive_a_restart() {
    let mut rig = Rig::start("rules", false).shop();
    assert_eq!(
        refused(rig.ask(alerts::Cmd::SetThreshold {
            rule: RuleKind::DeployFailed,
            value: 3
        })),
        (
            Why::Invalid,
            "\"Deploy failed\" has no number to change.".to_owned()
        )
    );
    assert_eq!(
        refused(rig.ask(alerts::Cmd::SetThreshold {
            rule: RuleKind::AppDown,
            value: 5
        })),
        (
            Why::Invalid,
            "seconds with nothing running: between 10 and 3600; 5 is outside that.".to_owned()
        )
    );
    assert_eq!(
        rig.ask(alerts::Cmd::SetThreshold {
            rule: RuleKind::RestartLoop,
            value: 2
        })
        .unwrap()
        .note
        .unwrap(),
        "\"Restart loop\" now fires when a container restarts 2 times within 10 minutes."
    );
    rig.crash_loop(2, 1);
    assert!(
        rig.alert("restart-loop:shop/web").is_some(),
        "two is enough now"
    );

    rig.ask(alerts::Cmd::SetRule {
        rule: RuleKind::RestartLoop,
        on: false,
    })
    .unwrap();
    rig.wait(1);
    assert_eq!(
        resolved_how(&rig.alert("restart-loop:shop/web").unwrap()),
        "Its rule was switched off."
    );
    rig.crash_loop(2, 1);
    assert_eq!(rig.data().alerts.open_count(), 0, "off raises nothing");

    let rig = rig.restart();
    let data = rig.data();
    let rule = data.alerts.rule(RuleKind::RestartLoop).unwrap();
    assert!(!rule.on);
    assert_eq!(rule.threshold, 2);
    assert_eq!(data.alerts.alerts.len(), 1, "the alert list is kept");
}

#[test]
fn the_webhook_posts_new_alerts_and_a_failing_one_is_named() {
    let mut rig = Rig::start("webhook", true).shop();
    let channel = rig.data().alerts.channels[2].clone();
    assert_eq!(channel.name, "Webhook");
    assert_eq!(
        channel.target, "hooks.example.com/…",
        "the secret path is not shown"
    );
    assert!(channel.on, "a webhook Havn was started with is on");

    rig.crash_loop(3, 1);
    rig.wait(1);
    let sent = rig.sent();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].0, WEBHOOK);
    let body: serde_json::Value = serde_json::from_str(&sent[0].1).unwrap();
    assert_eq!(body["event"], "raised");
    assert_eq!(body["alert"]["title"], "shop / web is in a restart loop");
    let told = rig.alert("restart-loop:shop/web").unwrap().told;
    assert_eq!(told.len(), 1);
    assert_eq!(
        (told[0].who.as_str(), told[0].how.as_str()),
        ("Every admin", "Webhook")
    );
    assert!(told[0].failure.is_empty());

    // The receiver stops answering: a test says so once it has been tried.
    *rig.capture.failure.lock().unwrap() = Some("it answered 404 Not Found".to_owned());
    let note = rig
        .ask(alerts::Cmd::TestChannel {
            name: "Webhook".into(),
        })
        .unwrap()
        .note
        .unwrap();
    assert!(
        note.starts_with("Sending a test message to hooks.example.com/… through Webhook."),
        "{note}"
    );
    rig.wait(2);
    let channel = rig.data().alerts.channels[2].clone();
    assert_eq!(channel.failing, "it answered 404 Not Found");
    assert!(matches!(channel.tested, Some((_, false))));
    assert!(!rig.data().alerts.reaches_someone());

    // Switching it off is kept, also across a restart.
    let note = rig
        .ask(alerts::Cmd::SetChannel {
            name: "Webhook".into(),
            on: false,
        })
        .unwrap()
        .note
        .unwrap();
    assert_eq!(
        note,
        "No channel is on now. Alerts are still raised and listed here, and nobody is told."
    );
    let rig = rig.restart();
    assert!(!rig.data().alerts.channels[2].on);
}

#[test]
fn a_webhook_s_address_in_what_an_earlier_havn_kept_is_forgotten() {
    let mut rig = Rig::start("webhook-address", true).shop();
    let failure = format!("error sending request for url ({WEBHOOK})");
    *rig.capture.failure.lock().unwrap() = Some(failure.clone());
    rig.crash_loop(3, 1);
    rig.wait(2);
    assert_eq!(rig.data().alerts.channels[2].failing, failure);
    rig.engine.save().unwrap();
    let rig = rig.restart();
    let failing = &rig.data().alerts.channels[2].failing;
    assert_eq!(failing, "error sending request");
    let told = rig.alert("restart-loop:shop/web").unwrap().told;
    assert_eq!(told[0].failure, "error sending request");
}

#[test]
fn a_disk_that_fills_raises_an_alert_once_a_day_of_it_is_known() {
    // On the world itself: no runtime reports a disk yet, so the figures
    // are set the way a host inspector would set them.
    let mut now = Timestamp::from_millis(START);
    let mut world = World::new(now);
    let host = RuntimeInfo {
        engine: "mock".to_owned(),
        engine_version: "1".to_owned(),
        os: "linux".to_owned(),
        arch: "x86_64".to_owned(),
        cpus: 4,
        memory: ByteSize::gib(8),
    };
    let observe = |now| {
        let said = Reading {
            host: Some(host.clone()),
            listing: Listing::Said(Listed::default()),
            ..Reading::default()
        };
        Observation {
            now,
            // The server of a world that was not given a name.
            servers: [(String::new(), said)].into(),
            ..Observation::default()
        }
    };
    world.tick(observe(now));
    let node = &mut world.data.cluster.nodes[0];
    node.disk = ByteSize::gib(100);
    node.disk_used = ByteSize::gib(70);
    for hour in 1..=25 {
        now = now.plus(Duration::from_secs(3_600));
        // Five GiB a day.
        world.data.cluster.nodes[0].disk_used =
            ByteSize(ByteSize::gib(70).bytes() + hour * (ByteSize::gib(5).bytes() / 24));
        world.tick(observe(now));
    }
    let alert = world
        .data
        .alerts
        .alerts
        .iter()
        .find(|alert| alert.rule == RuleKind::DiskFilling)
        .expect("about 5 days left, under the 30 of the rule");
    assert!(
        alert.title.contains("the disk is full in about"),
        "{}",
        alert.title
    );
    assert!(
        alert.text.starts_with("It fills by 5.0 GiB a day"),
        "{}",
        alert.text
    );
    let per_day = world.data.nodes.details[0].fills_per_day.bytes();
    assert_eq!(
        per_day.div_ceil(1 << 20),
        5 * 1_024,
        "the page says the same"
    );
}

// ---- advice ----

#[test]
fn a_new_app_is_watched_until_there_are_enough_figures() {
    let mut rig = Rig::start("watched", false).shop();
    let data = rig.data();
    assert!(matches!(&data.advice.watching[..], [w] if w.app == "shop" && w.why == Waiting::New));
    rig.wait(120);
    assert!(rig.data().advice.watching.is_empty());
}

#[test]
fn hot_replicas_bring_scale_out_advice_and_applying_it_scales_like_a_person() {
    let mut rig = Rig::start("scale-out", false).shop();
    rig.load.insert("shop".into(), (0.95, 100e6));
    // The window must be covered (3 min) and the reason must hold (1 min).
    rig.wait(200);
    assert!(
        rig.advice(Kind::ScaleOut).is_none(),
        "not held long enough yet"
    );
    rig.wait(70);
    let advice = rig.advice(Kind::ScaleOut).expect("scale-out advice");
    assert_eq!(advice.change, Change::Replicas { from: 1, to: 2 });
    assert_eq!(advice.title, "Run one more replica of shop / web");
    assert!(advice.urgent);
    assert!(!advice.trend.is_empty(), "the figures behind it are shown");
    assert!(
        advice
            .evidence
            .iter()
            .any(|(label, _)| label == "Busiest replica, p95 CPU"),
        "{:?}",
        advice.evidence
    );

    let note = rig
        .ask(advice::Cmd::Apply { id: advice.id })
        .unwrap()
        .note
        .unwrap();
    assert_eq!(
        note,
        "shop / web now wants 2 replicas instead of 1. Havn reads the figures again in 2 min to see whether it helped."
    );
    assert_eq!(rig.replicas(), 2);
    assert_eq!(
        refused(rig.ask(advice::Cmd::Apply { id: advice.id })),
        (Why::Conflict, "admin already applied this.".to_owned())
    );
    rig.wait(5);
    assert_eq!(
        rig.data().cluster.of_app("shop").count(),
        2,
        "a second container runs"
    );

    // The load spreads: it helped.
    rig.load.insert("shop".into(), (0.45, 100e6));
    rig.wait(130);
    let measured = rig.data().advice.get(advice.id).cloned().unwrap();
    assert_eq!(measured.verdict, Verdict::Helped, "{}", measured.after);
    assert_eq!(measured.after, "CPU at 45% of the limit");
}

#[test]
fn scaling_in_that_makes_things_worse_is_undone_by_havn() {
    let mut rig = Rig::start("scale-in", false).shop();
    rig.ask(apps::Cmd::Scale {
        app: "shop".into(),
        process: "web".into(),
        replicas: 2,
    })
    .unwrap();
    rig.load.insert("shop".into(), (0.05, 100e6));
    rig.wait(400);
    let advice = rig.advice(Kind::ScaleIn).expect("scale-in advice");
    assert_eq!(advice.change, Change::Replicas { from: 2, to: 1 });
    rig.ask(advice::Cmd::Apply { id: advice.id }).unwrap();
    assert_eq!(rig.replicas(), 1);

    rig.load.insert("shop".into(), (0.9, 100e6));
    rig.wait(130);
    let measured = rig.data().advice.get(advice.id).cloned().unwrap();
    assert_eq!(measured.verdict, Verdict::Worse, "{}", measured.after);
    assert_eq!(rig.replicas(), 2, "Havn put it back");
    assert!(
        measured.note.starts_with("Undone by Havn"),
        "{}",
        measured.note
    );
    let audit = rig.data().audit;
    let undone = audit
        .iter()
        .find(|entry| entry.action == "undo_advice")
        .unwrap();
    assert_eq!((undone.who.as_str(), undone.via), ("Havn", Via::Havn));
    assert_eq!(
        refused(rig.ask(advice::Cmd::Undo { id: advice.id })).1,
        "Havn already undid this, because it made things worse."
    );
}

#[test]
fn advice_that_no_longer_fits_is_withdrawn_instead_of_applied() {
    let mut rig = Rig::start("stale", false).shop();
    rig.load.insert("shop".into(), (0.95, 100e6));
    rig.wait(270);
    let advice = rig.advice(Kind::ScaleOut).unwrap();
    // Someone scales by hand meanwhile, before the advisor looks again.
    rig.ask(apps::Cmd::Scale {
        app: "shop".into(),
        process: "web".into(),
        replicas: 3,
    })
    .unwrap();
    assert_eq!(
        refused(rig.ask(advice::Cmd::Apply { id: advice.id })),
        (
            Why::Conflict,
            "shop / web was changed since this advice was made (it now has 3 replicas), so it no longer fits and was withdrawn. Nothing was changed.".to_owned()
        )
    );
    assert_eq!(rig.replicas(), 3);
    assert!(matches!(
        rig.data().advice.get(advice.id).unwrap().status,
        AdviceStatus::Withdrawn { .. }
    ));
}

#[test]
fn advice_there_is_no_room_for_stays_open() {
    let mut rig = Rig::start("no-room", false).shop();
    rig.ask(config::Cmd::SetProcess {
        app: "shop".into(),
        process: "web".into(),
        min: 1,
        max: 6,
        cpu_millis: 500,
        memory_mib: 9 * 1_024,
    })
    .unwrap();
    rig.load.insert("shop".into(), (0.95, 100e6));
    rig.wait(400);
    let advice = rig.advice(Kind::ScaleOut).unwrap();
    assert_eq!(
        refused(rig.ask(advice::Cmd::Apply { id: advice.id })),
        (
            Why::NoRoom,
            "No server has room for another shop / web: local has 7 GiB free, 2 GiB short. Nothing was changed; the advice stays open.".to_owned()
        )
    );
    assert!(
        rig.data()
            .advice
            .get(advice.id)
            .unwrap()
            .status
            .is_pending()
    );
}

#[test]
fn snooze_dismiss_and_undo_follow_the_simulation() {
    let mut rig = Rig::start("snooze", false).shop();
    rig.load.insert("shop".into(), (0.95, 100e6));
    rig.wait(270);
    let id = rig.advice(Kind::ScaleOut).unwrap().id;
    assert_eq!(
        refused(rig.ask(advice::Cmd::Undo { id })).1,
        "This advice is open: there is nothing to undo."
    );
    rig.ask(advice::Cmd::Snooze { id }).unwrap();
    assert_eq!(
        refused(rig.ask(advice::Cmd::Snooze { id })).1,
        "Only open advice can be snoozed. This one was settled meanwhile."
    );
    assert_eq!(
        rig.ask(advice::Cmd::Undo { id }).unwrap().note.unwrap(),
        "It is open again."
    );
    rig.ask(advice::Cmd::Dismiss { id }).unwrap();
    assert_eq!(
        refused(rig.ask(advice::Cmd::Dismiss { id })).1,
        "This advice was settled meanwhile, so there is nothing to dismiss."
    );
    assert_eq!(
        refused(rig.ask(advice::Cmd::Apply { id })).1,
        "admin dismissed this. Reopen it first if it should be applied after all."
    );
    // A "no" holds while things stay as they are.
    rig.wait(120);
    let open: Vec<_> = rig
        .data()
        .advice
        .advice
        .into_iter()
        .filter(|advice| advice.status.is_pending())
        .collect();
    assert!(open.is_empty(), "{open:?}");
    assert_eq!(
        refused(rig.ask(advice::Cmd::Apply { id: 999 })),
        (Why::Missing, "That advice is no longer there.".to_owned())
    );
}

#[test]
fn memory_advice_for_a_process_killed_for_memory_goes_through_the_limits_path() {
    let mut rig = Rig::start("memory", false).shop();
    rig.crash_loop(1, 137);
    let advice = rig.advice(Kind::MoreMemory).expect("said at once");
    assert_eq!(advice.title, "Give shop / web more memory");
    assert_eq!(
        advice.change,
        Change::Memory {
            from: ByteSize::mib(512),
            to: ByteSize::mib(640)
        }
    );
    assert!(rig.advice(Kind::RestartLoop).is_none(), "memory is the fix");
    // The limit changes as a person's change does: through the app
    // settings, as a release with new containers.
    rig.ask(advice::Cmd::Apply { id: advice.id })
        .expect("applied through the app settings");
    rig.wait(15);
    let data = rig.data();
    let process = data.app("shop").unwrap().process("web").cloned().unwrap();
    assert_eq!(process.memory, ByteSize::mib(640));
    assert!(
        data.cluster
            .of_app("shop")
            .all(|container| container.memory_limit == ByteSize::mib(640)),
        "the containers run with the new limit"
    );
    assert_ne!(
        data.advice.get(advice.id).unwrap().status,
        AdviceStatus::Open
    );
}

#[test]
fn advice_whose_target_moves_with_the_figures_stays_what_was_offered() {
    let mut rig = Rig::start("moving-target", false).shop();
    rig.set_process(2_000, 5);
    rig.wait(10);
    rig.load.insert("shop".into(), (0.05, 100e6));
    rig.wait(420);
    let offered = rig.advice(Kind::LessCpu).expect("a lower CPU limit");
    assert_eq!(
        offered.change,
        Change::Cpu {
            from: 2.0,
            to: 0.25
        }
    );

    // A little busier: the rule would now stop at a whole core.
    rig.load.insert("shop".into(), (0.2, 100e6));
    rig.wait(180);
    let data = rig.data();
    let all: Vec<_> = data
        .advice
        .advice
        .iter()
        .filter(|advice| advice.kind == Kind::LessCpu)
        .collect();
    assert_eq!(all.len(), 1, "{all:?}");
    assert_eq!(all[0].status, AdviceStatus::Open);
    assert_eq!(all[0].change, offered.change);
    assert_eq!(all[0].evidence, offered.evidence, "it names the target");
    assert_eq!(all[0].before, "Peak 20% of the limit", "the figures move");

    // What the page says about it is true of a server.
    let mut h = Harness::over(rig, data, Route::Attention(AttentionTab::Now));
    h.wait(1);
    assert!(
        h.sees("New replicas with the new limit start beside the old ones, as a deploy."),
        "{}",
        h.text()
    );
    assert!(!h.sees("nothing restarts"), "{}", h.text());
}

#[test]
fn limits_put_back_after_a_failed_deploy_are_not_judged() {
    let mut rig = Rig::start("limits-failed", false).shop();
    rig.crash_loop(1, 137);
    let id = rig.advice(Kind::MoreMemory).expect("said at once").id;
    rig.runtime.refuse_starts.store(true, Ordering::SeqCst);
    rig.ask(advice::Cmd::Apply { id }).unwrap();
    rig.wait(130);
    let data = rig.data();
    let process = data.app("shop").unwrap().process("web").unwrap();
    assert_eq!(process.memory, ByteSize::mib(512), "the deploy failed");
    let measured = data.advice.get(id).cloned().unwrap();
    assert_eq!(measured.verdict, Verdict::NotMeasured, "{measured:?}");
    assert_eq!(measured.after, "The change is no longer in place");

    let mut h = Harness::over(rig, data, Route::Attention(AttentionTab::Advice));
    h.wait(1);
    let text = h.text();
    assert!(h.sees("Measured 2 min after applying."), "{text}");
    assert!(h.sees("1 applied, 0 helped"), "{text}");
}

#[test]
fn advice_that_cannot_be_judged_any_more_makes_room_for_new_advice() {
    let mut rig = Rig::start("not-judged", false).shop();
    rig.load.insert("shop".into(), (0.95, 100e6));
    rig.wait(270);
    let id = rig.advice(Kind::ScaleOut).expect("scale-out advice").id;
    rig.ask(advice::Cmd::Apply { id }).unwrap();
    rig.wait(5);

    // The server is switched off. Minutes are kept for an hour and five.
    let verdict_after = |rig: &mut Rig, minutes: i64| {
        rig.clock.0.fetch_add(minutes * 60_000, Ordering::SeqCst);
        rig.wait(1);
        let advice = rig.data().advice.get(id).cloned().unwrap();
        (advice.verdict, advice.after)
    };
    assert_eq!(verdict_after(&mut rig, 60).0, Verdict::Measuring);
    let (verdict, after) = verdict_after(&mut rig, 5);
    assert_eq!(verdict, Verdict::NotMeasured);
    assert_eq!(after, "There were not enough figures to judge it");

    rig.wait(300);
    let next = rig.advice(Kind::ScaleOut).unwrap();
    assert_ne!(next.id, id);
    assert_eq!(next.change, Change::Replicas { from: 2, to: 3 });
}

#[test]
fn what_havn_could_not_put_back_is_not_called_undone() {
    let mut rig = Rig::start("not-undone", false).shop();
    rig.ask(apps::Cmd::Scale {
        app: "shop".into(),
        process: "web".into(),
        replicas: 2,
    })
    .unwrap();
    rig.load.insert("shop".into(), (0.05, 100e6));
    rig.wait(400);
    let id = rig.advice(Kind::ScaleIn).expect("scale-in advice").id;
    rig.ask(advice::Cmd::Apply { id }).unwrap();
    // The bounds no longer allow the replica that would come back.
    rig.set_process(500, 1);
    rig.load.insert("shop".into(), (0.9, 100e6));
    rig.wait(130);
    let measured = rig.data().advice.get(id).cloned().unwrap();
    assert_eq!(rig.replicas(), 1);
    assert_eq!(measured.verdict, Verdict::NoChange, "{measured:?}");
    assert!(
        measured
            .after
            .contains("too hot, and Havn could not put it back: web may have 1 to 1 replicas"),
        "{}",
        measured.after
    );
    assert!(measured.note.is_empty(), "{}", measured.note);
    assert_ne!(
        refused(rig.ask(advice::Cmd::Undo { id })).1,
        "Havn already undid this, because it made things worse."
    );
}

#[test]
fn deleting_an_app_withdraws_its_advice_and_resolves_its_alerts() {
    let mut rig = Rig::start("delete", false).shop();
    rig.crash_loop(3, 1);
    let looping = rig.advice(Kind::RestartLoop).unwrap();
    rig.ask(apps::Cmd::Delete { app: "shop".into() }).unwrap();
    rig.wait(2);
    assert_eq!(
        resolved_how(&rig.alert("restart-loop:shop/web").unwrap()),
        "shop was deleted."
    );
    assert!(matches!(
        &rig.data().advice.get(looping.id).unwrap().status,
        AdviceStatus::Withdrawn { why, .. } if why == "shop / web no longer exists."
    ));
    let incidents = rig.data().analytics.incidents;
    assert!(
        incidents
            .iter()
            .any(|incident| incident.cause == Cause::RestartLoop),
        "incidents keep the app's name"
    );
}

// ---- analytics ----

#[test]
fn analytics_begin_with_the_installation_and_never_invent_response_times() {
    let mut rig = Rig::start("analytics", false).shop();
    let data = rig.data();
    assert!(data.analytics.since.is_some());
    assert!(data.analytics.incidents.is_empty(), "nothing went wrong");
    assert!(
        data.analytics.response_ms.is_empty(),
        "nothing measures requests yet"
    );
    assert!(data.analytics.impacts.is_empty());
    assert!(data.analytics.load.is_empty(), "no hour of figures yet");

    // An hour of figures gives the weekly pattern its first hour.
    rig.load.insert("shop".into(), (0.5, 100e6));
    rig.wait(3_660);
    let load = rig.data().analytics.load;
    assert_eq!(load.len(), 7);
    assert!(load.iter().all(|day| day.len() == 24));
    let busiest = load.iter().flatten().copied().fold(0.0, f64::max);
    assert!((busiest - 1.0).abs() < 1e-9, "{load:?}");

    let h = Harness::over(rig, data, Route::Analytics);
    assert!(h.problems().is_empty(), "{:?}", h.problems());
    assert!(h.sees("Not measured"), "{}", h.text());
    assert!(
        !h.sees("Failed requests0"),
        "no failed-request figure is made up"
    );
}

// ---- the figures on disk ----

/// The figures of shop / web in `dir`, as minutes and hours that began at
/// these moments.
fn kept_figures(dir: &Path) -> (Vec<i64>, Vec<i64>) {
    let file = std::fs::read(dir.join(HISTORY)).unwrap();
    let history: serde_json::Value = serde_json::from_slice(&file).unwrap();
    let track = &history["tracks"][0];
    assert_eq!(track["app"], "shop");
    let moments = |of: &str| {
        let entries = track[of].as_array().unwrap().iter();
        entries.map(|entry| entry["at"].as_i64().unwrap()).collect()
    };
    (moments("minutes"), moments("hours"))
}

fn state(dir: &Path) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(dir.join("state.json")).unwrap()).unwrap()
}

fn write_state(dir: &Path, state: &serde_json::Value) {
    std::fs::write(dir.join("state.json"), state.to_string()).unwrap();
}

const HISTORY: &str = "process-history.json";

/// Shop with one hour of figures from before, in its state file, as an
/// earlier Havn kept them.
fn from_an_earlier_havn(test: &str) -> Rig {
    let rig = Rig::start(test, false).shop();
    let _ = std::fs::remove_file(rig.dir.join(HISTORY));
    let mut old = state(&rig.dir);
    old["world"]["insight"]["history"] = serde_json::json!({ "tracks": [{
        "app": "shop",
        "process": "web",
        "minutes": [],
        "hours": [{
            "at": START - START % 3_600_000 - 3_600_000,
            "minutes": 60,
            "cores": 0.5,
            "memory_peak": 100e6,
            "memory_p99": 90e6,
        }],
        "open": null,
    }]});
    write_state(&rig.dir, &old);
    rig.restart()
}

#[test]
fn figures_in_an_earlier_state_file_move_to_a_file_of_their_own() {
    let mut rig = from_an_earlier_havn("history-upgrade");
    let busy = |rig: &Rig| {
        let load = rig.data().analytics.load;
        load.iter().flatten().filter(|share| **share > 0.0).count()
    };
    assert_eq!(busy(&rig), 1, "the hour from before is known");
    assert_eq!(kept_figures(&rig.dir).1.len(), 1);
    assert_eq!(state(&rig.dir)["world"]["insight"].get("history"), None);

    // And it goes on from there.
    rig.load.insert("shop".into(), (0.5, 100e6));
    rig.wait(130);
    let rig = rig.restart();
    assert_eq!(busy(&rig), 1);
    let (minutes, hours) = kept_figures(&rig.dir);
    assert!(!minutes.is_empty());
    assert_eq!(hours.len(), 1);
}

#[test]
fn figures_survive_a_restart_and_are_written_a_last_time_on_the_way_out() {
    let mut rig = Rig::start("history-restart", false).shop();
    rig.load.insert("shop".into(), (0.5, 100e6));
    rig.wait(180);
    // What was collected since the last flush is written with the state.
    rig.engine.save().unwrap();
    let (before, _) = kept_figures(&rig.dir);
    assert!(before.len() >= 2, "{before:?}");

    let mut rig = rig.restart();
    rig.load.insert("shop".into(), (0.5, 100e6));
    rig.wait(180);
    rig.engine.save().unwrap();
    let (after, _) = kept_figures(&rig.dir);
    assert!(after.starts_with(&before));
    let gaps: Vec<i64> = after.windows(2).map(|pair| pair[1] - pair[0]).collect();
    assert!(gaps.iter().all(|gap| *gap == 60_000), "no hole: {gaps:?}");
    assert!(after.len() >= before.len() + 3);
}

#[test]
fn a_missing_or_damaged_history_costs_the_figures_and_nothing_else() {
    for (test, damage) in [
        ("history-missing", None),
        ("history-damaged", Some(r#"{"tracks":[{"app":"shop","#)),
    ] {
        let rig = from_an_earlier_havn(test);
        let file = rig.dir.join(HISTORY);
        match damage {
            None => std::fs::remove_file(&file).unwrap(),
            Some(text) => std::fs::write(&file, text).unwrap(),
        }
        let mut rig = rig.restart();
        let data = rig.data();
        assert_eq!(data.app("shop").unwrap().live, Some(1), "{test}");
        assert!(data.analytics.load.is_empty(), "{test}: nothing is known");

        rig.load.insert("shop".into(), (0.5, 100e6));
        rig.wait(130);
        let (minutes, hours) = kept_figures(&rig.dir);
        assert!(!minutes.is_empty() && hours.is_empty(), "{test}");
    }
}

#[test]
fn havns_own_backup_holds_the_figures_up_to_now() {
    let mut rig = Rig::start("history-backup", false).shop();
    let target = support::fresh_dir("history-backup-target");
    std::fs::create_dir_all(&target).unwrap();
    rig.load.insert("shop".into(), (0.5, 100e6));
    rig.wait(130);
    // The next flush is not due yet: only the backup writes the file again.
    std::fs::remove_file(rig.dir.join(HISTORY)).unwrap();
    rig.ask(system::Cmd::SetBackupTarget {
        address: target.display().to_string(),
        login: None,
    })
    .unwrap();
    rig.wait(1);

    let fresh = support::fresh_dir("history-backup-restored");
    backup::restore(&target, &rig.dir.join(KEY_FILE), &fresh, rig.data().now).unwrap();
    let (minutes, _) = kept_figures(&fresh);
    assert!(minutes.len() >= 2, "{minutes:?}");
}

#[test]
fn time_without_havn_is_not_known_rather_than_up() {
    let mut rig = Rig::start("away", false).shop();
    rig.wait(5);
    let rig = rig.restart();
    assert!(
        rig.data().analytics.incidents.is_empty(),
        "a quick restart is not worth one"
    );

    rig.clock.0.fetch_add(8 * 3_600_000, Ordering::SeqCst);
    let mut rig = rig.restart();
    rig.wait(5);
    let data = rig.data();
    let [away] = &data.analytics.incidents[..] else {
        panic!("{:?}", data.analytics.incidents);
    };
    assert_eq!(away.cause, Cause::ServerSilent);
    assert_eq!(away.what, "Havn was not running on local");
    assert_eq!(away.affected, vec![("shop".to_owned(), Effect::NoData)]);
    let lasted = away.to.unwrap().duration_since(away.from);
    assert!(lasted >= Duration::from_secs(8 * 3_600), "{lasted:?}");

    let h = Harness::over(rig, data, Route::Analytics);
    assert!(h.sees("not known 8 h"), "{}", h.text());
}

#[test]
fn a_runtime_slow_to_answer_is_not_havn_being_away() {
    let mut rig = Rig::start("slow-runtime", false).shop();
    rig.runtime.stall.store(15_000, Ordering::SeqCst);
    rig.wait(5);
    let incidents = rig.data().analytics.incidents;
    assert!(incidents.is_empty(), "{incidents:?}");

    // The server sleeps, and Havn with it.
    rig.clock.0.fetch_add(60_000, Ordering::SeqCst);
    rig.wait(1);
    let incidents = rig.data().analytics.incidents;
    assert_eq!(incidents[0].what, "Havn was not running on local");
}

#[test]
fn a_server_silent_when_havn_stopped_is_one_incident() {
    let mut rig = Rig::start("away-silent", false).shop();
    rig.runtime.silent.store(true, Ordering::SeqCst);
    rig.wait(5);
    rig.runtime.silent.store(false, Ordering::SeqCst);
    rig.clock.0.fetch_add(3_600_000, Ordering::SeqCst);
    let rig = rig.restart();
    let incidents = rig.data().analytics.incidents;
    assert_eq!(incidents.len(), 1, "{incidents:?}");
    assert_eq!(incidents[0].what, "local stopped reporting");
    assert!(incidents[0].to.is_some());
}

#[test]
fn the_attention_page_shows_what_is_real() {
    let mut rig = Rig::start("page", false).shop();
    rig.crash_loop(3, 1);
    let data = rig.data();
    let mut h = Harness::over(rig, data, Route::Attention(AttentionTab::Now));
    h.wait(1);
    assert!(h.sees("shop / web is in a restart loop"), "{}", h.text());
    assert!(h.sees("shop / web keeps restarting"), "{}", h.text());
    assert!(h.problems().is_empty(), "{:?}", h.problems());
}

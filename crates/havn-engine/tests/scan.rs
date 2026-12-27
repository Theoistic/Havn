//! Scanning the image of a deploy against the real engine, on the mock
//! runtime, whose scanner answers as each test tells it.

#![allow(clippy::unwrap_used)]

mod support;

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use havn_engine::{Actor, Settle};
use havn_runtime_api::{ContainerRuntime, MountSource, labels};
use havn_runtime_mock::ExecReply;
use havn_types::ImageId;
use havn_ui_contract::data::audit::Via;
use havn_ui_contract::data::deploys::scan::{Scan, Severity};
use havn_ui_contract::data::deploys::{
    Cmd, Deploy, DeployState, Setup, Source, StepKind, StepProgress,
};
use havn_ui_contract::data::system::{self, Rule};
use havn_ui_contract::data::{Command, Outcome, Why, apps, config};
use havn_ui_core::Route;
use support::{FakeGit, Sim, admin, fresh_dir};

/// Images named by their digest, as every image is once it is pulled.
const V1: &str = "ghcr.io/acme/shop@sha256:1111";
const V2: &str = "ghcr.io/acme/shop@sha256:2222";

const NOTHING: &str = r#"{"SchemaVersion": 2,
    "Metadata": {"OS": {"Family": "alpine", "Name": "3.20.1"}},
    "Results": [{"Target": "/tmp/image.tar (alpine 3.20.1)", "Class": "os-pkgs"}]
}"#;
const A_SECRET: &str = r#"{"SchemaVersion": 2,
    "Metadata": {"OS": {"Family": "alpine", "Name": "3.20.1"}},
    "Results": [{"Target": "/tmp/image.tar (alpine 3.20.1)", "Class": "os-pkgs"}, {
    "Target": "/app/.env",
    "Class": "secret",
    "Secrets": [{
        "RuleID": "aws-access-key-id",
        "Title": "AWS Access Key ID",
        "Severity": "CRITICAL",
        "StartLine": 3,
        "Match": "KEY=AKIAIOSFODNN7EXAMPLE"
    }]
}]}"#;
const HOLES: &str = r#"{"SchemaVersion": 2,
    "Metadata": {"OS": {"Family": "alpine", "Name": "3.20.1"}},
    "Results": [{
    "Target": "/tmp/image.tar (alpine 3.20.1)",
    "Class": "os-pkgs",
    "Vulnerabilities": [
        {"VulnerabilityID": "CVE-1", "PkgName": "openssl", "InstalledVersion": "3.1.4",
         "Severity": "CRITICAL", "Title": "nobody can fix it"},
        {"VulnerabilityID": "CVE-2", "PkgName": "zlib", "InstalledVersion": "1.2",
         "FixedVersion": "1.3", "Severity": "HIGH"}
    ]
}]}"#;

fn a_hole_with_a_fix() -> String {
    HOLES.replace(r#""3.1.4","#, r#""3.1.4", "FixedVersion": "3.1.5","#)
}

fn printed(report: &str) -> ExecReply {
    ExecReply {
        stdout: report.as_bytes().to_vec(),
        ..ExecReply::default()
    }
}

/// How often the scanner was run, and with which image.
#[derive(Clone, Default)]
struct Scanned(Arc<Mutex<Vec<String>>>);

impl Scanned {
    fn images(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

/// The scanner of `sim` answers from now on what `answer` says of the image
/// it was given.
fn scanner(sim: &Sim, answer: impl Fn(&str) -> ExecReply + Send + Sync + 'static) -> Scanned {
    let scanned = Scanned::default();
    let seen = scanned.clone();
    sim.mock.respond_to_exec(move |call| {
        if !call.spec.command.iter().any(|word| word == "trivy") {
            return ExecReply::default();
        }
        let archive = &call.files["/tmp/image.tar"];
        let wanted = format!("-ge {} ]", archive.len());
        assert!(call.spec.command[2].contains(&wanted), "{:?}", call.spec);
        let archive = String::from_utf8(archive.clone()).unwrap();
        let archive = archive.strip_prefix("mock image ").unwrap();
        let image = archive.split_once(' ').unwrap().1.to_owned();
        let reply = answer(&image);
        seen.0.lock().unwrap().push(image);
        reply
    });
    scanned
}

fn ask(sim: &mut Sim, command: impl Into<Command>) -> Outcome {
    let outcome = sim.engine.execute(&admin(), command.into());
    sim.pass(1);
    outcome
}

fn rule(sim: &mut Sim, rule: Rule, on: bool) {
    ask(sim, system::Cmd::SetRule { rule, on }).unwrap();
}

/// A fresh installation with `rules` on and an app called shop.
fn shop(test: &str, rules: &[Rule]) -> Sim {
    with_shop(Sim::start(&fresh_dir(test)), rules)
}

fn with_shop(mut sim: Sim, rules: &[Rule]) -> Sim {
    for on in rules {
        rule(&mut sim, *on, true);
    }
    create(&mut sim, "shop");
    sim
}

fn create(sim: &mut Sim, name: &str) {
    ask(sim, apps::Cmd::Create { name: name.into() }).unwrap();
}

fn start(app: &str, image: &str) -> Cmd {
    Cmd::Start {
        app: app.into(),
        source: format!("image {image}"),
        anyway: false,
    }
}

/// Deploys `image` to shop and waits until that is over.
fn deploy(sim: &mut Sim, image: &str) -> Deploy {
    ask(sim, start("shop", image)).unwrap();
    sim.pass(15);
    newest(sim)
}

/// The log says this once an image is really being scanned.
const SCANS: &str = "Scanning every layer of the image";
const WAITS: &str = "Waiting for the scan of another deploy to end.";

/// A fresh installation with `rules` on and an app called shop, whose
/// repository stays at one commit.
fn with_code(test: &str, rules: &[Rule]) -> Sim {
    let git = FakeGit::at("4f2c1a9e0b7d6c5a4f3e2d1c0b9a8f7e6d5c4b3a");
    let sim = Sim::start_with(&fresh_dir(test), move |config| config.git = Some(git));
    with_shop(sim, rules)
}

/// Builds shop's commit from `dockerfile` and deploys it, without waiting.
/// Another Dockerfile makes another image.
fn begin_build(sim: &Sim, dockerfile: &str) {
    let mut setup = Setup::new("shop");
    setup.source = Source::Repository;
    setup.repository = "https://github.com/acme/shop".into();
    setup.on_push = false;
    setup.dockerfile = dockerfile.into();
    let start = Cmd::Start {
        app: "shop".into(),
        source: setup.source_line(),
        anyway: false,
    };
    for command in [Cmd::Configure { setup }, start] {
        sim.engine.execute(&admin(), command.into()).unwrap();
    }
}

fn build(sim: &mut Sim, dockerfile: &str) -> Deploy {
    begin_build(sim, dockerfile);
    sim.pass(15);
    newest(sim)
}

/// What the image of `deploy` is called.
fn image_of(sim: &Sim, deploy: &Deploy) -> String {
    let data = sim.data();
    let release = data.app(&deploy.app).unwrap().release(deploy.release);
    release.unwrap().image.clone()
}

/// Which image the engine has under `name` now.
fn image_called(sim: &Sim, name: &str) -> ImageId {
    let usage = sim.drive(sim.mock.disk_usage()).unwrap();
    let mut images = usage.images.into_iter();
    let found = images.find(|image| image.tags.iter().any(|tag| tag == name));
    found.unwrap().id
}

fn newest(sim: &Sim) -> Deploy {
    let deploys = sim.data().deploys;
    deploys.into_iter().max_by_key(|deploy| deploy.id).unwrap()
}

fn scan_of(sim: &Sim, deploy: &Deploy) -> Option<Scan> {
    sim.data().scan_of(deploy.id).cloned()
}

fn reason(deploy: &Deploy) -> &str {
    match &deploy.state {
        DeployState::Failed { reason } => reason,
        other => panic!("it did not fail: {other:?}"),
    }
}

fn said(deploy: &Deploy, text: &str) -> bool {
    deploy.log.iter().any(|line| line.text.contains(text))
}

fn skipped(deploy: &Deploy) -> &str {
    let step = deploy.step(StepKind::Scan).unwrap();
    assert_eq!(step.progress, StepProgress::Skipped, "{step:?}");
    &step.detail
}

/// The containers scans were given that are still there.
fn scanners(sim: &Sim) -> usize {
    (1..=20)
        .map(|id: u32| sim.mock.labelled("havn.scan", &id.to_string()).len())
        .sum()
}

#[test]
fn a_secret_stops_the_deploy_before_anything_of_it_runs() {
    let mut sim = shop("scan-secret", &[Rule::SecretScan]);
    let set = config::Cmd::SetReleaseCommand {
        app: "shop".into(),
        command: "bin/migrate".into(),
    };
    ask(&mut sim, set).unwrap();
    scanner(&sim, |_| printed(A_SECRET));
    let stopped = deploy(&mut sim, V1);

    let why = reason(&stopped);
    assert!(
        why.starts_with(
            "There is a secret in the image: AWS Access Key ID in /app/.env, line 3. Whoever has the image can read it"
        ),
        "{why}"
    );
    assert!(said(&stopped, "Secret: AWS Access Key ID in /app/.env"));
    assert!(said(&stopped, "A person can deploy this image anyway"));
    assert!(!stopped.release_command_ran());
    assert_eq!(sim.runtime_containers(), 0, "the scanner is gone too");
    let data = sim.data();
    assert_eq!(data.app("shop").unwrap().live, None);
    let found = scan_of(&sim, &stopped).unwrap().result.unwrap();
    assert_eq!((found.secrets, found.worst.len()), (1, 1));
    let kept = serde_json::to_string(&data).unwrap();
    assert!(!kept.contains("AKIA"), "the secret itself is kept nowhere");
}

#[test]
fn a_critical_hole_stops_the_deploy_only_when_it_can_be_fixed() {
    let mut sim = shop("scan-holes", &[Rule::CriticalFindings]);
    scanner(&sim, |image| match image {
        V1 => printed(HOLES),
        _ => printed(&a_hole_with_a_fix()),
    });
    let passed = deploy(&mut sim, V1);
    assert_eq!(passed.state, DeployState::Succeeded, "{:?}", passed.log);
    let found = scan_of(&sim, &passed).unwrap().result.unwrap();
    assert_eq!(found.count(Severity::Critical), 1);
    assert_eq!(found.worst.len(), 2, "both are listed");
    let step = passed.step(StepKind::Scan).unwrap();
    assert_eq!(
        step.detail,
        "No secrets of a known kind. Known holes: 1 critical, 1 high."
    );

    let stopped = deploy(&mut sim, V2);
    let why = reason(&stopped);
    assert!(
        why.contains("CVE-1 in openssl 3.1.4, fixed in 3.1.5"),
        "{why}"
    );
    assert_eq!(sim.data().app("shop").unwrap().live, Some(passed.release));
}

#[test]
fn an_image_too_old_to_judge_passes_and_its_page_says_what_is_not_known() {
    let mut sim = shop("scan-old-system", &[Rule::CriticalFindings]);
    let too_old = NOTHING.replace(r#""3.20.1"}"#, r#""3.9.6", "EOSL": true}"#);
    scanner(&sim, move |_| printed(&too_old));
    let passed = deploy(&mut sim, V1);
    assert_eq!(passed.state, DeployState::Succeeded, "{:?}", passed.log);
    let why = "alpine 3.9.6 gets no security updates any more, so holes in its packages may be missing here.";
    assert!(said(&passed, why), "{:?}", passed.log);
    let step = passed.step(StepKind::Scan).unwrap();
    assert!(step.detail.ends_with(why), "{}", step.detail);
    let h = sim.harness(Route::Deploy("shop".into(), passed.id));
    assert!(h.sees("Scan of the image") && h.sees(why), "{}", h.text());
}

#[test]
fn what_the_other_rule_is_about_is_listed_and_does_not_stop() {
    let mut sim = shop("scan-one-rule", &[Rule::CriticalFindings]);
    scanner(&sim, |_| printed(A_SECRET));
    let passed = deploy(&mut sim, V1);
    assert_eq!(passed.state, DeployState::Succeeded, "{:?}", passed.log);
    assert!(said(&passed, "1 secret. No known holes."));
}

#[test]
fn the_scanner_gets_the_image_and_nothing_else_and_is_gone_afterwards() {
    let mut sim = shop("scan-container", &[Rule::SecretScan]);
    let scanned = scanner(&sim, |_| printed(NOTHING));
    ask(&mut sim, start("shop", V1)).unwrap();
    let id = sim.mock.labelled("havn.scan", "1").remove(0);
    let spec = sim.mock.spec(&id).unwrap();
    assert!(
        spec.image
            .as_str()
            .starts_with("ghcr.io/aquasecurity/trivy@sha256:"),
        "named by its digest: {}",
        spec.image
    );
    assert_eq!(spec.mounts.len(), 1, "{:?}", spec.mounts);
    assert_eq!(
        spec.mounts[0].source,
        MountSource::Volume("havn-scanner".into())
    );
    assert!(spec.env.is_empty() && spec.ports.is_empty() && spec.networks.is_empty());
    let limits = spec.resources;
    assert!(limits.memory.is_some() && limits.cpu.is_some() && limits.pids.is_some());
    // It ends by itself, should nobody come back for it.
    assert!(spec.command.unwrap()[0].starts_with("sleep "));

    sim.pass(15);
    assert_eq!(newest(&sim).state, DeployState::Succeeded);
    assert_eq!(scanned.images(), [V1]);
    assert_eq!(scanners(&sim), 0);
    assert!(sim.mock.volumes().contains(&"havn-scanner".to_owned()));
}

#[test]
fn without_a_rule_nothing_is_scanned_and_there_is_no_such_step() {
    let mut sim = shop("scan-off", &[]);
    let scanned = scanner(&sim, |_| printed(A_SECRET));
    let passed = deploy(&mut sim, V1);
    assert_eq!(passed.state, DeployState::Succeeded);
    assert!(passed.step(StepKind::Scan).is_none());
    assert!(scanned.images().is_empty() && scan_of(&sim, &passed).is_none());
}

#[test]
fn the_same_image_is_scanned_once_a_day() {
    let mut sim = shop("scan-again", &[Rule::SecretScan]);
    let scanned = scanner(&sim, |_| printed(NOTHING));
    let first = deploy(&mut sim, V1);
    let again = deploy(&mut sim, V1);
    assert_eq!(again.state, DeployState::Succeeded);
    assert!(
        said(&again, "scanned less than 24 hours ago, for v1 of shop"),
        "{:?}",
        again.log
    );
    assert!(said(&first, SCANS) && !said(&again, SCANS));
    assert_eq!(scan_of(&sim, &again), scan_of(&sim, &first));
    // Under another name and for another app it is the same image.
    create(&mut sim, "copy");
    ask(&mut sim, start("copy", "docker.io/acme/copy@sha256:1111")).unwrap();
    sim.pass(15);
    assert_eq!(newest(&sim).state, DeployState::Succeeded);
    assert_eq!(scanned.images().len(), 1);

    sim.jump(24 * 60 * 60);
    deploy(&mut sim, V1);
    assert_eq!(scanned.images().len(), 2, "new holes become known");
}

#[test]
fn a_scan_does_not_count_for_longer_because_the_clock_was_ahead() {
    let mut sim = shop("scan-clock", &[Rule::SecretScan]);
    let scanned = scanner(&sim, |_| printed(NOTHING));
    let first = deploy(&mut sim, V1);
    sim.set_back(30 * 24 * 60 * 60);
    let at = scan_of(&sim, &first).unwrap().at;
    assert!(at <= sim.data().now, "it was not made in the future");
    sim.jump(24 * 60 * 60);
    deploy(&mut sim, V1);
    assert_eq!(scanned.images().len(), 2);
}

#[test]
fn an_image_whose_name_says_not_which_one_it_is_is_always_scanned() {
    let mut sim = shop("scan-tag", &[Rule::SecretScan]);
    let scanned = scanner(&sim, |_| printed(NOTHING));
    deploy(&mut sim, "ghcr.io/acme/shop:latest");
    deploy(&mut sim, "ghcr.io/acme/shop:latest");
    assert_eq!(scanned.images().len(), 2);
}

#[test]
fn what_ran_before_is_not_scanned_and_says_so() {
    let mut sim = shop("scan-rollback", &[Rule::SecretScan]);
    let scanned = scanner(&sim, |_| printed(NOTHING));
    let first = deploy(&mut sim, V1);
    deploy(&mut sim, V2);
    // Whatever would be found now, going back is not held up by it.
    scanner(&sim, |_| printed(A_SECRET));
    sim.jump(48 * 60 * 60);
    let back = apps::Cmd::Rollback {
        app: "shop".into(),
        to: 1,
    };
    ask(&mut sim, back).unwrap();
    sim.pass(15);
    let back = newest(&sim);
    assert_eq!(back.state, DeployState::Succeeded);
    assert_eq!(
        skipped(&back),
        "Not scanned: v1 ran before, and going back has to be quick"
    );
    assert_eq!(scan_of(&sim, &back), scan_of(&sim, &first), "still known");

    let add = config::Cmd::AddProcess {
        app: "shop".into(),
        process: "worker".into(),
        command: "bin/worker".into(),
    };
    ask(&mut sim, add).unwrap();
    sim.pass(15);
    let settings = newest(&sim);
    assert_eq!(settings.state, DeployState::Succeeded, "{settings:?}");
    assert_eq!(
        skipped(&settings),
        "Not scanned: the image is the one that is live"
    );
    assert_eq!(scanned.images().len(), 2);
}

#[test]
fn an_image_that_cannot_be_scanned_is_not_let_through() {
    let failed = |code, stderr: &str| ExecReply {
        code,
        stderr: stderr.as_bytes().to_vec(),
        ..ExecReply::default()
    };
    let offline = "2026-12-19T15:58:00Z\tFATAL\tFatal error\trun error: init error: DB error: failed to download vulnerability DB: no such host";
    let cases = [
        (
            failed(1, offline),
            "the scanner could not fetch its list of known holes, for which this server has to reach the internet",
        ),
        (failed(137, ""), "the scanner was killed"),
        (failed(2, ""), "the scanner exited with 2."),
        (
            printed("<html>"),
            "what the scanner answered could not be read.",
        ),
        (printed(""), "what the scanner answered could not be read."),
    ];
    let mut sim = shop("scan-fails", &[Rule::CriticalFindings]);
    for (reply, why) in cases {
        scanner(&sim, move |_| reply.clone());
        let stopped = deploy(&mut sim, V1);
        let reason = reason(&stopped);
        assert!(
            reason.starts_with(&format!("The image was not scanned: {why}")),
            "{reason}"
        );
        assert!(sim.data().stopped_by_scan(&stopped).is_some());
        assert_eq!(sim.runtime_containers(), 0);
    }
    // Trying again tries again: a scan that failed says nothing of the image.
    scanner(&sim, |_| printed(NOTHING));
    let id = newest(&sim).id;
    ask(&mut sim, Cmd::Retry { id }).unwrap();
    sim.pass(15);
    assert_eq!(newest(&sim).state, DeployState::Succeeded);
}

#[test]
fn a_scanner_that_cannot_be_fetched_stops_the_deploy() {
    let mut sim = shop("scan-no-scanner", &[]);
    deploy(&mut sim, V1);
    rule(&mut sim, Rule::SecretScan, true);
    sim.mock.refuse_pulls(true);
    let stopped = deploy(&mut sim, V1);
    assert!(said(&stopped, "Fetching the scanner"), "{stopped:?}");
    let why = reason(&stopped);
    let wanted = "The image was not scanned: the scanner could not be started: ";
    assert!(why.starts_with(wanted), "{why}");
    assert_eq!(sim.data().app("shop").unwrap().live, Some(1));
    assert!(sim.data().check_anyway(&stopped).is_ok());
}

#[test]
fn a_person_deploys_the_image_anyway_and_that_is_written_down() {
    let mut sim = shop("scan-anyway", &[Rule::SecretScan]);
    let scanned = scanner(&sim, |_| printed(A_SECRET));
    let stopped = deploy(&mut sim, V1);
    let id = stopped.id;
    let by = |name: &str, via| Actor {
        name: name.to_owned(),
        via,
        ..admin()
    };
    for via in [Via::Agent, Via::Cli, Via::Api] {
        let refused = (sim.engine).execute(&by("assistant", via), Cmd::Anyway { id }.into());
        assert_eq!(
            refused.unwrap_err().message,
            "Only a person in the web UI can deploy anyway."
        );
    }
    let person = by("Tóra", Via::WebUi);
    let receipt = (sim.engine).execute(&person, Cmd::Anyway { id }.into());
    let again = receipt.unwrap().deploy.unwrap();
    sim.pass(15);
    let passed = newest(&sim);
    assert_eq!((passed.id, &passed.state), (again, &DeployState::Succeeded));
    assert_eq!(
        skipped(&passed),
        "Not scanned again: Tóra chose to deploy the image that stopped deploy 1"
    );
    assert_eq!(scanned.images().len(), 1);
    assert_eq!(
        scan_of(&sim, &passed),
        scan_of(&sim, &stopped),
        "what was accepted stays with the release"
    );
    let data = sim.data();
    let app = data.app("shop").unwrap();
    assert_eq!(app.live_release().unwrap().image, V1);
    let entry = (data.audit.iter()).find(|entry| entry.action == "deploy_despite_scan");
    let entry = entry.unwrap();
    assert_eq!(entry.who, "Tóra");
    assert!(
        entry
            .detail
            .contains("deploy 1 was stopped for: There is a secret"),
        "{}",
        entry.detail
    );

    // Accepted once is not accepted for good, and nothing else is passed.
    let next = deploy(&mut sim, V1);
    assert!(matches!(next.state, DeployState::Failed { .. }));
    let refused = ask(&mut sim, Cmd::Anyway { id: again }).unwrap_err();
    assert_eq!(refused.why, Why::Conflict);
}

#[test]
fn a_person_passes_the_scan_and_a_freeze_at_once_and_both_are_written_down() {
    let mut sim = shop("scan-freeze", &[Rule::SecretScan]);
    scanner(&sim, |_| printed(A_SECRET));
    let id = deploy(&mut sim, V1).id;
    let window = system::Cmd::SaveFreeze {
        id: None,
        name: "Weekend".into(),
        when: system::When::Weekly {
            from_day: 4,
            from_hour: 16,
            to_day: 0,
            to_hour: 7,
        },
    };
    ask(&mut sim, window).unwrap();
    let refused = ask(&mut sim, start("shop", V2)).unwrap_err();
    assert!(refused.message.contains("Weekend"), "{}", refused.message);
    ask(&mut sim, Cmd::Anyway { id }).unwrap();
    sim.pass(15);
    assert_eq!(newest(&sim).state, DeployState::Succeeded);
    let audit = sim.data().audit;
    for action in ["deploy_despite_scan", "deploy_during_freeze"] {
        assert!(audit.iter().any(|entry| entry.action == action), "{action}");
    }
}

#[test]
fn a_build_that_was_stopped_never_runs_as_the_release_that_is_live() {
    let mut sim = with_code("scan-same-commit", &[Rule::SecretScan]);
    scanner(&sim, |_| printed(NOTHING));
    let live = build(&mut sim, "Dockerfile");
    assert_eq!(live.state, DeployState::Succeeded, "{:?}", live.log);
    let image = image_of(&sim, &live);
    let scanned = image_called(&sim, &image);

    // The same commit, built another way.
    scanner(&sim, |_| printed(A_SECRET));
    let stopped = build(&mut sim, "Dockerfile.debug");
    assert!(reason(&stopped).contains("secret in the image"));
    assert_eq!(stopped.source, live.source);
    assert_ne!(image_called(&sim, &image_of(&sim, &stopped)), scanned);

    let more = apps::Cmd::Scale {
        app: "shop".into(),
        process: "web".into(),
        replicas: 2,
    };
    ask(&mut sim, more).unwrap();
    sim.pass(10);
    let containers = sim.mock.labelled(labels::APP, "shop");
    assert_eq!(containers.len(), 2);
    for id in containers {
        let spec = sim.mock.spec(&id).unwrap();
        assert_eq!(spec.image.as_str(), image);
    }
    assert_eq!(image_called(&sim, &image), scanned);
}

#[test]
fn deploying_anyway_runs_the_image_that_was_scanned_and_no_later_build() {
    let mut sim = with_code("scan-later-build", &[Rule::SecretScan]);
    scanner(&sim, |_| printed(A_SECRET));
    let stopped = build(&mut sim, "Dockerfile");
    let image = image_of(&sim, &stopped);
    let scanned = image_called(&sim, &image);
    let anyway = Cmd::Anyway { id: stopped.id };

    // While the same commit is being built another way.
    begin_build(&sim, "Dockerfile.debug");
    let begun = sim.engine.execute(&admin(), anyway.clone().into());
    assert!(begun.is_ok(), "{begun:?}");
    assert_eq!(newest(&sim).state, DeployState::Queued);
    sim.pass(30);
    let passed = newest(&sim);
    assert_eq!(passed.state, DeployState::Succeeded, "{:?}", passed.log);
    assert_eq!(image_of(&sim, &passed), image);
    assert_eq!(image_called(&sim, &image), scanned);

    // After such a build that nobody knows the scan of: it was cancelled.
    begin_build(&sim, "Dockerfile.other");
    let id = newest(&sim).id;
    while newest(&sim).step(StepKind::Scan).unwrap().progress != StepProgress::Running {
        sim.pass(1);
    }
    ask(&mut sim, Cmd::Cancel { id }).unwrap();
    let cancelled = newest(&sim);
    assert_ne!(image_called(&sim, &image_of(&sim, &cancelled)), scanned);
    assert!(scan_of(&sim, &cancelled).is_none());
    ask(&mut sim, anyway).unwrap();
    sim.pass(15);
    let passed = newest(&sim);
    assert_eq!(passed.state, DeployState::Succeeded, "{:?}", passed.log);
    assert_eq!(image_of(&sim, &passed), image);
    assert_eq!(image_called(&sim, &image), scanned);
}

#[test]
fn whoever_approves_is_told_that_nobody_looked_into_the_image() {
    let mut sim = shop(
        "scan-approve-unseen",
        &[Rule::SecretScan, Rule::SecondAdmin],
    );
    scanner(&sim, |_| ExecReply {
        code: 2,
        ..ExecReply::default()
    });
    let stopped = deploy(&mut sim, V1);
    let mut h = sim.harness(Route::Deploy("shop".into(), stopped.id));
    h.press("Deploy anyway");
    assert!(h.sees("which nobody has looked into"), "{}", h.text());
    assert!(!h.sees("Exactly the image that was looked at"));
    h.press_in_dialog("Deploy anyway").wait(5);
    let text = h.text();
    for said in [
        "Waiting for a second admin",
        "It was not scanned: the scanner exited with 2.",
        "Never scanned: the scan for deploy 1 failed, and admin chose to deploy the image all the same",
    ] {
        assert!(text.contains(said), "{said}: {text}");
    }
    assert!(!text.contains("listed below"), "{text}");
    assert!(h.problems().is_empty(), "{:?}", h.problems());
}

#[test]
fn an_image_that_cannot_be_pulled_was_not_stopped_by_its_scan() {
    let mut sim = shop("scan-no-image", &[Rule::SecretScan]);
    sim.mock.refuse_pulls(true);
    let failed = deploy(&mut sim, V1);
    let why = reason(&failed);
    let wanted = format!("The image {V1} could not be pulled: ");
    assert!(why.starts_with(&wanted), "{why}");
    assert!(!said(&failed, SCANS), "{:?}", failed.log);
    let refused = ask(&mut sim, Cmd::Anyway { id: failed.id }).unwrap_err();
    assert!(
        refused.message.contains("was not stopped by the scan"),
        "{}",
        refused.message
    );
}

#[test]
fn a_scan_cut_off_by_a_restart_is_made_again() {
    let mut sim = shop("scan-restart", &[Rule::SecretScan]);
    scanner(&sim, |_| printed(NOTHING));
    // It was scanned, but Havn stops before it takes that in.
    ask(&mut sim, start("shop", V1)).unwrap();
    assert_eq!(scanners(&sim), 1);
    let mut sim = sim.restart(true);
    assert_eq!(scanners(&sim), 0, "the container of before is gone");
    let scanned = scanner(&sim, |_| printed(NOTHING));
    sim.pass(15);
    let passed = newest(&sim);
    assert_eq!(passed.state, DeployState::Succeeded);
    assert_eq!(scanned.images(), [V1]);
    assert_eq!(scanners(&sim), 0);
    assert!(!said(&passed, WAITS), "it is the only one: {passed:?}");
}

#[test]
fn an_image_built_here_is_scanned_once_it_is_built() {
    let mut sim = with_code("scan-built", &[Rule::SecretScan]);
    let answers = Arc::new(AtomicU32::new(0));
    let count = answers.clone();
    let scanned = scanner(&sim, move |_| {
        count.fetch_add(1, Ordering::SeqCst);
        printed(A_SECRET)
    });
    let stopped = build(&mut sim, "Dockerfile");
    assert!(reason(&stopped).contains("secret in the image"));
    let done = |kind| stopped.step(kind).unwrap().progress;
    assert_eq!(done(StepKind::Build), StepProgress::Done);
    let first = image_of(&sim, &stopped);
    assert!(first.starts_with("registry.havn.internal/shop:4f2c1a9e0b7d-1-"));
    assert_eq!(scanned.images(), [first.as_str()]);

    // The same commit builds the same image, which is known, under a name of
    // its own.
    let again = build(&mut sim, "Dockerfile");
    assert!(matches!(again.state, DeployState::Failed { .. }));
    assert_eq!(answers.load(Ordering::SeqCst), 1);
    let image = image_of(&sim, &again);
    assert_ne!(image, first);
    assert_eq!(image_called(&sim, &image), image_called(&sim, &first));

    // Anyway: that very image, and not a new build of the branch.
    let id = again.id;
    ask(&mut sim, Cmd::Anyway { id }).unwrap();
    sim.pass(15);
    let passed = newest(&sim);
    assert_eq!(passed.state, DeployState::Succeeded, "{:?}", passed.log);
    let build = passed.step(StepKind::Build).unwrap();
    assert_eq!(build.progress, StepProgress::Skipped);
    assert_eq!(passed.changes, ["Code: commit 4f2c1a9"]);
    let data = sim.data();
    let live = data.app("shop").unwrap().live_release().unwrap();
    assert_eq!(
        (live.image.as_str(), live.note.as_str()),
        (image.as_str(), "Commit 4f2c1a9")
    );
}

/// The server that built it is this one, whatever it was called then.
#[test]
fn an_image_that_was_built_before_this_server_was_renamed_is_scanned() {
    let mut sim = with_code("scan-renamed", &[Rule::SecretScan]);
    begin_build(&sim, "Dockerfile");
    sim.pass(2);
    let step = newest(&sim).step(StepKind::Scan).unwrap().progress;
    assert_eq!(step, StepProgress::Running);
    sim.engine.save().unwrap();
    let mut sim = sim.restart_as(true, |config| config.node_name = "ams-1".into());
    scanner(&sim, |_| printed(NOTHING));
    sim.pass(20);
    let passed = newest(&sim);
    assert_eq!(passed.state, DeployState::Succeeded, "{:?}", passed.log);
}

#[test]
fn one_image_is_scanned_at_a_time_and_the_other_says_that_it_waits() {
    let mut sim = shop("scan-line", &[Rule::SecretScan]);
    create(&mut sim, "blog");
    let scanned = scanner(&sim, |_| printed(NOTHING));
    for (app, image) in [("shop", V1), ("blog", V2)] {
        (sim.engine)
            .execute(&admin(), start(app, image).into())
            .unwrap();
    }
    sim.pass(1);
    assert_eq!(scanned.images(), [V1]);
    assert!(said(&newest(&sim), WAITS));
    sim.pass(20);
    assert_eq!(scanned.images(), [V1, V2]);
    let data = sim.data();
    assert!((data.deploys.iter()).all(|deploy| deploy.state == DeployState::Succeeded));
    let lines = newest(&sim).log;
    assert_eq!(lines.iter().filter(|line| line.text == WAITS).count(), 1);
}

#[test]
fn a_second_admin_is_asked_once_it_is_known_what_is_in_the_image() {
    let mut sim = shop(
        "scan-approval",
        &[Rule::CriticalFindings, Rule::SecondAdmin],
    );
    scanner(&sim, |_| printed(HOLES));
    let waiting = deploy(&mut sim, V1);
    assert_eq!(waiting.state, DeployState::WaitingForApproval);
    let step = waiting.step(StepKind::Scan).unwrap();
    assert_eq!(step.progress, StepProgress::Done);
    assert!(scan_of(&sim, &waiting).is_some());
}

/// Lets `seconds` pass with time for the work that goes on beside the ticks.
fn pass_beside(sim: &mut Sim, seconds: u64) {
    for _ in 0..seconds {
        sim.pass(1);
        sim.drive(async {
            for _ in 0..50 {
                tokio::task::yield_now().await;
            }
        });
    }
}

/// An installation whose scanner never answers.
fn never_answers(test: &str) -> Sim {
    let sim = Sim::start_with(&fresh_dir(test), |config| {
        config.settle = Settle::Background;
    });
    let mut sim = with_shop(sim, &[Rule::SecretScan]);
    sim.mock.hang_exec("/bin/sh");
    ask(&mut sim, start("shop", V1)).unwrap();
    pass_beside(&mut sim, 5);
    assert_eq!(scanners(&sim), 1);
    sim
}

#[test]
fn a_deploy_that_is_cancelled_takes_its_scanner_with_it() {
    let mut sim = never_answers("scan-cancel");
    ask(&mut sim, Cmd::Cancel { id: 1 }).unwrap();
    pass_beside(&mut sim, 3);
    assert!(matches!(newest(&sim).state, DeployState::Cancelled { .. }));
    assert_eq!(scanners(&sim), 0);
}

#[test]
fn a_scan_without_an_end_is_given_up() {
    let mut sim = never_answers("scan-endless");
    sim.jump(30 * 60);
    pass_beside(&mut sim, 3);
    let stopped = newest(&sim);
    assert_eq!(
        reason(&stopped),
        "The image was not scanned: it was not done within 30 minutes."
    );
    assert!(sim.data().stopped_by_scan(&stopped).is_some());
    assert_eq!(scanners(&sim), 0);
    ask(&mut sim, Cmd::Anyway { id: stopped.id }).unwrap();
    let step = newest(&sim).step(StepKind::Scan).unwrap().detail.clone();
    assert!(step.starts_with("Never scanned: "), "{step}");
}

#[test]
fn a_scanner_that_cannot_be_removed_does_not_hold_up_the_next_deploy() {
    let mut sim = shop("scan-stuck", &[Rule::SecretScan]);
    scanner(&sim, |_| printed(NOTHING));
    ask(&mut sim, start("shop", V1)).unwrap();
    let stuck = sim.mock.labelled("havn.scan", "1").remove(0);
    sim.mock.refuse_removal(&stuck, true);
    sim.pass(15);
    assert_eq!(newest(&sim).state, DeployState::Succeeded);
    assert_eq!(deploy(&mut sim, V2).state, DeployState::Succeeded);
    assert!(scanners(&sim) >= 1);
    sim.mock.refuse_removal(&stuck, false);
    sim.pass(70);
    assert_eq!(scanners(&sim), 0);
}

#[test]
fn an_engine_that_goes_silent_fails_the_deploy_only_when_that_lasts() {
    let mut sim = shop("scan-silent", &[Rule::SecretScan]);
    scanner(&sim, |_| printed(NOTHING));
    sim.mock.go_silent(true);
    ask(&mut sim, start("shop", V1)).unwrap();
    sim.pass(30);
    let waits = newest(&sim);
    assert_eq!(waits.state, DeployState::Running);
    let why = "The container engine does not answer.";
    assert!(said(&waits, why) && !said(&waits, WAITS), "{waits:?}");
    sim.mock.go_silent(false);
    sim.pass(20);
    assert_eq!(newest(&sim).state, DeployState::Succeeded);
}

/// There is no other to go on with.
#[test]
fn a_silence_of_the_only_server_is_waited_for_however_long_it_is() {
    let mut sim = with_code("scan-only-server", &[Rule::SecretScan]);
    scanner(&sim, |_| printed(NOTHING));
    begin_build(&sim, "Dockerfile");
    sim.pass(1);
    sim.mock.go_silent(true);
    sim.pass(90);
    let waits = newest(&sim);
    assert_eq!(waits.state, DeployState::Running, "{:?}", waits.log);
    sim.mock.go_silent(false);
    sim.pass(20);
    assert_eq!(newest(&sim).state, DeployState::Succeeded);

    // A scan that is under way may go on once the engine does.
    let mut sim = never_answers("scan-only-server-hangs");
    sim.mock.go_silent(true);
    pass_beside(&mut sim, 90);
    let scans = newest(&sim);
    assert_eq!(scans.state, DeployState::Running, "{:?}", scans.log);
}

#[test]
fn two_installations_on_one_engine_do_not_share_a_scanner() {
    let mut one = shop("scan-one", &[Rule::SecretScan]);
    scanner(&one, |_| printed(NOTHING));
    deploy(&mut one, V1);
    let mut two = with_shop(one.beside(&fresh_dir("scan-two")), &[Rule::SecretScan]);
    let passed = deploy(&mut two, V2);
    assert_eq!(passed.state, DeployState::Succeeded, "{:?}", passed.log);
    let volumes = two.mock.volumes();
    let own = (volumes.iter()).filter(|name| name.starts_with("havn-scanner"));
    assert_eq!(own.count(), 2, "{volumes:?}");
}

#[test]
fn only_the_newest_releases_and_the_live_one_keep_what_was_found() {
    let mut sim = shop("scan-old", &[Rule::CriticalFindings]);
    scanner(&sim, |image| match image {
        V1 => printed(HOLES),
        _ => printed(&a_hole_with_a_fix()),
    });
    for image in std::iter::once(V1).chain([V2; 23]) {
        deploy(&mut sim, image);
    }
    let data = sim.data();
    let app = data.app("shop").unwrap();
    let listed = |version| {
        let scan = app.release(version).unwrap().scan.as_ref().unwrap();
        let found = scan.result.as_ref().unwrap();
        assert_eq!(found.total(), 2, "how many there were stays");
        found.worst.len()
    };
    assert_eq!((app.live, listed(1)), (Some(1), 2));
    assert_eq!((listed(2), listed(24)), (0, 2));
}

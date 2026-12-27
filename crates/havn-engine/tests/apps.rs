//! What an app runs beside its web process, against the real engine on the
//! mock runtime: the release command, processes in the background, and
//! volumes.
//!
//! The mock plays a one-off container's command by simple rules (`echo`
//! writes, `sleep N` takes N seconds of real time, `exit N` fails), so a
//! test that needs a command to go on uses a sleep far longer than the test
//! and ends it by hand.

#![allow(clippy::unwrap_used)]

mod support;

use std::future::Future;
use std::sync::Arc;

use havn_engine::{Config, Engine, Host, Settle, SystemClock};
use havn_runtime_api::{
    ContainerRuntime, ContainerSpec, ImageRef, LogSource, Mount, MountSource, labels,
};
use havn_runtime_mock::MockRuntime;
use havn_types::ContainerId;
use havn_ui_contract::data::audit::{self, Via};
use havn_ui_contract::data::deploys::{
    Deploy, DeployState, Setup, Source, StepKind, StepProgress, release_command as words,
};
use havn_ui_contract::data::{Command, Outcome, apps, config, deploys, system};
use havn_ui_core::Route;
use havn_ui_core::route::AppTab;
use havn_ui_demo::Harness;
use support::{FakeGit, Sim, Unreadable, admin, fresh_dir};

const LONG: &str = "sleep 100000";
const UNDO: &str = "Havn cannot undo what it changed: check the database.";

fn ask(h: &Harness<Sim>, command: impl Into<Command>) -> Outcome {
    h.world.engine.execute(&admin(), command.into())
}

/// An app called shop with v1 live.
fn shop_live(test: &str) -> Harness<Sim> {
    let mut h = Sim::start(&fresh_dir(test)).harness(Route::Apps);
    let name = "shop".to_owned();
    ask(&h, apps::Cmd::Create { name }).unwrap();
    deploy(&mut h, "shop:1");
    h.wait(12);
    assert_eq!(live(&h), Some(1));
    h
}

/// Starts a deploy of `image` and returns its number.
fn deploy(h: &mut Harness<Sim>, image: &str) -> u32 {
    let start = deploys::Cmd::Start {
        app: "shop".into(),
        source: format!("image {image}"),
        anyway: false,
    };
    let id = ask(h, start).unwrap().deploy.unwrap();
    h.open(Route::Deploy("shop".into(), id)).wait(1);
    id
}

fn limits(process: &str, replicas: u32, cpu_millis: u32, memory_mib: u64) -> config::Cmd {
    config::Cmd::SetProcess {
        app: "shop".into(),
        process: process.into(),
        min: replicas,
        max: replicas,
        cpu_millis,
        memory_mib,
    }
}

fn set_release_command(h: &Harness<Sim>, command: &str) {
    let command = command.to_owned();
    let app = "shop".to_owned();
    ask(h, config::Cmd::SetReleaseCommand { app, command }).unwrap();
}

fn live(h: &Harness<Sim>) -> Option<u32> {
    h.world.data().app("shop").unwrap().live
}

fn shown(h: &Harness<Sim>, id: u32) -> Deploy {
    h.world.data().deploy("shop", id).unwrap().clone()
}

/// The number of the last deploy that was started.
fn newest(h: &Harness<Sim>) -> u32 {
    h.world.data().deploys[0].id
}

fn failure(h: &Harness<Sim>, id: u32) -> String {
    match shown(h, id).state {
        DeployState::Failed { reason } => reason,
        other => panic!("deploy {id} is {other:?}"),
    }
}

/// What the release command step of deploy `id` says.
fn step(h: &Harness<Sim>, id: u32) -> (StepProgress, String) {
    let deploy = shown(h, id);
    let step = deploy.step(StepKind::ReleaseCommand).unwrap();
    (step.progress, step.detail.clone())
}

/// What the release command of deploy `id` wrote: the lines, and whether
/// each went to its error output.
fn output(h: &Harness<Sim>, id: u32) -> Vec<(String, bool)> {
    let log = shown(h, id).log;
    let of_step = log
        .into_iter()
        .filter(|l| l.step == StepKind::ReleaseCommand);
    of_step.map(|line| (line.text, line.is_error)).collect()
}

fn containers_of(h: &Harness<Sim>, release: u32) -> usize {
    let data = h.world.data();
    let of_release = data.cluster.containers.iter();
    of_release.filter(|c| c.release == release).count()
}

/// The container of the release command of deploy `id`, running or not,
/// while the runtime has it.
fn release_command(mock: &MockRuntime, id: u32) -> Option<ContainerId> {
    let found = mock.labelled(labels::ONCE, &format!("shop-release-{id}"));
    assert!(found.len() < 2, "{found:?}");
    found.into_iter().next()
}

/// Whether the runtime has the release command's container of deploy `id`.
fn has_one(h: &Harness<Sim>, id: u32) -> bool {
    release_command(&h.world.mock, id).is_some()
}

// ---- the release command ----

#[test]
fn the_release_command_runs_once_in_the_new_release_before_it_goes_live() {
    let mut h = shop_live("release-runs");
    h.open(Route::App("shop".into(), AppTab::Deploy));
    assert!(
        h.sees("Nothing. No release command is set."),
        "{}",
        h.text()
    );
    h.press("Change the release command")
        .type_into(
            "Command",
            "  echo moved && echo careful >&2 && sleep 100000 ",
        )
        .press("Save")
        .wait(1);
    assert!(
        h.sees(
            "Saved. From the next deploy on, it runs once with each deploy that brings new code"
        ),
        "{}",
        h.text()
    );

    let id = deploy(&mut h, "shop:2");
    h.wait(3);
    let command = "echo moved && echo careful >&2 && sleep 100000";
    assert_eq!(step(&h, id), (StepProgress::Running, command.to_owned()));
    assert_eq!(containers_of(&h, 2), 0, "nothing of the release runs yet");
    let mock = &h.world.mock;
    let container = release_command(mock, id).unwrap();
    let spec = mock.spec(&container).unwrap();
    assert_eq!(spec.image.as_str(), "shop:2", "the new release's image");
    assert_eq!(
        (spec.entrypoint.unwrap(), spec.command.unwrap()),
        (vec!["/bin/sh".into(), "-c".into()], vec![command.into()]),
        "whatever the image would start"
    );
    assert_eq!(spec.env["HAVN_RELEASE"], "2");
    let web = mock.labelled("havn.container", "shop-web-r1-0");
    let web = mock.spec(&web[0]).unwrap();
    assert_eq!(spec.resources, web.resources, "it may use what web may");

    // What it runs may be changed meanwhile, for the next deploy.
    set_release_command(&h, "bin/other");
    mock.crash(&container, 0).unwrap();
    h.wait(15);
    assert_eq!(live(&h), Some(2));
    assert_eq!(
        step(&h, id),
        (StepProgress::Done, "Release command finished".to_owned())
    );
    assert_eq!(
        output(&h, id),
        [
            (words::PREPARING.to_owned(), false),
            (format!("Running the release command: {command}"), false),
            ("moved".to_owned(), false),
            ("careful".to_owned(), true),
        ]
    );
    assert!(!has_one(&h, id), "its container is removed");
}

#[test]
fn what_a_release_command_prints_goes_into_the_log_without_the_app_s_secrets() {
    let mut h = shop_live("release-secrets");
    let set = |name: &str, value: &str, secret| config::Change::Set {
        name: name.into(),
        value: value.into(),
        secret,
    };
    let stage = |h: &Harness<Sim>, changes| {
        let app = "shop".to_owned();
        ask(h, config::Cmd::Stage { app, changes }).unwrap();
    };
    let key = "-----BEGIN KEY-----\nMIIEvQIBADAN\n-----END KEY-----";
    stage(
        &h,
        vec![
            set("API_KEY", "s3cr3t-value", true),
            set("SIGNING_KEY", key, true),
            set("PIN", "12345", true),
            // Part of what Havn says when the command fails.
            set("WORDS", "exited with 3", true),
            set("MODE", "careful", false),
        ],
    );
    let app = "shop".to_owned();
    let seen = h.world.data().config.get("shop").staged_rev;
    ask(&h, config::Cmd::Release { app, seen }).unwrap();
    h.wait(15);
    assert_eq!(live(&h), Some(2));

    set_release_command(&h, LONG);
    let id = deploy(&mut h, "shop:2");
    h.wait(3);
    let mock = &h.world.mock;
    let container = release_command(mock, id).unwrap();
    for line in [
        "GET /pay?key=s3cr3t-value&x=1",
        "MIIEvQIBADAN",
        "careful 12345",
    ] {
        mock.write_log(&container, LogSource::Stdout, line).unwrap();
    }
    mock.crash(&container, 3).unwrap();
    h.wait(5);
    let log: Vec<String> = output(&h, id).into_iter().map(|(text, _)| text).collect();
    assert_eq!(
        log[2..5],
        [
            "GET /pay?key=[hidden]&x=1",
            "[hidden]",
            // What is no secret stays, and what is too short to look for.
            "careful 12345",
        ]
    );
    // Why it failed can quote what was printed.
    let why = format!("The release command failed. It [hidden]. {UNDO}");
    assert_eq!(failure(&h, id), why);
    let entry = h.world.data().audit[0].clone();
    assert_eq!(entry.result, audit::Result::Failed(why));
}

#[test]
fn a_deploy_that_fails_or_is_replaced_is_in_the_audit_log_as_such() {
    let mut h = shop_live("deploy-audit");
    set_release_command(&h, "exit 3");
    let id = deploy(&mut h, "shop:2");
    h.wait(15);
    let entries = |h: &Harness<Sim>, id: u32| {
        let target = format!("shop, deploy {id}");
        let audit = h.world.data().audit.into_iter();
        audit
            .filter(|entry| entry.action == "deploy" && entry.target == target)
            .collect::<Vec<_>>()
    };
    let [entry] = &entries(&h, id)[..] else {
        panic!("one entry for the end")
    };
    assert_eq!(entry.result, audit::Result::Failed(failure(&h, id)));
    assert_eq!((entry.who.as_str(), entry.via), ("Havn", Via::Havn));
    assert_eq!(entry.detail, "Started by admin: image shop:2");
    assert!(
        entries(&h, 1).is_empty(),
        "one that went well has no second"
    );

    // One that waits is called off when a newer one takes its place.
    set_release_command(&h, LONG);
    deploy(&mut h, "shop:3");
    let waits = deploy(&mut h, "shop:4");
    deploy(&mut h, "shop:5");
    assert!(matches!(
        shown(&h, waits).state,
        DeployState::Cancelled { .. }
    ));
    assert_eq!(
        entries(&h, waits)[0].result,
        audit::Result::Failed("It was cancelled by a newer deploy.".into())
    );
}

#[test]
fn only_a_deploy_of_new_code_runs_the_release_command() {
    let mut h = shop_live("release-skipped");
    let first = shown(&h, 1);
    assert_eq!(
        first.step(StepKind::ReleaseCommand).unwrap().detail,
        "No release command is set"
    );
    set_release_command(&h, "echo moved");
    deploy(&mut h, "shop:2");
    h.wait(15);
    assert_eq!(live(&h), Some(2));

    let not_needed = (
        StepProgress::Skipped,
        "Not needed for this deploy".to_owned(),
    );
    let back = apps::Cmd::Rollback {
        app: "shop".into(),
        to: 1,
    };
    ask(&h, back).unwrap();
    assert_eq!(step(&h, newest(&h)), not_needed);
    h.wait(15);
    ask(&h, limits("web", 1, 250, 128)).unwrap();
    assert_eq!(step(&h, newest(&h)), not_needed);
    h.wait(15);
    assert_eq!(live(&h), Some(4));
}

#[test]
fn a_release_command_that_fails_fails_the_deploy_and_nothing_goes_live() {
    let mut h = shop_live("release-fails");
    set_release_command(&h, "echo no such table && exit 3");
    let id = deploy(&mut h, "shop:2");
    h.wait(3);
    let said = format!("The release command failed. It exited with 3. {UNDO}");
    assert_eq!(
        failure(&h, id),
        said,
        "not the command, which can hold a password"
    );
    assert!(output(&h, id).contains(&("no such table".to_owned(), false)));
    assert_eq!((live(&h), containers_of(&h, 2)), (Some(1), 0));
    assert!(!has_one(&h, id));
    assert!(
        h.sees("v1 still serves, against a database the release command may already have changed."),
        "{}",
        h.text()
    );

    // As the engine ends one that needs more memory than it gets.
    set_release_command(&h, LONG);
    let id = deploy(&mut h, "shop:3");
    h.wait(1);
    let container = release_command(&h.world.mock, id).unwrap();
    h.world.mock.crash(&container, 137).unwrap();
    h.wait(3);
    let reason = failure(&h, id);
    assert!(
        reason.contains("137: it was killed for running out of memory"),
        "{reason}"
    );
}

#[test]
fn what_a_release_command_wrote_last_is_in_the_log_however_much_it_wrote() {
    let mut h = shop_live("release-writes");
    set_release_command(&h, LONG);
    let id = deploy(&mut h, "shop:2");
    let container = release_command(&h.world.mock, id).unwrap();
    // Many times what Havn reads in a second, and as long as it otherwise
    // waits for last lines.
    let write = |line: &str| {
        let mock = &h.world.mock;
        mock.write_log(&container, LogSource::Stdout, line).unwrap();
    };
    for row in 0..12_000 {
        write(&format!("row {row}"));
    }
    write("duplicate key in row 12000");
    h.world.mock.crash(&container, 1).unwrap();
    h.wait(20);
    assert!(failure(&h, id).contains("It exited with 1."));
    let written = output(&h, id);
    let last = &written[written.len() - 2].0;
    assert_eq!(last, "duplicate key in row 12000");
    assert!(written.len() <= 2_000, "{}", written.len());
    assert!(!has_one(&h, id));
}

#[test]
fn a_deploy_runs_the_release_command_that_was_set_when_it_began() {
    let git = FakeGit::at("4f2c1a9e0b7d4c3a2f1e0d9c8b7a6f5e4d3c2b1a");
    let sim = Sim::start_with(&fresh_dir("release-changed"), move |config| {
        config.git = Some(git);
    });
    let mut h = sim.harness(Route::Apps);
    let app = || "shop".to_owned();
    ask(&h, apps::Cmd::Create { name: app() }).unwrap();
    let setup = Setup {
        source: Source::Repository,
        repository: "https://github.com/acme/shop".into(),
        ..Setup::new(app())
    };
    let source = setup.source_line();
    ask(&h, deploys::Cmd::Configure { setup }).unwrap();
    let start = |h: &Harness<Sim>, source: &str| {
        let start = deploys::Cmd::Start {
            app: app(),
            source: source.to_owned(),
            anyway: false,
        };
        ask(h, start).unwrap().deploy.unwrap()
    };
    let ran = |h: &Harness<Sim>, id: u32| -> Vec<String> {
        let written = output(h, id).into_iter().map(|(line, _)| line);
        written.filter(|line| line.starts_with("ran ")).collect()
    };

    // While the image is built, one is set, and then changed, and then
    // taken away.
    for (before, during, runs) in [
        ("", "echo ran one", &[][..]),
        ("echo ran one", "echo ran two", &["ran one"]),
        ("echo ran two", "", &["ran two"]),
    ] {
        set_release_command(&h, before);
        let id = start(&h, &source);
        set_release_command(&h, during);
        h.wait(20);
        assert_eq!(
            shown(&h, id).state,
            DeployState::Succeeded,
            "{:?}",
            shown(&h, id).log
        );
        assert_eq!(ran(&h, id), runs, "{before:?}, then {during:?}");
    }

    // While it waits for a second admin.
    let rule = |on| system::Cmd::SetRule {
        rule: system::Rule::SecondAdmin,
        on,
    };
    ask(&h, rule(true)).unwrap();
    set_release_command(&h, "echo ran three");
    let id = start(&h, "image shop:2");
    h.wait(1);
    assert_eq!(shown(&h, id).state, DeployState::WaitingForApproval);
    set_release_command(&h, "echo ran four");
    let mut another = admin();
    another.name = "Tóra".to_owned();
    let approve = deploys::Cmd::Approve { id };
    h.world.engine.execute(&another, approve.into()).unwrap();
    ask(&h, rule(false)).unwrap();
    // One that waits its turn has not begun, so it runs the new one.
    let next = start(&h, "image shop:3");
    assert_eq!(shown(&h, next).state, DeployState::Queued);
    set_release_command(&h, "echo ran five");
    h.wait(40);
    assert_eq!(ran(&h, id), ["ran three"]);
    assert_eq!(ran(&h, next), ["ran five"]);
}

#[test]
fn a_release_command_only_starts_once_its_start_is_on_disk() {
    let mut h = shop_live("release-unsaved");
    let start = |h: &Harness<Sim>, image: &str| {
        let start = deploys::Cmd::Start {
            app: "shop".into(),
            source: format!("image {image}"),
            anyway: false,
        };
        ask(h, start).unwrap().deploy.unwrap()
    };
    set_release_command(&h, "echo moved && sleep 100000");
    let id = start(&h, "shop:2");
    h.world.cannot_save();
    h.wait(10);
    assert!(!has_one(&h, id));
    let waits = (words::NOT_SAVED.to_owned(), false);
    let written = output(&h, id);
    assert_eq!(written.last(), Some(&waits));
    assert_eq!(written.iter().filter(|line| **line == waits).count(), 1);
    h.world.can_save();
    h.wait(3);
    assert!(output(&h, id).contains(&("moved".to_owned(), false)));
    let container = release_command(&h.world.mock, id).unwrap();
    h.world.mock.crash(&container, 0).unwrap();
    h.wait(15);
    assert_eq!(live(&h), Some(2));

    // Called off meanwhile, it never starts, and holds up nothing.
    let id = start(&h, "shop:3");
    h.world.cannot_save();
    h.wait(2);
    let cancel = deploys::Cmd::Cancel { id };
    ask(&h, cancel).unwrap_err();
    assert!(matches!(shown(&h, id).state, DeployState::Cancelled { .. }));
    h.world.can_save();
    h.wait(3);
    assert!(!has_one(&h, id));
    assert!(!shown(&h, id).release_command_ran());

    // It does not wait for ever.
    let id = start(&h, "shop:4");
    h.world.cannot_save();
    h.wait(1_810);
    assert_eq!(
        failure(&h, id),
        "The release command did not start: its container was not ready within 30 minutes."
    );
    h.world.can_save();

    // Havn goes down before it could start it: it does not know that, and
    // starts nothing.
    let id = start(&h, "shop:5");
    h.world.cannot_save();
    h.wait(3);
    h.world.can_save();
    let Harness { world, .. } = h;
    let mut h = world.restart(true).harness(Route::Apps);
    h.wait(5);
    assert!(failure(&h, id).starts_with("Havn does not know how the release command ended"));
    assert_eq!((live(&h), has_one(&h, id)), (Some(2), false));
}

#[test]
fn a_release_command_that_does_not_end_is_stopped() {
    let mut h = shop_live("release-long");
    set_release_command(&h, LONG);
    let id = deploy(&mut h, "shop:2");
    h.wait(1_790);
    assert_eq!(shown(&h, id).state, DeployState::Running);
    h.wait(15);
    assert_eq!(
        failure(&h, id),
        format!(
            "The release command failed. It was stopped after 30 minutes, the longest it may run. {UNDO}"
        )
    );
    assert_eq!((live(&h), has_one(&h, id)), (Some(1), false));
}

#[test]
fn cancelling_a_deploy_stops_its_release_command_and_says_what_it_may_have_done() {
    let mut h = shop_live("release-cancelled");
    set_release_command(&h, LONG);
    let id = deploy(&mut h, "shop:2");
    h.wait(1).press("Cancel the deploy");
    assert!(h.sees("The release command is running."), "{}", h.text());
    h.press("Cancel the deploy").wait(2);
    let state = DeployState::Cancelled { by: "admin".into() };
    assert_eq!(shown(&h, id).state, state);
    assert_eq!((live(&h), has_one(&h, id)), (Some(1), false));
    assert!(
        h.sees(
            "The release command was stopped before it ended; what it had changed stays changed."
        ),
        "{}",
        h.text()
    );
    assert_eq!(
        shown(&h, id).log.last().unwrap().text,
        format!(
            "Cancelled. The release that was live is untouched. The release command had begun. {UNDO}"
        )
    );
}

#[test]
fn a_release_command_that_began_as_its_deploy_was_cancelled_is_said_to_have() {
    let mut h = shop_live("release-just-begun");
    set_release_command(&h, LONG);
    let id = deploy(&mut h, "shop:2");
    assert!(has_one(&h, id), "it runs, and Havn has not seen that yet");
    h.press("Cancel the deploy");
    assert!(
        h.sees("Nothing yet: the release command has not begun."),
        "{}",
        h.text()
    );
    let said = ask(&h, deploys::Cmd::Cancel { id }).unwrap();
    assert_eq!(
        said.note.unwrap(),
        format!("Deploy {id} cancelled. Nothing that was live changed.")
    );
    h.wait(3);
    assert_eq!(
        output(&h, id).last().unwrap(),
        &(
            format!(
                "The release command had just begun when this deploy was called off, and was stopped. {UNDO}"
            ),
            true
        )
    );
    assert!(shown(&h, id).release_command_ran());
    assert!(!has_one(&h, id));
}

#[test]
fn the_next_deploy_waits_for_a_release_command_that_will_not_stop() {
    let mut h = shop_live("release-stuck");
    set_release_command(&h, LONG);
    let first = deploy(&mut h, "shop:2");
    let container = release_command(&h.world.mock, first).unwrap();
    h.world.mock.refuse_removal(&container, true);
    ask(&h, deploys::Cmd::Cancel { id: first }).unwrap();
    h.wait(3);
    set_release_command(&h, "echo moved");
    let next = deploy(&mut h, "shop:3");
    h.wait(10);
    assert!(has_one(&h, first));
    let line = "Waiting for the release command of an earlier deploy to stop on local.";
    assert_eq!(output(&h, next), [(line.to_owned(), false)], "said once");
    assert_eq!(step(&h, next).0, StepProgress::Waiting);

    h.world.mock.refuse_removal(&container, false);
    h.wait(20);
    assert_eq!(live(&h), Some(3));
    assert!(output(&h, next).contains(&("moved".to_owned(), false)));
}

#[test]
fn a_release_command_that_ends_while_the_engine_is_silent_counts_once_it_answers() {
    let mut h = shop_live("release-silent");
    set_release_command(&h, LONG);
    let id = deploy(&mut h, "shop:2");
    h.wait(1);
    let container = release_command(&h.world.mock, id).unwrap();
    h.world.mock.go_silent(true);
    h.wait(5);
    h.world.mock.crash(&container, 0).unwrap();
    h.wait(5);
    assert_eq!(step(&h, id), (StepProgress::Running, LONG.to_owned()));
    h.world.mock.go_silent(false);
    h.wait(20);
    assert_eq!(live(&h), Some(2), "{:?}", shown(&h, id).log);
}

#[test]
fn a_release_that_would_find_no_room_does_not_touch_the_database_first() {
    let mut h = shop_live("release-room");
    set_release_command(&h, "echo moved");
    ask(&h, limits("web", 1, 250, 9 * 1024)).unwrap();
    h.wait(15);
    let id = deploy(&mut h, "shop:2");
    h.wait(2);
    let reason = failure(&h, id);
    assert!(
        reason.starts_with("No server has room for web beside what runs now: local"),
        "{reason}"
    );
    assert_eq!(output(&h, id), [], "it never ran");
    let start = shown(&h, id).step(StepKind::Start).unwrap().clone();
    assert_eq!(
        (start.progress, start.detail.as_str()),
        (
            StepProgress::Failed,
            "Checked before the release command ran: there is no room"
        )
    );
}

#[test]
fn there_has_to_be_room_for_the_whole_release_before_any_of_it_starts() {
    // On a server of 16 GiB, each app beside itself: one with two processes,
    // of which either has room, and one with three replicas, of which two
    // have.
    let two = [
        limits("web", 1, 250, 5 * 1024),
        limits("worker", 1, 250, 5 * 1024),
    ];
    let three = [
        limits("web", 3, 250, 3 * 1024),
        limits("worker", 1, 250, 64),
    ];
    for (test, sizes, reason) in [
        (
            "two",
            two,
            "No server has room for worker beside what runs now and the rest of the release: local has 1 GiB free, 4 GiB short.",
        ),
        (
            "three",
            three,
            "No server has room for replica 3 of web beside what runs now and the rest of the release: local has 960 MiB free, 2.1 GiB short.",
        ),
    ] {
        let dir = fresh_dir(&format!("release-room-{test}"));
        let mut h = Sim::start(&dir).harness(Route::Apps);
        let name = "shop".to_owned();
        ask(&h, apps::Cmd::Create { name }).unwrap();
        ask(&h, add("worker", "bin/worker")).unwrap();
        for limits in sizes {
            ask(&h, limits).unwrap();
        }
        deploy(&mut h, "shop:1");
        h.wait(15);
        assert_eq!(live(&h), Some(1), "{:?}", shown(&h, 1).log);

        for command in ["echo moved", ""] {
            set_release_command(&h, command);
            let id = deploy(&mut h, "shop:2");
            h.wait(2);
            assert_eq!(failure(&h, id), reason);
            assert_eq!(output(&h, id), [], "it never ran");
            let log = shown(&h, id).log;
            assert!(!log.iter().any(|line| line.text.starts_with("Starting ")));
        }
    }
}

#[test]
fn a_restart_of_havn_never_runs_the_release_command_again() {
    let mut h = shop_live("release-restart");
    set_release_command(&h, "echo moved && sleep 100000");
    let id = deploy(&mut h, "shop:2");
    h.wait(2);
    let runs = |h: &Harness<Sim>| {
        let written = output(h, id);
        written.iter().filter(|(text, _)| text == "moved").count()
    };
    assert_eq!((runs(&h), has_one(&h, id)), (1, true));

    // It goes on while Havn is away, and Havn finds it again.
    let Harness { world, .. } = h;
    let mut h = world
        .restart(true)
        .harness(Route::Deploy("shop".into(), id));
    h.wait(3);
    assert_eq!(step(&h, id).0, StepProgress::Running);
    assert_eq!((runs(&h), has_one(&h, id)), (1, true));

    // It ends while Havn is away: its end counts, and the deploy goes on.
    let mock = h.world.mock.clone();
    let container = release_command(&mock, id).unwrap();
    let Harness { world, .. } = h;
    mock.crash(&container, 0).unwrap();
    let mut h = world
        .restart(true)
        .harness(Route::Deploy("shop".into(), id));
    h.wait(15);
    assert_eq!((live(&h), runs(&h), has_one(&h, id)), (Some(2), 1, false));

    // Its container is gone when Havn is back: nobody knows how it ended.
    let id = deploy(&mut h, "shop:3");
    h.wait(2);
    let Harness { world, .. } = h;
    let mut h = world
        .restart(false)
        .harness(Route::Deploy("shop".into(), id));
    h.wait(3);
    let reason = failure(&h, id);
    assert!(
        reason.starts_with("Havn does not know how the release command ended"),
        "{reason}"
    );
    assert_eq!((live(&h), has_one(&h, id)), (Some(2), false));

    // Havn went down between making its container and starting it.
    let id = deploy(&mut h, "shop:4");
    let mock = h.world.mock.clone();
    let container = release_command(&mock, id).unwrap();
    let spec = mock.spec(&container).unwrap();
    on_runtime(mock.remove(&container, true)).unwrap();
    on_runtime(mock.create(&spec)).unwrap();
    let Harness { world, .. } = h;
    let mut h = world.restart(true).harness(Route::Apps);
    h.wait(3);
    assert_eq!(
        failure(&h, id),
        "The release command did not start: Havn restarted before it began."
    );
    assert_eq!((live(&h), has_one(&h, id)), (Some(2), false));
}

#[tokio::test]
async fn a_release_command_called_off_while_its_image_is_pulled_never_starts() {
    let mut config = Config::new("local");
    config.settle = Settle::Background;
    config.host = Host::new(Unreadable);
    let mock = MockRuntime::default();
    let engine = Engine::start(Arc::new(mock.clone()), Arc::new(SystemClock), config)
        .await
        .unwrap();
    let app = "shop".to_owned();
    let commands: [Command; 3] = [
        apps::Cmd::Create { name: app.clone() }.into(),
        config::Cmd::SetReleaseCommand {
            app: app.clone(),
            command: "echo moved".into(),
        }
        .into(),
        deploys::Cmd::Start {
            app,
            source: "image shop:1".into(),
            anyway: false,
        }
        .into(),
    ];
    for command in commands {
        engine.execute(&admin(), command).unwrap();
    }
    let settle = async || {
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
    };
    mock.hold_pulls(true);
    for _ in 0..2 {
        engine.tick().await;
        settle().await;
    }
    let step = |engine: &Engine| {
        let data = engine.view(&admin()).1;
        let deploy = data.deploy("shop", 1).unwrap();
        deploy.step(StepKind::ReleaseCommand).unwrap().progress
    };
    assert_eq!(step(&engine), StepProgress::Running);
    let said = engine
        .execute(&admin(), deploys::Cmd::Cancel { id: 1 }.into())
        .unwrap();
    assert_eq!(
        said.note.as_deref(),
        Some("Deploy 1 cancelled. Nothing that was live changed."),
        "it had not begun"
    );
    engine.tick().await;
    settle().await;

    // The image arrives after all.
    let mut events = {
        use havn_runtime_api::ContainerRuntime;
        mock.events().await.unwrap()
    };
    mock.hold_pulls(false);
    for _ in 0..4 {
        settle().await;
        engine.tick().await;
    }
    assert!(release_command(&mock, 1).is_none());
    let data = engine.view(&admin()).1;
    assert!(!data.deploy("shop", 1).unwrap().release_command_ran());
    let mut happened = Vec::new();
    while let Ok(Some(event)) = tokio::time::timeout(
        std::time::Duration::from_millis(50),
        futures_util::StreamExt::next(&mut events),
    )
    .await
    {
        happened.push(event.unwrap().kind);
    }
    use havn_runtime_api::EventKind;
    assert!(happened.contains(&EventKind::Created), "{happened:?}");
    assert!(!happened.contains(&EventKind::Started), "{happened:?}");
}

// ---- several processes ----

fn add(process: &str, command: &str) -> config::Cmd {
    config::Cmd::AddProcess {
        app: "shop".into(),
        process: process.into(),
        command: command.into(),
    }
}

fn set_command(process: &str, command: &str) -> config::Cmd {
    config::Cmd::SetCommand {
        app: "shop".into(),
        process: process.into(),
        command: command.into(),
    }
}

fn remove(process: &str) -> config::Cmd {
    config::Cmd::RemoveProcess {
        app: "shop".into(),
        process: process.into(),
    }
}

/// Shop's processes and what each runs.
fn processes(h: &Harness<Sim>) -> Vec<(String, String)> {
    let shop = h.world.data().app("shop").unwrap().clone();
    let pair = |p: apps::Process| (p.name, p.command);
    shop.processes.into_iter().map(pair).collect()
}

fn list(processes: &[(&str, &str)]) -> Vec<(String, String)> {
    let own = |(name, command): &(&str, &str)| ((*name).to_owned(), (*command).to_owned());
    processes.iter().map(own).collect()
}

/// Shop's containers, by id, in order.
fn containers(h: &Harness<Sim>) -> Vec<String> {
    let data = h.world.data();
    let mut ids: Vec<String> = data
        .cluster
        .containers
        .iter()
        .map(|c| c.id.clone())
        .collect();
    ids.sort();
    ids
}

/// What the runtime was told to make the container `id` from.
fn spec(h: &Harness<Sim>, id: &str) -> havn_runtime_api::ContainerSpec {
    let found = h.world.mock.labelled("havn.container", id);
    assert_eq!(found.len(), 1, "{id}");
    h.world.mock.spec(&found[0]).unwrap()
}

/// The line a shell runs in the container `id`, if not the image's own.
fn runs(h: &Harness<Sim>, id: &str) -> Option<String> {
    let spec = spec(h, id);
    let shell: Vec<String> = vec!["/bin/sh".into(), "-c".into()];
    assert_eq!(spec.entrypoint.is_some(), spec.command.is_some());
    assert!(spec.entrypoint.is_none_or(|entry| entry == shell));
    spec.command.map(|line| line.join(" "))
}

#[test]
fn a_process_added_on_the_page_runs_beside_web_and_serves_nothing() {
    let mut h = shop_live("process-added");
    h.open(Route::App("shop".into(), AppTab::Runtime))
        .press("Add a process")
        .type_into("Name", "worker")
        .type_into("Runs", " bin/worker --queue mail ")
        .press("Add")
        .wait(1);
    assert!(
        h.sees("Added worker. It starts with deploy 2."),
        "{}",
        h.text()
    );
    assert_eq!(shown(&h, 2).source, "config: process worker added");
    h.wait(15);
    assert_eq!(live(&h), Some(2), "{}", h.text());
    assert_eq!(containers(&h), ["shop-web-r2-0", "shop-worker-r2-0"]);
    assert_eq!(runs(&h, "shop-web-r2-0"), None, "the image's own command");
    assert_eq!(
        runs(&h, "shop-worker-r2-0").as_deref(),
        Some("bin/worker --queue mail")
    );
    let (web, worker) = (spec(&h, "shop-web-r2-0"), spec(&h, "shop-worker-r2-0"));
    assert_eq!((web.web, worker.web), (true, false));
    assert_eq!(web.image, worker.image);
    assert_eq!(worker.env["HAVN_PROCESS"], "worker");
    assert_eq!(worker.labels[labels::PROCESS], "worker");

    // It scales and restarts as web does, and crashes on its own.
    let scale = apps::Cmd::Scale {
        app: "shop".into(),
        process: "worker".into(),
        replicas: 2,
    };
    ask(&h, scale).unwrap();
    h.wait(3);
    assert_eq!(
        containers(&h),
        ["shop-web-r2-0", "shop-worker-r2-0", "shop-worker-r2-1"]
    );
    h.world.crash("shop-worker-r2-0", 1);
    h.wait(10);
    let data = h.world.data();
    let restarts = |id: &str| data.container(id).unwrap().restarts;
    assert_eq!(
        (restarts("shop-worker-r2-0"), restarts("shop-web-r2-0")),
        (1, 0)
    );

    // New code comes with both, and so does a rollback.
    deploy(&mut h, "shop:2");
    h.wait(15);
    let back = apps::Cmd::Rollback {
        app: "shop".into(),
        to: 1,
    };
    ask(&h, back).unwrap();
    h.wait(15);
    assert_eq!(live(&h), Some(4));
    assert_eq!(
        containers(&h),
        ["shop-web-r4-0", "shop-worker-r4-0", "shop-worker-r4-1"],
        "the processes are the ones the app has today"
    );
}

#[test]
fn a_new_process_that_does_not_stay_up_is_taken_away_again() {
    let h = shop_live("process-crashes");
    ask(&h, add("worker", "bin/worker")).unwrap();
    // A restart of Havn meanwhile does not forget what to take back.
    let Harness { world, .. } = h;
    let mut h = world
        .restart(true)
        .harness(Route::App("shop".into(), AppTab::Runtime));
    h.wait(2);
    h.world.crash("shop-worker-r2-0", 127);
    h.wait(4);
    assert!(failure(&h, 2).contains("shop-worker-r2-0 exited with code 127"));
    assert_eq!(processes(&h), list(&[("web", "")]));
    assert_eq!(containers(&h), ["shop-web-r1-0"], "what ran still runs");
    assert!(
        h.sees("The new process worker did not go live. It is taken away again"),
        "{}",
        h.text()
    );
    let again = ask(&h, deploys::Cmd::Retry { id: 2 }).unwrap_err();
    assert_eq!(
        again.message,
        "The processes are back to what they were. Change them again under Scaling and health."
    );
}

#[test]
fn a_changed_command_comes_with_new_containers_and_the_old_ones_keep_theirs() {
    let mut h = shop_live("process-command");
    ask(&h, set_command("web", "bin/server --port 8080")).unwrap();
    h.wait(15);
    assert_eq!(live(&h), Some(2));
    assert_eq!(
        runs(&h, "shop-web-r2-0").as_deref(),
        Some("bin/server --port 8080")
    );
    let again = ask(&h, set_command("web", " bin/server --port 8080 ")).unwrap();
    assert_eq!(again.note.as_deref(), Some("Nothing changed."));

    // While the next one is on its way, the containers of the release that
    // serves are gone: they come back with the command they had.
    let rule = system::Cmd::SetRule {
        rule: system::Rule::SecondAdmin,
        on: true,
    };
    ask(&h, rule).unwrap();
    ask(&h, set_command("web", "")).unwrap();
    let Harness { world, .. } = h;
    let mut h = world.restart(false).harness(Route::Apps);
    h.wait(3);
    assert_eq!(
        runs(&h, "shop-web-r2-0").as_deref(),
        Some("bin/server --port 8080")
    );
    ask(&h, deploys::Cmd::Cancel { id: 3 }).unwrap();
    assert_eq!(processes(&h), list(&[("web", "bin/server --port 8080")]));
}

#[test]
fn a_removed_process_stops_once_the_release_without_it_is_live() {
    let mut h = shop_live("process-removed");
    ask(&h, add("worker", "bin/worker")).unwrap();
    let busy = ask(&h, remove("worker")).unwrap_err();
    assert_eq!(
        busy.message,
        "A deploy of shop is running. Change its processes once it is done."
    );
    h.wait(15);
    h.open(Route::App("shop".into(), AppTab::Runtime))
        .press_in("worker", "Remove");
    assert!(h.sees("Remove worker from shop?"), "{}", h.text());
    h.press("Remove the process").wait(1);
    assert_eq!(processes(&h), list(&[("web", "")]));
    assert!(containers(&h).contains(&"shop-worker-r2-0".to_owned()));
    h.wait(15);
    assert_eq!(live(&h), Some(3));
    assert_eq!(containers(&h), ["shop-web-r3-0"]);
    assert_eq!(h.world.runtime_containers(), 1);

    let web = ask(&h, remove("web")).unwrap_err();
    assert_eq!(
        web.message,
        "web serves the web requests of shop, so it stays. To run nothing, stop the app."
    );
}

#[test]
fn processes_can_be_set_before_the_first_deploy_and_while_the_app_is_stopped() {
    let mut h = Sim::start(&fresh_dir("process-early")).harness(Route::Apps);
    let name = "shop".to_owned();
    ask(&h, apps::Cmd::Create { name }).unwrap();
    let said = ask(&h, add("worker", "bin/worker")).unwrap();
    assert_eq!(
        said.note.as_deref(),
        Some("Added worker. shop is not running, so it starts when shop does.")
    );
    assert!(h.world.data().deploys.is_empty());
    deploy(&mut h, "shop:1");
    h.wait(12);
    assert_eq!(
        processes(&h),
        list(&[("web", ""), ("worker", "bin/worker")])
    );
    assert_eq!(containers(&h), ["shop-web-r1-0", "shop-worker-r1-0"]);

    ask(&h, apps::Cmd::Stop { app: "shop".into() }).unwrap();
    h.wait(3);
    ask(&h, set_command("worker", "bin/other")).unwrap();
    ask(&h, set_command("web", "bin/server")).unwrap();
    assert_eq!(h.world.data().deploys.len(), 1, "nothing to deploy");
    ask(&h, apps::Cmd::Start { app: "shop".into() }).unwrap();
    h.wait(3);
    assert_eq!(runs(&h, "shop-web-r1-0").as_deref(), Some("bin/server"));
    assert_eq!(runs(&h, "shop-worker-r1-0").as_deref(), Some("bin/other"));
}

#[test]
fn a_state_of_an_earlier_havn_runs_the_image_s_own_command() {
    let h = shop_live("process-old-state");
    let Harness { world, .. } = h;
    let world = world.restart_with(|world| {
        let shop = &mut world["data"]["apps"][0];
        shop["processes"][0]["command"] = "(the image's own command)".into();
        let container = &mut world["data"]["cluster"]["containers"][0];
        container.as_object_mut().unwrap().remove("command");
    });
    let mut h = world.harness(Route::Apps);
    assert_eq!(processes(&h), list(&[("web", "")]));
    deploy(&mut h, "shop:2");
    h.wait(15);
    assert_eq!(live(&h), Some(2));
    assert_eq!(runs(&h, "shop-web-r2-0"), None);
}

#[test]
fn an_app_of_an_earlier_havn_without_a_process_has_web() {
    let h = Sim::start(&fresh_dir("process-none")).harness(Route::Apps);
    let name = "shop".to_owned();
    ask(&h, apps::Cmd::Create { name }).unwrap();
    let Harness { world, .. } = h;
    let world = world.restart_with(|world| {
        world["data"]["apps"][0]["processes"] = serde_json::json!([]);
    });
    let mut h = world.harness(Route::Apps);
    ask(&h, add("worker", "bin/worker")).unwrap();
    deploy(&mut h, "shop:1");
    h.wait(12);
    assert_eq!(containers(&h), ["shop-web-r1-0", "shop-worker-r1-0"]);
    assert!(spec(&h, "shop-web-r1-0").web);
}

// ---- volumes ----

fn add_volume(process: &str, mount: &str, size_gib: u32) -> config::Cmd {
    config::Cmd::AddVolume {
        app: "shop".into(),
        process: process.into(),
        mount: mount.into(),
        size_gib,
    }
}

fn remove_volume(name: &str) -> config::Cmd {
    config::Cmd::RemoveVolume {
        app: "shop".into(),
        name: name.into(),
    }
}

fn restart(h: &mut Harness<Sim>, process: &str) {
    let restart = apps::Cmd::Restart {
        app: "shop".into(),
        process: process.into(),
    };
    ask(h, restart).unwrap();
    h.wait(4);
}

/// The volumes container `id` really mounts, and where.
fn mounts(h: &Harness<Sim>, id: &str) -> Vec<(String, String)> {
    let mounts = spec(h, id).mounts.into_iter();
    mounts
        .map(|mount| match mount.source {
            MountSource::Volume(name) => (name, mount.target),
            MountSource::HostPath(path) => panic!("{id} mounts {path} of the host"),
        })
        .collect()
}

/// Shop, live, whose web has a volume at /data, and the volume's name.
fn shop_with_volume(test: &str) -> (Harness<Sim>, String) {
    let mut h = shop_live(test);
    ask(&h, add_volume("web", "/data", 1)).unwrap();
    restart(&mut h, "web");
    let volume = volume_of(&h, "web");
    (h, volume)
}

/// The name of the one volume `process` has.
fn volume_of(h: &Harness<Sim>, process: &str) -> String {
    let config = h.world.data().config.get("shop");
    let [volume] = config.volumes_of(process).collect::<Vec<_>>()[..] else {
        panic!("{:?}", config.volumes);
    };
    volume.name.clone()
}

/// What `volume` is called in the container engine.
fn in_engine(volume: &str) -> String {
    format!("havn-vol-{volume}")
}

fn unused_volumes(h: &Harness<Sim>) -> Vec<String> {
    let data = h.world.data();
    let volumes = data.nodes.detail("local").unwrap().volumes.iter();
    volumes.map(|volume| volume.name.clone()).collect()
}

/// A container that is not Havn's mounts `volume`.
fn mounted_by_a_person(h: &Harness<Sim>, volume: &str) -> ContainerId {
    let mut spec = ContainerSpec::new("psql", ImageRef::parse("shop:1").unwrap());
    spec.mounts.push(Mount {
        source: MountSource::Volume(volume.to_owned()),
        target: "/look".to_owned(),
        read_only: true,
    });
    on_runtime(h.world.mock.create(&spec)).unwrap()
}

fn on_runtime<T>(call: impl Future<Output = T>) -> T {
    let mut tokio = tokio::runtime::Builder::new_current_thread();
    tokio.build().unwrap().block_on(call)
}

#[test]
fn a_volume_is_there_from_the_next_restart_and_outlives_every_container() {
    let mut h = shop_live("volume-added");
    h.open(Route::App("shop".into(), AppTab::Runtime))
        .press("Add a volume")
        .type_into("Appears at", "/data/")
        .type_into("Size in GiB", "1")
        .press("Add volume")
        .wait(1);
    let volume = volume_of(&h, "web");
    assert!(volume.starts_with("shop-data-"), "{volume}");
    let data = vec![(in_engine(&volume), "/data".to_owned())];
    assert!(mounts(&h, "shop-web-r1-0").is_empty(), "it runs as it was");
    for says in [
        "web does not see all of its volumes yet. It does from its next restart.",
        "not measured yet, of 1 GiB",
        "nothing stops it from growing past that, and Havn sends no alert.",
        "the new container and the old one have the same volume open",
    ] {
        assert!(h.sees(says), "{says}: {}", h.text());
    }

    let before = h.world.mock.labelled("havn.container", "shop-web-r1-0");
    restart(&mut h, "web");
    let after = h.world.mock.labelled("havn.container", "shop-web-r1-0");
    assert_ne!(before, after, "a new container under the same name");
    assert_eq!(mounts(&h, "shop-web-r1-0"), data);
    assert!(!h.sees("does not see all of its volumes"), "{}", h.text());
    restart(&mut h, "web");
    let same = h.world.mock.labelled("havn.container", "shop-web-r1-0");
    assert_eq!(after, same, "nothing changed, so it is started again");

    // Beside each other while the traffic moves, and after a rollback.
    deploy(&mut h, "shop:2");
    h.wait(15);
    assert_eq!(live(&h), Some(2));
    assert_eq!(mounts(&h, "shop-web-r2-0"), data);
    let app = || "shop".to_owned();
    ask(&h, apps::Cmd::Rollback { app: app(), to: 1 }).unwrap();
    h.wait(15);
    assert_eq!(mounts(&h, "shop-web-r3-0"), data);

    // Stopped, it is in no container, and still nobody's to clean up.
    ask(&h, apps::Cmd::Stop { app: app() }).unwrap();
    h.wait(70);
    assert_eq!(h.world.runtime_containers(), 0);
    assert_eq!(h.world.mock.volumes(), [in_engine(&volume)]);
    assert!(unused_volumes(&h).is_empty(), "{:?}", unused_volumes(&h));
    let used = h.world.data().config.get("shop").volumes[0].used;
    assert!(used.is_some(), "the engine said how large it is");
    let Harness { world, .. } = h;
    let mut h = world.restart(true).harness(Route::Apps);
    ask(&h, apps::Cmd::Start { app: app() }).unwrap();
    h.wait(3);
    assert_eq!(mounts(&h, "shop-web-r3-0"), data);
}

#[test]
fn a_crashed_container_comes_back_with_the_volumes_its_process_has() {
    let mut h = shop_live("volume-crash");
    ask(&h, add_volume("web", "/data", 1)).unwrap();
    h.world.crash("shop-web-r1-0", 1);
    h.wait(10);
    assert_eq!(mounts(&h, "shop-web-r1-0").len(), 1);
    let data = h.world.data();
    let web = data.container("shop-web-r1-0").unwrap();
    assert_eq!((web.restarts, web.volumes.len()), (1, 1));
}

#[test]
fn a_volume_is_of_one_process_and_one_off_containers_do_not_have_it() {
    let (mut h, _) = shop_with_volume("volume-one-process");
    ask(&h, add("worker", "bin/worker")).unwrap();
    h.wait(15);
    assert_eq!(mounts(&h, "shop-web-r2-0").len(), 1);
    assert!(mounts(&h, "shop-worker-r2-0").is_empty());

    ask(&h, add_volume("worker", "/data", 1)).unwrap();
    set_release_command(&h, LONG);
    let id = deploy(&mut h, "shop:2");
    h.wait(3);
    let once = release_command(&h.world.mock, id).unwrap();
    assert!(h.world.mock.spec(&once).unwrap().mounts.is_empty());
    h.world.mock.crash(&once, 0).unwrap();
    h.wait(15);
    let own = vec![(in_engine(&volume_of(&h, "worker")), "/data".to_owned())];
    assert_eq!(mounts(&h, "shop-worker-r3-0"), own);

    let kept = ask(&h, remove("worker")).unwrap_err();
    assert!(
        kept.message.contains("Delete the volume first"),
        "{}",
        kept.message
    );
}

#[test]
fn a_deleted_volume_goes_once_no_container_has_it_open() {
    let (mut h, first) = shop_with_volume("volume-deleted");
    h.open(Route::App("shop".into(), AppTab::Runtime))
        .press_in(&first, "Delete");
    let asks = format!("Delete the volume {first}?");
    assert!(h.sees(&asks), "{}", h.text());
    h.press("Delete the volume and its data").wait(3);
    assert!(
        h.sees(&format!(
            "{first} goes with what is on it once no container has it open."
        )),
        "{}",
        h.text()
    );
    assert_eq!(h.world.mock.volumes(), [in_engine(&first)]);
    // A new one in its place is another one.
    ask(&h, add_volume("web", "/data", 1)).unwrap();
    let second = volume_of(&h, "web");
    assert_ne!(first, second);

    let Harness { world, .. } = h;
    let mut h = world.restart(true).harness(Route::Node("local".into()));
    h.wait(2);
    assert_eq!(h.world.mock.volumes(), [in_engine(&first)]);
    restart(&mut h, "web");
    h.wait(2);
    assert_eq!(h.world.mock.volumes(), [in_engine(&second)]);
    assert!(h.world.data().config.deleted_volumes.is_empty());
    assert!(
        h.sees(&format!("admin deleted the volume {}", in_engine(&first))),
        "{}",
        h.text()
    );
    let gone = ask(&h, remove_volume(&first)).unwrap_err();
    assert_eq!(gone.message, format!("shop has no volume called {first}."));
}

#[test]
fn a_restored_state_never_deletes_a_volume_made_since() {
    let (mut h, first) = shop_with_volume("volume-restored");
    ask(&h, remove_volume(&first)).unwrap();
    // The backup knows of the volume it still has to delete.
    let backup = std::fs::read(h.world.dir.join("state.json")).unwrap();
    restart(&mut h, "web");
    h.wait(2);
    assert!(h.world.mock.volumes().is_empty());
    ask(&h, add_volume("web", "/data", 1)).unwrap();
    restart(&mut h, "web");
    let since = [in_engine(&volume_of(&h, "web"))];
    assert_eq!(h.world.mock.volumes(), since);

    let Harness { world, .. } = h;
    let mut backup: serde_json::Value = serde_json::from_slice(&backup).unwrap();
    let world = world.restart_with(|world| *world = backup["world"].take());
    let mut h = world.harness(Route::Apps);
    let deleted = &h.world.data().config.deleted_volumes;
    assert_eq!(deleted[0].volume.name, first);
    // Nothing has the new one open either.
    restart(&mut h, "web");
    assert!(mounts(&h, "shop-web-r1-0").is_empty());
    h.wait(70);
    assert_eq!(h.world.mock.volumes(), since);
}

#[test]
fn a_volume_the_engine_keeps_is_said_and_tried_again() {
    let (mut h, volume) = shop_with_volume("volume-kept");
    let theirs = mounted_by_a_person(&h, &in_engine(&volume));
    ask(&h, remove_volume(&volume)).unwrap();
    restart(&mut h, "web");
    let says = format!(
        "{volume} is deleted, and what is on it is still there: a container uses it, so it was kept."
    );
    h.open(Route::App("shop".into(), AppTab::Runtime));
    assert!(h.sees(&says), "{}", h.text());
    h.open(Route::Node("local".into()));
    assert!(h.sees(&format!("Volume of shop: {says}")), "{}", h.text());
    h.wait(65);
    assert!(unused_volumes(&h).is_empty(), "nothing to delete twice");
    let told = format!("admin could not delete the volume {}", in_engine(&volume));
    assert_eq!(h.text().matches(&told).count(), 1, "{}", h.text());

    on_runtime(h.world.mock.remove(&theirs, true)).unwrap();
    h.wait(35);
    assert!(h.world.mock.volumes().is_empty());
    assert!(!h.sees(&says), "{}", h.text());
}

#[test]
fn deleting_an_app_deletes_its_volumes_and_says_so_first() {
    let (mut h, _) = shop_with_volume("volume-app-deleted");
    h.open(Route::App("shop".into(), AppTab::Runtime))
        .press("Delete shop");
    assert!(
        h.sees("and its volumes with the data on them"),
        "{}",
        h.text()
    );
    // An app of the same name at once has nothing of the old one.
    let name = || "shop".to_owned();
    ask(&h, apps::Cmd::Delete { app: name() }).unwrap();
    ask(&h, apps::Cmd::Create { name: name() }).unwrap();
    assert!(h.world.data().config.get("shop").volumes.is_empty());
    let Harness { world, .. } = h;
    let mut h = world.restart(true).harness(Route::Apps);
    h.wait(4);
    assert_eq!(h.world.runtime_containers(), 0);
    assert!(h.world.mock.volumes().is_empty());
}

#[test]
fn what_no_volume_can_be_is_refused_and_nothing_is_kept() {
    let mut h = shop_live("volume-refused");
    let why = |h: &Harness<Sim>, command| ask(h, command).unwrap_err().message;
    for (command, says) in [
        (
            add_volume("web", "data", 1),
            "A full path, starting with /.",
        ),
        (add_volume("web", "/data", 0), "Between 1 and 1000 GiB."),
        (add_volume("cron", "/data", 1), "cron"),
    ] {
        let message = why(&h, command);
        assert!(message.contains(says), "{message}");
    }
    ask(&h, add_volume("web", "/data", 1)).unwrap();
    assert_eq!(
        why(&h, add_volume("web", "/data/", 1)),
        "web already has a volume at /data."
    );
    deploy(&mut h, "shop:2");
    assert_eq!(
        why(&h, add_volume("web", "/more", 1)),
        "A deploy of shop is running. Add the volume once it is done."
    );
    h.wait(15);
    ask(&h, apps::Cmd::Stop { app: "shop".into() }).unwrap();
    h.wait(3);
    ask(&h, add_volume("web", "/more", 1)).unwrap();
    ask(&h, add("worker", "bin/worker")).unwrap();
    assert_eq!(
        why(&h, add_volume("worker", "/data", 1)),
        "worker is not running anywhere. A volume is made on the server the process runs on: start the app first."
    );
    assert_eq!(h.world.data().config.get("shop").volumes.len(), 2);
}

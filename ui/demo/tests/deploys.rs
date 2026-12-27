//! Deploying: setting up where the code comes from, starting a deploy,
//! watching it run, and everything that can happen to it on the way.

#![allow(clippy::unwrap_used)]

#[path = "deploys/stop_first.rs"]
mod stop_first;

use havn_ui_core::Route;
use havn_ui_core::data::apps::ReleaseState;
use havn_ui_core::data::deploys::{Cmd, DeployState, Setup, Source, StepKind, StepProgress};
use havn_ui_core::data::{Backend, Command, Event, apps, audit};
use havn_ui_core::route::AppTab;
use havn_ui_demo::{Harness, Plan, Scenario, World};

fn setup_of(app: &str) -> Route {
    Route::App(app.into(), AppTab::Deploy)
}

fn problems(h: &Harness) -> String {
    h.problems()
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Starts a deploy of shop from its deploy page and lands on its run.
fn shop_deploying(plan: Plan) -> Harness {
    let mut h = Harness::at(setup_of("shop"));
    h.happen(Scenario::NextDeploy(plan));
    h.press("Deploy now").wait(1);
    assert_eq!(h.ui.route, Route::Deploy("shop".into(), 42), "{}", h.text());
    h.sent();
    h
}

fn step(h: &Harness, id: u32, kind: StepKind) -> StepProgress {
    h.world
        .data
        .deploys
        .iter()
        .find(|d| d.id == id)
        .unwrap()
        .step(kind)
        .unwrap()
        .progress
}

// ---- starting and watching ----

#[test]
fn the_answer_to_a_deploy_says_which_one_it_is() {
    let mut world = World::seeded();
    let before = world.data.app("shop").unwrap().releases[1].version;
    let mut ask = |command: Command| {
        world.submit(1, command);
        let mut events = world.advance(1_000).into_iter();
        let outcome = events.find_map(|event| match event {
            Event::Done { outcome, .. } => Some(outcome),
            _ => None,
        });
        outcome.unwrap().unwrap().deploy
    };
    let app = || "shop".to_owned();
    let start = Cmd::Start {
        app: app(),
        source: "git main 9f1c2ab".into(),
        anyway: false,
    };
    assert_eq!(ask(start.into()), Some(42));
    assert_eq!(ask(Cmd::Cancel { id: 42 }.into()), None);
    assert_eq!(ask(Cmd::Retry { id: 42 }.into()), Some(43));
    assert_eq!(ask(Cmd::Cancel { id: 43 }.into()), None);
    let (app, to) = (app(), before);
    let back = apps::Cmd::Rollback { app, to };
    assert_eq!(ask(back.into()), Some(44));
}

#[test]
fn deploy_now_opens_the_run_and_the_release_goes_live() {
    let mut h = Harness::at(setup_of("shop"));
    h.press("Deploy now");
    assert_eq!(
        h.sent(),
        vec![Command::Deploys(Cmd::Start {
            app: "shop".into(),
            source: "git https://github.com/acme/shop main".into(),
            anyway: false,
        })]
    );
    h.wait(1);
    assert_eq!(h.ui.route, Route::Deploy("shop".into(), 42));
    assert!(h.sees("Running: build the image"), "{}", h.text());
    assert!(h.sees("v31 remains the current release until the new release is healthy"));
    assert!(problems(&h).is_empty(), "{}", problems(&h));

    h.wait(18);
    assert!(
        h.sees("Running: wait for them to be healthy") || h.sees("Running: move traffic over"),
        "{}",
        h.text()
    );
    h.wait(25);
    assert!(h.sees("v32 is live"), "{}", h.text());
    assert!(h.sees("100% go to v32, 0% to v31"));
    assert_eq!(h.world.data.app("shop").unwrap().live, Some(32));
    assert!(h.world.data.cluster.of_app("shop").all(|c| c.release == 32));
    assert!(
        h.button("Cancel the deploy").is_none(),
        "a finished deploy cannot be cancelled"
    );
    assert!(problems(&h).is_empty(), "{}", problems(&h));
}

#[test]
fn a_failed_build_touches_nothing_and_can_be_run_again() {
    let mut h = shop_deploying(Plan::BuildFails);
    h.wait(12);
    let text = h.text();
    assert!(
        text.contains("It failed.") && text.contains("The build failed"),
        "{text}"
    );
    assert!(text.contains("The deployment left v31 in place"));
    assert_eq!(step(&h, 42, StepKind::Build), StepProgress::Failed);
    assert_eq!(step(&h, 42, StepKind::Start), StepProgress::Skipped);
    assert_eq!(h.world.data.app("shop").unwrap().live, Some(31));
    assert_eq!(
        h.world.data.app("shop").unwrap().release(32).unwrap().state,
        ReleaseState::Failed
    );
    let entry = &h.world.data.audit[0];
    assert_eq!(
        (entry.who.as_str(), entry.action.as_str()),
        ("Havn", "deploy")
    );
    assert_eq!(entry.target, "shop, deploy 42");
    assert!(
        matches!(entry.result, audit::Result::Failed(_)),
        "{entry:?}"
    );

    h.press("Run again").wait(1);
    assert_eq!(
        h.ui.route,
        Route::Deploy("shop".into(), 43),
        "running again opens the new run"
    );
    h.wait(40);
    assert!(h.sees("v33 is live"), "{}", h.text());
}

#[test]
fn running_a_deploy_again_says_that_it_waits_for_a_second_admin() {
    let mut h = shop_deploying(Plan::NeedsApproval);
    h.wait(1).press("Cancel the deploy");
    if h.button("Cancel the deploy").is_some() {
        h.press_in_dialog("Cancel the deploy");
    }
    h.wait(1);
    h.happen(Scenario::NextDeploy(Plan::NeedsApproval));
    h.press("Run again").wait(1);
    assert!(h.sees("second admin"), "{}", h.text());
}

#[test]
fn the_release_command_is_set_on_the_deploy_page() {
    let mut h = Harness::at(setup_of("shop"));
    assert!(h.sees("bin/migrate"), "{}", h.text());
    h.press("Change the release command");
    assert!(!h.button("Save").unwrap().is_enabled(), "nothing changed");
    h.type_into("Command", &"x".repeat(501));
    assert!(!h.button("Save").unwrap().is_enabled(), "too long");
    h.type_into("Command", " bin/other --all ")
        .press("Save")
        .wait(1);
    assert_eq!(
        h.world.data.config.get("shop").release_command,
        "bin/other --all"
    );
    assert!(h.button("Save").is_none(), "the form is closed");

    h.press("Deploy now").wait(12);
    assert!(
        h.sees("Running the release command: bin/other --all"),
        "{}",
        h.text()
    );
    h.wait(30);
    assert_eq!(h.world.data.app("shop").unwrap().live, Some(32));

    // Taken away, the step says so.
    h.open(setup_of("shop"))
        .press("Change the release command")
        .type_into("Command", "")
        .press("Save")
        .wait(1);
    assert!(
        h.sees("Nothing. No release command is set."),
        "{}",
        h.text()
    );
    h.press("Deploy now").wait(1);
    assert!(h.sees("No release command is set"), "{}", h.text());
    assert_eq!(
        step(&h, 43, StepKind::ReleaseCommand),
        StepProgress::Skipped
    );
    assert!(problems(&h).is_empty(), "{}", problems(&h));
}

#[test]
fn a_failed_release_command_says_havn_cannot_undo_it() {
    let mut h = shop_deploying(Plan::ReleaseCommandFails);
    h.wait(15);
    let text = h.text();
    assert!(
        text.contains("Havn cannot undo what it changed: check the database"),
        "{text}"
    );
    assert!(text.contains(
        "v31 still serves, against a database the release command may already have changed"
    ));
    assert_eq!(
        h.world
            .data
            .cluster
            .of_app("shop")
            .filter(|c| c.release == 32)
            .count(),
        0,
        "nothing new was started"
    );
}

#[test]
fn a_failed_health_check_stops_the_new_containers_and_leaves_the_old() {
    let mut h = shop_deploying(Plan::HealthCheckFails);
    h.wait(17);
    assert_eq!(
        h.world
            .data
            .cluster
            .of_app("shop")
            .filter(|c| c.release == 32)
            .count(),
        3,
        "started beside the old ones"
    );
    h.wait(10);
    let text = h.text();
    assert!(text.contains("did not become healthy"), "{text}");
    // The release command ran before the check failed, and stays run.
    assert!(text.contains(
        "v31 still serves, against a database the release command may already have changed"
    ));
    assert!(text.contains("None moved: v31 answered throughout"));
    h.wait(5);
    assert!(h.world.data.cluster.of_app("shop").all(|c| c.release == 31));
    assert_eq!(h.world.data.cluster.of_app("shop").count(), 3);
}

// ---- the scan of the image ----

#[test]
fn what_the_scan_found_is_shown_with_the_deploy() {
    let mut h = shop_deploying(Plan::Succeeds);
    assert!(!h.sees("Scan of the image"), "it is not scanned yet");
    h.wait(9);
    assert!(h.sees("Running: scan the image"), "{}", h.text());
    assert!(h.sees("Scanning every layer of the image"));
    h.wait(2);
    let text = h.text();
    assert!(text.contains("Scan of the image"), "{text}");
    let summary = "No secrets of a known kind. Known holes: 1 critical, 1 high, 1 medium, 1 low.";
    assert!(text.contains(summary), "{text}");
    assert!(text.contains("CVE-2023-45853") && text.contains("No fix yet"));
    h.wait(30);
    assert!(h.sees("v32 is live"), "{}", h.text());
    assert!(problems(&h).is_empty(), "{}", problems(&h));
}

#[test]
fn an_image_that_was_just_scanned_is_not_said_to_be_scanned_again() {
    let mut h = Harness::at(Route::app("shop"));
    let start = Cmd::Start {
        app: "shop".into(),
        source: "image ghcr.io/acme/shop:7".into(),
        anyway: false,
    };
    let scans = "Scanning every layer of the image";
    for (id, scanned) in [(42, true), (43, false)] {
        h.world.submit(9_000, start.clone().into());
        h.wait(45).open(Route::Deploy("shop".into(), id));
        assert_eq!(h.sees(scans), scanned, "{}", h.text());
        assert_eq!(h.sees("It is not scanned again."), !scanned);
    }
}

#[test]
fn an_image_with_a_secret_is_stopped_and_can_be_deployed_anyway() {
    let mut h = shop_deploying(Plan::SecretInImage);
    h.wait(12);
    let text = h.text();
    assert!(
        text.contains("There is a secret in the image: AWS Access Key ID in /app/.env.production"),
        "{text}"
    );
    assert!(text.contains("The deployment left v31 in place"), "{text}");
    assert_eq!(step(&h, 42, StepKind::Scan), StepProgress::Failed);
    assert_eq!(
        step(&h, 42, StepKind::ReleaseCommand),
        StepProgress::Skipped
    );

    h.press("Deploy anyway");
    assert!(h.sent().is_empty(), "it asks first");
    let text = h.text();
    assert!(
        text.contains("Deploy the image of deploy 42 anyway?"),
        "{text}"
    );
    assert!(text.contains("It is not built again."), "{text}");
    assert!(text.contains("The audit log records that you deployed it anyway"));
    h.press("Leave it");
    assert!(h.frame().page.dialog.is_none() && h.sent().is_empty());

    h.press("Deploy anyway").press_in_dialog("Deploy anyway");
    assert_eq!(h.sent(), vec![Command::Deploys(Cmd::Anyway { id: 42 })]);
    h.wait(1);
    assert_eq!(h.ui.route, Route::Deploy("shop".into(), 43));
    assert_eq!(step(&h, 43, StepKind::Build), StepProgress::Skipped);
    assert_eq!(step(&h, 43, StepKind::Scan), StepProgress::Skipped);
    assert!(
        h.sees("Tóra S. chose to deploy the image that stopped deploy 42"),
        "{}",
        h.text()
    );
    h.wait(30);
    let shop = h.world.data.app("shop").unwrap();
    assert_eq!(shop.live, Some(33));
    assert_eq!(
        shop.release(33).unwrap().image,
        shop.release(32).unwrap().image
    );
    let audit = &h.world.data.audit;
    assert!(
        audit
            .iter()
            .any(|entry| entry.action == "deploy_despite_scan")
    );
    assert!(h.button("Deploy anyway").is_none(), "it went through");
    assert!(problems(&h).is_empty(), "{}", problems(&h));
}

#[test]
fn an_older_image_says_that_it_is_older_before_it_is_deployed_anyway() {
    let mut h = shop_deploying(Plan::CriticalHole);
    h.wait(12);
    assert!(
        h.sees("CVE-2023-38545 in curl 8.3.0, fixed in 8.4.0"),
        "{}",
        h.text()
    );
    h.press("Run again").wait(45);
    assert!(h.sees("v33 is live"), "{}", h.text());
    h.open(Route::Deploy("shop".into(), 42))
        .press("Deploy anyway");
    assert!(h.sees("v33 went live since."), "{}", h.text());
}

#[test]
fn an_image_that_cannot_be_scanned_is_stopped_and_says_why() {
    let mut h = shop_deploying(Plan::ScanFails);
    h.wait(12);
    assert!(
        h.sees("The image was not scanned: the scanner could not fetch its list"),
        "{}",
        h.text()
    );
    assert!(!h.sees("Scan of the image"), "there is nothing to list");
    assert!(h.button("Deploy anyway").unwrap().is_enabled());
    assert!(problems(&h).is_empty(), "{}", problems(&h));
}

#[test]
fn a_rollback_is_not_scanned_and_shows_what_was_found_before() {
    let mut h = Harness::at(Route::app("shop"));
    let back = apps::Cmd::Rollback {
        app: "shop".into(),
        to: 30,
    };
    h.world.submit(9_000, back.into());
    h.wait(2).open(Route::Deploy("shop".into(), 42));
    assert_eq!(step(&h, 42, StepKind::Scan), StepProgress::Skipped);
    assert!(
        h.sees("Not scanned: v30 ran before, and going back has to be quick"),
        "{}",
        h.text()
    );
    assert!(h.sees("Scan of the image"), "{}", h.text());
}

// ---- approval ----

#[test]
fn your_own_deploy_waits_for_someone_else() {
    let mut h = shop_deploying(Plan::NeedsApproval);
    h.wait(10);
    let text = h.text();
    assert!(text.contains("Waiting for a second admin"), "{text}");
    assert!(text.contains("Nothing has touched the database or the traffic yet"));
    let approve = h.button("Approve").unwrap();
    assert!(!approve.is_enabled());
    assert!(format!("{:?}", approve.ready).contains("someone else has to approve"));
    assert_eq!(
        step(&h, 42, StepKind::ReleaseCommand),
        StepProgress::Waiting,
        "nothing ran while it waits"
    );
    h.wait(60);
    assert_eq!(
        h.world.data.deploys[0].state,
        DeployState::WaitingForApproval,
        "it waits as long as it takes"
    );

    h.happen(Scenario::ColleagueApproves).wait(30);
    assert!(h.sees("v32 is live"), "{}", h.text());
    assert!(h.sees("Jógvan H. approved it."));
}

#[test]
fn a_colleagues_deploy_can_be_approved_or_denied() {
    let waiting = || {
        let mut h = Harness::at(Route::app("shop"));
        h.happen(Scenario::NextDeploy(Plan::NeedsApproval));
        h.happen(Scenario::ColleaguePushes("shop".into())).wait(10);
        assert!(
            h.sees("is waiting for a second admin to approve it"),
            "{}",
            h.text()
        );
        h.press("Watch it");
        h
    };

    let mut h = waiting();
    h.press("Approve");
    assert_eq!(h.sent(), vec![Command::Deploys(Cmd::Approve { id: 42 })]);
    h.wait(30);
    assert!(h.sees("v32 is live"), "{}", h.text());

    let mut h = waiting();
    h.press("Deny");
    assert!(h.sent().is_empty(), "denying asks first");
    assert!(h.sees("Deny deploy 42?") && h.sees("its page says who denied it"));
    h.press("Deny it").wait(1);
    let text = h.text();
    assert!(
        text.contains("Denied by Tóra S.") && text.contains("The deployment left v31 in place"),
        "{text}"
    );
    assert!(matches!(
        h.world.data.deploys[0].state,
        DeployState::Denied { .. }
    ));
    assert_eq!(h.world.data.app("shop").unwrap().live, Some(31));
    assert!(h.button("Ask again").unwrap().is_enabled());
}

// ---- cancelling ----

#[test]
fn cancelling_asks_first_and_leaves_what_was_live() {
    let mut h = shop_deploying(Plan::Succeeds);
    h.wait(15);
    h.press("Cancel the deploy");
    assert!(h.sent().is_empty(), "asking sends nothing");
    assert!(h.sees("Cancel deploy 42?"));
    assert!(
        h.sees("The release command has already run"),
        "it ran at 11 to 14 s: {}",
        h.text()
    );
    h.press("Keep it running");
    assert!(h.frame().page.dialog.is_none());

    h.press("Cancel the deploy").press("Cancel the deploy");
    assert_eq!(h.sent(), vec![Command::Deploys(Cmd::Cancel { id: 42 })]);
    h.wait(5);
    let text = h.text();
    assert!(text.contains("Cancelled by Tóra S."), "{text}");
    assert!(text.contains("what it changed stays changed"));
    assert_eq!(h.world.data.app("shop").unwrap().live, Some(31));
    assert!(h.world.data.cluster.of_app("shop").all(|c| c.release == 31));
}

#[test]
fn once_all_traffic_has_moved_cancelling_is_off_and_says_to_roll_back() {
    let mut h = shop_deploying(Plan::Succeeds);
    h.wait(27);
    assert_eq!(h.world.data.deploys[0].traffic, 100);
    assert!(
        h.world.data.deploys[0].state.is_active(),
        "the old containers are still stopping"
    );
    let cancel = h.button("Cancel the deploy").unwrap();
    assert!(!cancel.is_enabled());
    let reason = format!("{:?}", cancel.ready);
    assert!(
        reason.contains("roll back") || reason.contains("rolling back"),
        "{reason}"
    );
    // The server says the same to anyone who asks another way.
    h.world
        .submit(9_000, Command::Deploys(Cmd::Cancel { id: 42 }));
    h.wait(1);
    assert_eq!(h.world.data.app("shop").unwrap().live, Some(32));
}

#[test]
fn a_question_goes_away_when_the_deploy_ends_by_itself() {
    let mut h = shop_deploying(Plan::Succeeds);
    h.wait(20).press("Cancel the deploy");
    assert!(h.frame().page.dialog.is_some());
    h.wait(15);
    assert!(
        h.frame().page.dialog.is_none(),
        "there is nothing left to cancel"
    );
    assert!(h.sees("v32 is live"));
    assert!(problems(&h).is_empty(), "{}", problems(&h));
}

// ---- one at a time ----

#[test]
fn a_second_deploy_waits_and_a_third_takes_its_place() {
    let mut h = Harness::at(setup_of("shop"));
    h.happen(Scenario::ColleaguePushes("shop".into())).wait(1);
    assert!(
        h.sees("Deploy 42 is under way. An app has one deploy at a time"),
        "{}",
        h.text()
    );
    h.press("Deploy now").wait(1);
    assert_eq!(h.ui.route, Route::Deploy("shop".into(), 43));
    assert!(h.sees("Waiting its turn"), "{}", h.text());
    assert!(h.sees("Nothing logged yet"));

    h.open(setup_of("shop"));
    assert!(
        h.sees("deploy 43 waits behind it. Another one started now takes the place of deploy 43"),
        "{}",
        h.text()
    );
    h.happen(Scenario::ColleaguePushes("shop".into())).wait(1);
    h.open(Route::Deploy("shop".into(), 43));
    let text = h.text();
    assert!(
        text.contains("It never started") && text.contains("took its place"),
        "{text}"
    );
    assert!(h.button("Open deploy 44").is_some());
    assert_eq!(
        h.world.data.app("shop").unwrap().release(33).unwrap().state,
        ReleaseState::Failed,
        "its release never went live"
    );
    assert!(problems(&h).is_empty(), "{}", problems(&h));

    h.wait(70);
    let app = h.world.data.app("shop").unwrap();
    assert_eq!(app.live, Some(34), "42 went live, then 44");
    assert_eq!(
        h.world
            .data
            .deploys
            .iter()
            .find(|d| d.id == 44)
            .unwrap()
            .from,
        Some(32),
        "it built on what was live when it started"
    );
}

// ---- kinds of deploy ----

#[test]
fn a_rollback_builds_nothing_and_runs_no_release_command() {
    let mut h = Harness::at(Route::app("booking-api"));
    h.press_in("13", "Roll back")
        .press("Roll back to v13")
        .wait(1);
    h.press("Watch it");
    assert_eq!(h.ui.route, Route::Deploy("booking-api".into(), 42));
    assert_eq!(step(&h, 42, StepKind::Build), StepProgress::Skipped);
    assert_eq!(
        step(&h, 42, StepKind::ReleaseCommand),
        StepProgress::Skipped
    );
    let text = h.text();
    assert!(text.contains("Not needed for this deploy"), "{text}");
    assert!(text.contains("The database is not touched"));

    // Cancelled half way and run again, it is still a rollback.
    h.press("Cancel the deploy")
        .press("Cancel the deploy")
        .wait(2);
    h.press("Run again").wait(1);
    assert_eq!(h.ui.route, Route::Deploy("booking-api".into(), 43));
    assert_eq!(step(&h, 43, StepKind::Build), StepProgress::Skipped);
    h.wait(25);
    let app = h.world.data.app("booking-api").unwrap();
    assert_eq!(app.live, Some(16));
    assert_eq!(
        app.release(16).unwrap().image,
        app.release(13).unwrap().image
    );
}

#[test]
fn a_change_of_settings_reuses_the_image_that_is_live() {
    let mut h = Harness::at(Route::Deploy("shop".into(), 42));
    h.world.submit(
        9_000,
        Command::Deploys(Cmd::Start {
            app: "shop".into(),
            source: "config: 2 variables".into(),
            anyway: false,
        }),
    );
    h.wait(1);
    assert_eq!(step(&h, 42, StepKind::Build), StepProgress::Skipped);
    assert_eq!(
        step(&h, 42, StepKind::ReleaseCommand),
        StepProgress::Skipped
    );
    assert!(
        h.sees("the same image as v31") && h.sees("Settings"),
        "{}",
        h.text()
    );
    h.wait(25);
    let app = h.world.data.app("shop").unwrap();
    assert_eq!(app.live, Some(32));
    assert_eq!(
        app.release(32).unwrap().image,
        app.release(31).unwrap().image
    );
}

#[test]
fn a_first_deploy_has_no_traffic_to_move() {
    let mut h = Harness::at(setup_of("status-page"));
    assert!(
        h.sees("Nothing is deployed yet. The first deploy starts the app's processes"),
        "{}",
        h.text()
    );
    assert!(h.sees("No deploys yet") && h.sees("nowhere right now"));
    assert!(problems(&h).is_empty(), "{}", problems(&h));
    h.press("Deploy now").wait(1);
    assert_eq!(h.ui.route, Route::Deploy("status-page".into(), 42));
    assert!(
        h.sees("first release, so there is no traffic to move"),
        "{}",
        h.text()
    );
    assert_eq!(step(&h, 42, StepKind::SwitchTraffic), StepProgress::Skipped);
    h.wait(22);
    assert!(h.sees("v1 is live"), "{}", h.text());
    assert_eq!(h.world.data.cluster.of_app("status-page").count(), 1);
    assert!(problems(&h).is_empty(), "{}", problems(&h));
}

#[test]
fn a_deploy_that_waited_for_the_first_one_moves_the_traffic_too() {
    let mut h = Harness::at(setup_of("status-page"));
    h.press("Deploy now").wait(1);
    h.open(setup_of("status-page")).press("Deploy now").wait(1);
    assert_eq!(h.ui.route, Route::Deploy("status-page".into(), 43));
    assert!(h.sees("Waiting its turn"), "{}", h.text());
    assert_eq!(step(&h, 43, StepKind::SwitchTraffic), StepProgress::Skipped);
    h.wait(60);
    assert_eq!(h.world.data.app("status-page").unwrap().live, Some(2));
    assert_eq!(step(&h, 43, StepKind::SwitchTraffic), StepProgress::Done);
    assert!(problems(&h).is_empty(), "{}", problems(&h));
}

#[test]
fn a_first_deploy_that_fails_leaves_nothing_live_and_says_so() {
    let mut h = Harness::at(setup_of("status-page"));
    h.happen(Scenario::NextDeploy(Plan::HealthCheckFails));
    h.press("Deploy now").wait(25);
    assert!(
        h.sees("Nothing was live before, and nothing is now"),
        "{}",
        h.text()
    );
    assert_eq!(h.world.data.app("status-page").unwrap().live, None);
    h.open(Route::app("status-page"));
    assert!(problems(&h).is_empty(), "{}", problems(&h));
}

#[test]
fn deploying_a_stopped_app_starts_it() {
    let mut h = Harness::at(setup_of("legacy-export"));
    assert!(
        h.sees("The app is stopped. Deploying starts it again"),
        "{}",
        h.text()
    );
    assert!(
        h.sees("This tag moves"),
        "its image is pinned to latest: {}",
        h.text()
    );
    h.press("Deploy now").wait(25);
    let app = h.world.data.app("legacy-export").unwrap();
    assert!(!app.stopped);
    assert_eq!(app.live, Some(4));
    assert_eq!(h.world.data.cluster.of_app("legacy-export").count(), 1);
}

#[test]
fn a_stopped_app_stays_stopped_when_its_deploy_fails() {
    let mut h = Harness::at(setup_of("legacy-export"));
    h.happen(Scenario::NextDeploy(Plan::HealthCheckFails));
    h.press("Deploy now").wait(1);
    h.open(Route::app("legacy-export"));
    let start = format!("{:?}", h.button("Start the app").unwrap().ready);
    assert!(start.contains("starts it once it goes live"), "{start}");
    h.wait(30);
    assert!(h.world.data.app("legacy-export").unwrap().stopped);
    assert_eq!(h.world.data.cluster.of_app("legacy-export").count(), 0);
    assert!(h.button("Start the app").unwrap().is_enabled());
}

#[test]
fn a_release_of_settings_that_did_not_go_through_is_released_from_where_they_are() {
    let mut h = Harness::at(Route::Deploy("shop".into(), 42));
    h.world.submit(
        9_000,
        Command::Deploys(Cmd::Start {
            app: "shop".into(),
            source: "config: CURRENCY".into(),
            anyway: false,
        }),
    );
    h.wait(1);
    h.press("Cancel the deploy")
        .press("Cancel the deploy")
        .wait(2);
    let again = format!("{:?}", h.button("Run again").unwrap().ready);
    assert!(
        again.contains(
            "What is still wanted of its changes is pending again. Release it under Variables."
        ),
        "{again}"
    );
    h.world
        .submit(9_001, Command::Deploys(Cmd::Retry { id: 42 }));
    h.wait(1);
    assert!(h.world.data.deploys.iter().all(|d| d.id <= 42));
}

// ---- where it can and cannot run ----

#[test]
fn a_windows_app_cannot_be_built_here_and_says_so_before_and_after() {
    let mut h = Harness::at(setup_of("intranet"));
    assert!(
        h.sees("It is not: the image is pulled and run as it is"),
        "{}",
        h.text()
    );
    assert!(
        h.button("Deploy now").unwrap().is_enabled(),
        "an image needs no building"
    );

    h.press("Change")
        .press("Push to Havn")
        .press("Save")
        .wait(1);
    let text = h.text();
    assert!(
        text.contains("No Windows server here can build images"),
        "{text}"
    );
    let deploy = h.button("Deploy now").unwrap();
    assert!(!deploy.is_enabled());
    assert!(format!("{:?}", deploy.ready).contains("No Windows server"));
    // The server refuses the same thing when asked another way.
    h.world.submit(
        9_000,
        Command::Deploys(Cmd::Start {
            app: "intranet".into(),
            source: "git main".into(),
            anyway: false,
        }),
    );
    h.wait(1);
    assert!(
        h.world
            .data
            .deploys
            .iter()
            .all(|d| d.app != "intranet" || d.id < 42),
        "nothing was started"
    );
    assert_eq!(
        h.world.data.app("intranet").unwrap().releases.len(),
        8,
        "and no release was made for it"
    );

    h.press("Change").press("Image").press("Save").wait(1);
    h.press("Deploy now").wait(25);
    assert_eq!(h.world.data.app("intranet").unwrap().live, Some(9));
    assert!(
        h.world
            .data
            .cluster
            .of_app("intranet")
            .all(|c| c.node == "win-1")
    );
}

#[test]
fn an_app_that_uses_a_database_is_said_to_run_beside_it() {
    let h = Harness::at(setup_of("shop"));
    assert!(
        h.sees("pg-shop is on tor-1. An app runs on the server of its databases"),
        "{}",
        h.text()
    );
    assert!(!Harness::at(setup_of("docs")).sees("An app runs on the server"));
}

#[test]
fn a_build_needs_a_server_that_is_there() {
    let mut h = Harness::at(setup_of("shop"));
    h.happen(Scenario::NodeStopsReporting("tor-1".into()));
    h.happen(Scenario::NodeStopsReporting("tor-2".into()));
    h.press("Deploy now").wait(1);
    let text = h.text();
    assert!(
        text.contains("No server that can build is reporting (tor-1, tor-2). Nothing was built."),
        "{text}"
    );
    assert!(text.contains("The deployment left v31 in place"));
}

#[test]
fn a_server_going_silent_during_the_health_check_fails_the_deploy() {
    let mut h = shop_deploying(Plan::Succeeds);
    h.wait(16);
    h.happen(Scenario::NodeStopsReporting("tor-1".into()))
        .wait(8);
    let text = h.text();
    assert!(
        text.contains(
            "The new containers on tor-1 cannot be checked: it stopped reporting during the deploy."
        ),
        "{text}"
    );
    assert_eq!(h.world.data.app("shop").unwrap().live, Some(31));
}

#[test]
fn an_app_too_large_to_run_twice_fails_before_the_release_command_runs() {
    let mut h = Harness::at(setup_of("reports"));
    h.press("Deploy now").wait(12);
    let text = h.text();
    assert!(
        text.contains("No server has room for web beside what runs now"),
        "{text}"
    );
    assert_eq!(
        step(&h, 42, StepKind::ReleaseCommand),
        StepProgress::Skipped,
        "the database was not touched"
    );
    assert_eq!(step(&h, 42, StepKind::Start), StepProgress::Failed);
    for server in ["tor-1", "tor-2", "win-1"] {
        assert!(text.contains(server), "{server}: {text}");
    }
    assert!(text.contains("The deployment left v12 in place"));
    assert_eq!(h.world.data.cluster.of_app("reports").count(), 1);
}

// ---- setting up the source ----

#[test]
fn the_source_is_shown_with_what_to_do_and_changed_through_a_form() {
    let mut h = Harness::at(setup_of("booking-api"));
    assert!(h.sees("git push havn main"), "{}", h.text());
    assert!(h.sees("tor-1 or tor-2: the one that web runs on if it can, or else the first"));
    assert!(h.sees("HTTP 200–399 at /.") && h.sees("Release command"));
    assert!(!h.sees("three times in a row"), "a server does not count");
    assert!(problems(&h).is_empty(), "{}", problems(&h));

    h.press("Change");
    assert!(
        !h.button("Save").unwrap().is_enabled(),
        "nothing is changed yet"
    );
    assert!(
        !h.button("Deploy now").unwrap().is_enabled(),
        "not while the source is half changed"
    );
    h.press("Image");
    assert!(
        !h.sees("Say which image"),
        "nothing is called out before anything is typed or tried"
    );
    h.press("Save");
    assert!(h.sent().is_empty());
    assert!(h.sees("Say which image, such as"), "{}", h.text());

    h.type_into("Image", "Ghcr.io/Acme/Booking API");
    h.press("Save");
    assert!(h.sent().is_empty());
    assert!(h.sees("An image name is lower case with no spaces"));

    h.type_into("Image", " ghcr.io/acme/booking-api ");
    assert!(
        h.sees("This tag moves"),
        "no tag is a moving tag: {}",
        h.text()
    );
    h.type_into("Image", "ghcr.io/acme/booking-api:4.2");
    assert!(!h.sees("This tag moves"));
    h.press("Save");
    let mut wanted = Setup::new("booking-api");
    wanted.source = Source::Image;
    wanted.image = "ghcr.io/acme/booking-api:4.2".into();
    assert_eq!(
        h.sent(),
        vec![Command::Deploys(Cmd::Configure {
            setup: wanted.clone()
        })]
    );
    h.wait(1);
    assert_eq!(h.world.data.work.setup("booking-api"), wanted);
    assert!(
        h.sees("havn deploy booking-api --image ghcr.io/acme/booking-api:4.2"),
        "{}",
        h.text()
    );
    assert!(h.button("Save").is_none(), "the form closed");
    assert!(h.sees("Saved. It applies from the next deploy."));
    assert_eq!(h.world.data.deploys.len(), 4, "saving deploys nothing");

    h.press("Deploy now").wait(1);
    assert_eq!(
        step(&h, 42, StepKind::Build),
        StepProgress::Skipped,
        "an image is not built"
    );
}

#[test]
fn a_new_app_waits_for_its_first_push() {
    let mut world = World::seeded();
    let name = "blog".to_owned();
    world.submit(1, apps::Cmd::Create { name }.into());
    world.advance(1_000);
    let mut h = Harness::with(world, setup_of("blog"));
    for told in [
        "git remote add havn https://blog@havn.example.com/git/blog.git",
        "git push havn main",
        "a password: a token that may deploy blog.",
        "Nothing yet",
    ] {
        assert!(h.sees(told), "{told}: {}", h.text());
    }
    let deploy = h.button("Deploy now").unwrap();
    assert!(
        format!("{:?}", deploy.ready).contains("Nothing was pushed to main yet"),
        "{:?}",
        deploy.ready
    );
    assert!(problems(&h).is_empty(), "{}", problems(&h));

    h.happen(Scenario::ColleaguePushes("blog".into())).wait(40);
    assert!(h.sees("7c3d19e") && !h.sees("Nothing yet"), "{}", h.text());
    assert!(h.button("Deploy now").unwrap().is_enabled());
}

#[test]
fn each_source_checks_its_own_parts_and_discarding_drops_the_change() {
    let mut h = Harness::at(setup_of("booking-api"));
    h.press("Change").press("Git repository").press("Save");
    assert!(
        h.sees("Say which repository, such as https://github.com/acme/booking-api"),
        "{}",
        h.text()
    );
    h.type_into("Repository", "github.com/acme/booking-api");
    assert!(h.sees("Give its HTTPS address"));
    h.type_into(
        "Repository",
        "https://bot:ghp_s3cret@github.com/acme/booking-api",
    );
    assert!(h.sees("Leave the user and token out of the address"));
    h.type_into("Repository", "https://github.com/acme/booking-api")
        .type_into("Branch or tag", "release candidate");
    assert!(h.sees("not a branch name Git accepts"));
    h.type_into("Build folder", "../elsewhere");
    assert!(h.sees("Give a folder inside the repository"));
    h.type_into("Build folder", "/services/web/");
    h.press("Deploy when the branch changes");
    h.type_into("Branch or tag", "production")
        .press("Save")
        .wait(1);
    let saved = h.world.data.work.setup("booking-api");
    assert_eq!(
        (
            saved.source,
            saved.branch.as_str(),
            saved.on_push,
            saved.context.as_str()
        ),
        (Source::Repository, "production", false, "services/web")
    );
    assert!(
        h.sees("New commits are not deployed by themselves"),
        "{}",
        h.text()
    );

    h.press("Change")
        .press("Compose file")
        .type_into("Compose file", "/etc/compose.yaml");
    assert!(h.sees("Give its path inside the repository"));
    h.press("Discard");
    assert_eq!(h.world.data.work.setup("booking-api"), saved);
    assert!(h.button("Save").is_none());
}

#[test]
fn a_half_changed_source_does_not_follow_to_another_app() {
    let mut h = Harness::at(setup_of("booking-api"));
    h.press("Change")
        .press("Image")
        .type_into("Image", "ghcr.io/acme/other:1");
    h.open(setup_of("shop"));
    assert!(h.button("Save").is_none());
    assert!(h.button("Deploy now").unwrap().is_enabled());
    assert!(h.sees("github.com/acme/shop"));
}

#[test]
fn a_repository_on_another_server_needs_its_token_again() {
    let mut h = Harness::at(setup_of("shop"));
    h.press("Give a token")
        .type_into("Access token", "ghp_s3cret")
        .press("Keep the token")
        .wait(1);
    let mut move_to = |repository: &str| {
        h.press("Change")
            .type_into("Repository", repository)
            .press("Save")
            .wait(1);
        h.world.data.work.upstream("shop").token
    };
    assert!(move_to("https://github.com/acme/store"));
    assert!(!move_to("https://git.example.com/acme/store"));
    assert!(
        h.sees("The repository's token was for another server, so it was removed."),
        "{}",
        h.text()
    );
}

// ---- what is not there ----

#[test]
fn a_deploy_that_does_not_exist_says_so_and_points_somewhere_useful() {
    let h = Harness::at(Route::Deploy("shop".into(), 999));
    assert!(h.frame().page.missing);
    assert!(
        h.sees("shop has no deploy 999") && h.sees("See the deploys of shop"),
        "{}",
        h.text()
    );
    assert!(problems(&h).is_empty(), "{}", problems(&h));

    // Deploy 41 is booking-api's.
    let h = Harness::at(Route::Deploy("shop".into(), 41));
    assert!(h.frame().page.missing);
    assert!(
        h.sees("Deploy 41 belongs to booking-api") && h.sees("Open deploy 41 of booking-api"),
        "{}",
        h.text()
    );

    let h = Harness::at(Route::Deploy("ghost".into(), 41));
    assert!(h.frame().page.missing && h.sees("There is no app called ghost"));
    let h = Harness::at(setup_of("ghost"));
    assert!(h.frame().page.missing);
}

#[test]
fn an_app_deleted_while_its_deploy_is_watched_becomes_a_page_that_says_so() {
    let mut h = Harness::at(Route::Deploy("docs".into(), 42));
    h.happen(Scenario::ColleaguePushes("docs".into())).wait(3);
    assert!(h.sees("Running: build the image"));
    h.press("Cancel the deploy");
    h.happen(Scenario::ColleagueDeletes("docs".into())).wait(2);
    assert!(h.frame().page.missing);
    assert!(
        h.frame().page.dialog.is_none(),
        "the question went with the app"
    );
    h.wait(10);
    assert_eq!(h.world.data.cluster.of_app("docs").count(), 0);
}

#[test]
fn past_deploys_are_listed_with_how_they_went() {
    let mut h = Harness::at(setup_of("crm-sync"));
    let text = h.text();
    assert!(
        text.contains("Deploy 40") && text.contains("Failed"),
        "{text}"
    );
    assert!(
        text.contains("deploy/compose.yaml"),
        "its source is a compose file: {text}"
    );
    h.open(Route::Deploy("crm-sync".into(), 40));
    let text = h.text();
    assert!(
        text.contains("worker did not stay up")
            && text.contains("v5 still serves, against a database"),
        "{text}"
    );
    assert!(problems(&h).is_empty(), "{}", problems(&h));
    for (app, id) in [("booking-api", 41), ("partner-portal", 39), ("shop", 38)] {
        let h = Harness::at(Route::Deploy(app.into(), id));
        assert!(problems(&h).is_empty(), "{}", problems(&h));
        assert!(h.sees("is live") || h.sees("went live"), "{}", h.text());
    }
}

#[test]
fn nothing_about_a_deploy_can_be_sent_without_a_connection() {
    let mut h = shop_deploying(Plan::NeedsApproval);
    h.wait(10);
    h.happen(Scenario::ConnectionLost);
    h.press("Cancel the deploy");
    let confirm = h.frame().page.dialog.unwrap().confirm;
    assert!(!confirm.is_enabled(), "asking is possible, sending is not");
    h.press("Keep it running");
    h.open(setup_of("shop"));
    assert!(!h.button("Deploy now").unwrap().is_enabled());
    assert!(problems(&h).is_empty(), "{}", problems(&h));
}

// ---- pressing everything ----

fn clean(name: &str, harness: &Harness, states: usize, depth: usize) -> havn_ui_demo::Report {
    let report = harness.explore(states, depth);
    assert!(
        report.problems.is_empty(),
        "{name}: {} problems in {} screens, {} steps:\n{}",
        report.problems.len(),
        report.states,
        report.steps,
        report.list()
    );
    report
}

#[test]
fn exploring_the_deploy_pages_on_a_normal_day() {
    let mut sent = std::collections::BTreeSet::new();
    sent.extend(clean("shop", &Harness::at(setup_of("shop")), 150, 4).commands);
    for app in ["intranet", "status-page", "legacy-export"] {
        sent.extend(clean(app, &Harness::at(setup_of(app)), 70, 3).commands);
    }
    for (app, id) in [("booking-api", 41), ("crm-sync", 40), ("shop", 999)] {
        sent.extend(clean(app, &Harness::at(Route::Deploy(app.into(), id)), 50, 3).commands);
    }
    for command in [
        "deploy",
        "configure_deploy",
        "cancel_deploy",
        "retry_deploy",
    ] {
        assert!(sent.contains(command), "{command} was never sent: {sent:?}");
    }
}

#[test]
fn exploring_a_deploy_in_every_state_it_can_be_in() {
    let mut sent = std::collections::BTreeSet::new();
    for plan in Plan::ALL {
        // Half way, and once it is over.
        for after in [14, 40] {
            let mut h = Harness::at(Route::app("shop"));
            h.happen(Scenario::NextDeploy(plan));
            h.happen(Scenario::ColleaguePushes("shop".into()))
                .wait(after);
            h.open(Route::Deploy("shop".into(), 42));
            sent.extend(clean(&format!("{plan:?} after {after} s"), &h, 70, 3).commands);
        }
    }
    // Waiting its turn behind another.
    let mut h = Harness::at(setup_of("shop"));
    h.happen(Scenario::ColleaguePushes("shop".into())).wait(1);
    h.press("Deploy now").wait(1);
    sent.extend(clean("queued", &h, 60, 3).commands);

    for command in [
        "deploy_anyway",
        "approve_deploy",
        "deny_deploy",
        "cancel_deploy",
        "retry_deploy",
    ] {
        assert!(sent.contains(command), "{command} was never sent: {sent:?}");
    }
}

#[test]
fn exploring_the_deploy_pages_on_a_bad_day() {
    for (name, scenario) in [
        (
            "a silent server",
            Scenario::NodeStopsReporting("tor-2".into()),
        ),
        ("no connection", Scenario::ConnectionLost),
        ("an ended session", Scenario::SessionEnds),
    ] {
        let mut h = shop_deploying(Plan::Succeeds);
        h.wait(5).happen(scenario.clone()).wait(2);
        clean(&format!("{name}, on the run"), &h, 50, 3);
        let mut h = Harness::at(setup_of("shop"));
        h.happen(scenario).wait(2);
        clean(&format!("{name}, on the set-up"), &h, 50, 3);
    }
}

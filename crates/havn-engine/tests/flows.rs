//! The UI's flows against the real engine on the mock runtime: what a
//! person does through the screens, and what that does to containers.
//!
//! These are the flows of `ui/demo/tests` that the engine makes real. The
//! simulation's tests say what the screens show; these say that the
//! engine behind them does it, down to the runtime.

#![allow(clippy::unwrap_used)]

mod support;

#[path = "flows/stop_first.rs"]
mod stop_first;

use havn_ui_contract::data::apps::ReleaseState;
use havn_ui_contract::data::cluster::ContainerState;
use std::sync::Arc;
use std::time::Duration;

use havn_ui_contract::data::config::{self, Change};
use havn_ui_contract::data::deploys::{DeployState, StepKind, StepProgress};
use havn_ui_contract::data::system::{self, Rule};
use havn_ui_contract::data::{Command, Outcome, Why, apps, deploys, storage, work};
use havn_ui_core::Route;
use havn_ui_core::route::AppTab;
use havn_ui_demo::Harness;
use support::{FakeGit, Sim, admin, fresh_dir};

const V1: &str = "ghcr.io/acme/shop:1.0";
const V2: &str = "ghcr.io/acme/shop:2.0";

/// A fresh installation with the UI on the list of apps.
fn fresh(test: &str) -> Harness<Sim> {
    Sim::start(&fresh_dir(test)).harness(Route::Apps)
}

fn create(h: &mut Harness<Sim>, name: &str) {
    h.open(Route::Apps)
        .press("New app")
        .type_into("Name", name)
        .press("Create app")
        .wait(1);
}

/// Sets `app` to deploy `image` and presses "Deploy now".
fn deploy(h: &mut Harness<Sim>, app: &str, image: &str) {
    h.open(Route::App(app.into(), AppTab::Deploy))
        .press("Change")
        .type_into("Image", image)
        .press("Save")
        .wait(1)
        .press("Deploy now")
        .wait(1);
}

/// An app called shop with v1 live.
fn shop_live(test: &str) -> Harness<Sim> {
    let mut h = fresh(test);
    create(&mut h, "shop");
    deploy(&mut h, "shop", V1);
    h.wait(10);
    assert_eq!(live(&h), Some(1), "{}", h.text());
    h
}

fn live(h: &Harness<Sim>) -> Option<u32> {
    h.world.data().app("shop").and_then(|app| app.live)
}

fn newest_deploy(h: &Harness<Sim>) -> deploys::Deploy {
    let data = h.world.data();
    data.deploys.iter().max_by_key(|d| d.id).cloned().unwrap()
}

/// Asks the engine for `command` past the screens, as the admin.
fn ask(h: &Harness<Sim>, command: impl Into<Command>) -> Outcome {
    h.world.engine.execute(&admin(), command.into())
}

fn start(image: &str) -> deploys::Cmd {
    deploys::Cmd::Start {
        app: "shop".into(),
        source: format!("image {image}"),
        anyway: false,
    }
}

/// The containers of shop, as (release, state).
fn containers(h: &Harness<Sim>) -> Vec<(u32, ContainerState)> {
    let data = h.world.data();
    data.cluster
        .of_app("shop")
        .map(|c| (c.release, c.state))
        .collect()
}

#[test]
fn the_server_shows_itself_and_nothing_made_up() {
    let h = fresh("shows-itself");
    let data = h.world.data();
    assert_eq!(data.cluster.nodes.len(), 1);
    let node = &data.cluster.nodes[0];
    assert_eq!(node.name, "local");
    assert_eq!(node.cores, 8, "the mock runtime's host has 8 cores");
    assert!(data.apps.is_empty());
    assert!(data.databases.list.is_empty());
    assert!(data.alerts.alerts.is_empty());
    assert!(h.problems().is_empty(), "{:?}", h.problems());
}

#[test]
fn creating_an_app_lands_on_its_page() {
    let mut h = fresh("create");
    create(&mut h, "billing");
    assert_eq!(h.ui.route, Route::app("billing"));
    assert!(h.sees("Nothing deployed yet"), "{}", h.text());
    assert!(h.problems().is_empty(), "{:?}", h.problems());
    let audit = &h.world.data().audit;
    assert_eq!(audit[0].action, "create_app");
    assert_eq!(audit[0].who, "admin");
}

#[test]
fn a_first_deploy_of_an_image_runs_it() {
    let mut h = fresh("first-deploy");
    create(&mut h, "shop");
    deploy(&mut h, "shop", V1);
    assert_eq!(h.ui.route, Route::Deploy("shop".into(), 1), "{}", h.text());
    h.wait(10);
    let deploy = newest_deploy(&h);
    assert_eq!(deploy.state, DeployState::Succeeded, "{:?}", deploy.log);
    assert_eq!(live(&h), Some(1));
    assert_eq!(containers(&h), vec![(1, ContainerState::Running)]);
    assert_eq!(h.world.runtime_containers(), 1);
    assert!(h.problems().is_empty(), "{:?}", h.problems());
}

#[test]
fn scaling_up_starts_a_container_and_scaling_down_removes_one() {
    let mut h = shop_live("scale");
    h.open(Route::app("shop")).press_in("web", "More").wait(1);
    h.wait(2);
    assert_eq!(
        containers(&h),
        vec![(1, ContainerState::Running), (1, ContainerState::Running)]
    );
    assert_eq!(h.world.runtime_containers(), 2);
    assert!(h.sees("2 running"), "{}", h.text());

    h.press_in("web", "Fewer").wait(3);
    assert_eq!(containers(&h), vec![(1, ContainerState::Running)]);
    assert_eq!(h.world.runtime_containers(), 1);
}

#[test]
fn a_second_deploy_starts_first_and_then_stops_the_old_release() {
    let mut h = shop_live("second-deploy");
    deploy(&mut h, "shop", V2);
    // Both releases run side by side before the switch.
    let both = containers(&h)
        .iter()
        .map(|(release, _)| *release)
        .collect::<Vec<_>>();
    assert!(both.contains(&1), "{both:?}");
    h.wait(12);
    let deploy = newest_deploy(&h);
    assert_eq!(deploy.state, DeployState::Succeeded, "{:?}", deploy.log);
    assert_eq!(live(&h), Some(2));
    assert_eq!(containers(&h), vec![(2, ContainerState::Running)]);
    assert_eq!(h.world.runtime_containers(), 1);
    let app = h.world.data().app("shop").cloned().unwrap();
    assert_eq!(app.release(1).unwrap().state, ReleaseState::Superseded);
    assert_eq!(app.release(2).unwrap().image, V2);
}

#[test]
fn a_deploy_that_waits_its_turn_leaves_the_one_under_way_alone() {
    let mut h = shop_live("queue");
    ask(&h, start(V2)).unwrap();
    ask(&h, start("ghcr.io/acme/shop:3.0")).unwrap();
    assert_eq!(newest_deploy(&h).state, DeployState::Queued);
    assert_eq!(h.world.data().active_deploy("shop").unwrap().id, 2);
    h.open(Route::app("shop")).wait(1);
    assert!(h.sees("Deploy 2 of v2 is running"), "{}", h.text());
    let mut went_live = vec![1];
    for _ in 0..40 {
        h.wait(1);
        let now = live(&h).unwrap();
        assert!(
            containers(&h).contains(&(now, ContainerState::Running)),
            "nothing serves v{now}: {:?}",
            containers(&h)
        );
        if went_live.last() != Some(&now) {
            went_live.push(now);
        }
    }
    assert_eq!(went_live, [1, 2, 3]);
    let deploys = h.world.data().deploys;
    assert!(
        deploys.iter().all(|d| d.state == DeployState::Succeeded),
        "{deploys:?}"
    );
}

#[test]
fn a_deploy_whose_containers_crash_fails_and_leaves_the_old_release_serving() {
    let mut h = shop_live("health-fails");
    deploy(&mut h, "shop", V2);
    h.wait(2);
    h.world.crash("shop-web-r2-0", 1);
    h.wait(3);
    let deploy = newest_deploy(&h);
    let DeployState::Failed { reason } = &deploy.state else {
        panic!("the deploy did not fail: {:?}", deploy.state);
    };
    assert!(reason.contains("exited with code 1"), "{reason}");
    assert_eq!(live(&h), Some(1), "the old release still serves");
    h.wait(2);
    assert_eq!(containers(&h), vec![(1, ContainerState::Running)]);
    assert_eq!(h.world.runtime_containers(), 1, "the new container is gone");
    assert!(h.sees("exited with code 1"), "{}", h.text());
}

#[test]
fn rolling_back_runs_the_old_image_as_a_new_release() {
    let mut h = shop_live("rollback");
    deploy(&mut h, "shop", V2);
    h.wait(12);
    assert_eq!(live(&h), Some(2));
    h.open(Route::app("shop"))
        .press_in("1", "Roll back")
        .press("Roll back to v1")
        .wait(12);
    assert_eq!(live(&h), Some(3), "{}", h.text());
    let app = h.world.data().app("shop").cloned().unwrap();
    assert_eq!(app.release(3).unwrap().image, V1);
    assert_eq!(containers(&h), vec![(3, ContainerState::Running)]);
}

#[test]
fn cancelling_a_deploy_leaves_what_was_live() {
    let mut h = shop_live("cancel");
    deploy(&mut h, "shop", V2);
    h.press("Cancel the deploy")
        .press("Cancel the deploy")
        .wait(3);
    assert!(matches!(
        newest_deploy(&h).state,
        DeployState::Cancelled { .. }
    ));
    assert_eq!(live(&h), Some(1));
    assert_eq!(containers(&h), vec![(1, ContainerState::Running)]);
    assert_eq!(h.world.runtime_containers(), 1);
}

#[test]
fn a_crashed_container_is_started_again_and_counted() {
    let mut h = shop_live("crash");
    h.world.crash("shop-web-r1-0", 137);
    h.wait(1);
    assert_eq!(containers(&h), vec![(1, ContainerState::Exited)]);
    h.wait(7);
    let data = h.world.data();
    let container = data.container("shop-web-r1-0").unwrap();
    assert_eq!(container.state, ContainerState::Running);
    assert_eq!(container.restarts, 1);
    assert_eq!(container.last_exit, Some(137));
}

#[test]
fn what_serves_is_started_again_while_a_deploy_waits_for_approval() {
    let mut h = shop_live("crash-in-deploy");
    let second_admin = system::Cmd::SetRule {
        rule: Rule::SecondAdmin,
        on: true,
    };
    ask(&h, second_admin).unwrap();
    ask(&h, start(V2)).unwrap();
    h.world.crash("shop-web-r1-0", 1);
    h.wait(9);
    assert_eq!(newest_deploy(&h).state, DeployState::WaitingForApproval);
    assert_eq!(containers(&h), vec![(1, ContainerState::Running)]);
    let data = h.world.data();
    assert_eq!(data.container("shop-web-r1-0").unwrap().restarts, 1);
}

#[test]
fn an_old_container_that_cannot_be_removed_does_not_hold_up_the_app() {
    let mut h = shop_live("stuck");
    let stuck = h.world.mock.labelled("havn.container", "shop-web-r1-0");
    h.world.mock.refuse_removal(&stuck[0], true);
    ask(&h, start(V2)).unwrap();
    h.wait(60);
    assert_eq!(newest_deploy(&h).state, DeployState::Running);
    h.wait(300);
    let deploy = newest_deploy(&h);
    assert_eq!(deploy.state, DeployState::Succeeded, "{:?}", deploy.log);
    let said = deploy.log.iter().find(|line| line.is_error).unwrap();
    assert_eq!(
        said.text,
        "Not removed yet: shop-web-r1-0. Requests no longer go there, and Havn keeps trying to remove what is left."
    );
    let step = deploy.step(StepKind::StopOld).unwrap();
    assert_eq!(
        step.detail,
        "Some old containers are still there; see the log"
    );

    // The next deploy does not wait for it either.
    ask(&h, start("ghcr.io/acme/shop:3.0")).unwrap();
    h.wait(20);
    assert_eq!(live(&h), Some(3));
}

#[test]
fn what_finds_no_room_says_which_server_is_short_and_by_how_much() {
    let mut h = shop_live("no-room");
    let memory = |gib: u64| config::Cmd::SetProcess {
        app: "shop".into(),
        process: "web".into(),
        min: 1,
        max: 6,
        cpu_millis: 500,
        memory_mib: gib * 1_024,
    };
    let scale = |replicas| apps::Cmd::Scale {
        app: "shop".into(),
        process: "web".into(),
        replicas,
    };
    let command = work::Cmd::RunCommand {
        app: "shop".into(),
        command: "bin/report".into(),
    };
    // Two replicas of 8 GiB fill the server.
    ask(&h, memory(8)).unwrap();
    h.wait(15);
    ask(&h, scale(2)).unwrap();
    h.wait(3);
    let refusals: [(Command, &str); 3] = [
        (
            scale(3).into(),
            "No server has room for another web of shop (8 GiB each): local has 0 B free, 8 GiB short. Nothing that runs was touched.",
        ),
        (
            memory(9).into(),
            "No server has room for a web replica of 9 GiB beside the ones that run: local has 0 B free, 9 GiB short. Nothing was changed.",
        ),
        (
            command.into(),
            "It did not start: no server could take it: local has 0 B free, 512 MiB short.",
        ),
    ];
    for (command, message) in refusals {
        let refusal = ask(&h, command).unwrap_err();
        assert_eq!(
            (refusal.why, refusal.message.as_str()),
            (Why::NoRoom, message)
        );
    }
    ask(&h, start(V2)).unwrap();
    assert_eq!(
        newest_deploy(&h).state,
        DeployState::Failed {
            reason: "No server has room for replica 1 of web beside what runs now: local has 0 B free, 8 GiB short.".into()
        }
    );
}

#[test]
fn a_deploy_starts_a_stopped_app_only_once_it_goes_live() {
    let mut h = shop_live("deploy-stopped");
    let app = || "shop".to_owned();
    ask(&h, apps::Cmd::Stop { app: app() }).unwrap();
    h.wait(3);
    ask(&h, start(V2)).unwrap();
    let data = h.world.data();
    assert_eq!(
        data.app_state(data.app("shop").unwrap()),
        apps::AppState::Deploying
    );
    let refusal = ask(&h, apps::Cmd::Start { app: app() }).unwrap_err();
    assert_eq!(
        refusal.message,
        "A deploy of shop is running, and starts it once it goes live."
    );
    h.wait(2);
    h.world.crash("shop-web-r2-0", 1);
    h.wait(10);
    assert!(matches!(
        newest_deploy(&h).state,
        DeployState::Failed { .. }
    ));
    assert!(h.world.data().app("shop").unwrap().stopped);
    assert_eq!(containers(&h), vec![], "it stays stopped");

    ask(&h, start(V2)).unwrap();
    h.wait(15);
    assert!(!h.world.data().app("shop").unwrap().stopped);
    assert_eq!(containers(&h), vec![(3, ContainerState::Running)]);
}

#[test]
fn a_failed_release_of_settings_is_not_run_again_without_them() {
    let mut h = shop_live("settings-again");
    let app = || "shop".to_owned();
    let change = Change::Set {
        name: "CURRENCY".into(),
        value: "EUR".into(),
        secret: false,
    };
    let changes = vec![change];
    ask(
        &h,
        config::Cmd::Stage {
            app: app(),
            changes,
        },
    )
    .unwrap();
    let seen = h.world.data().config.get("shop").staged_rev;
    ask(&h, config::Cmd::Release { app: app(), seen }).unwrap();
    h.wait(1);
    h.world.crash("shop-web-r2-0", 1);
    h.wait(4);
    let limits = config::Cmd::SetProcess {
        app: app(),
        process: "web".into(),
        min: 1,
        max: 6,
        cpu_millis: 500,
        memory_mib: 256,
    };
    ask(&h, limits).unwrap();
    h.wait(1);
    h.world.crash("shop-web-r3-0", 1);
    h.wait(4);
    for (id, reason) in [
        (
            2,
            "What is still wanted of its changes is pending again. Release it under Variables.",
        ),
        (
            3,
            "The limits are back to what they were. Change them again under Scaling and health.",
        ),
    ] {
        let refusal = ask(&h, deploys::Cmd::Retry { id }).unwrap_err();
        assert_eq!(
            (refusal.why, refusal.message.as_str()),
            (Why::Refused, reason)
        );
        h.open(Route::Deploy("shop".into(), id));
        let again = h.button("Run again").unwrap();
        assert!(format!("{:?}", again.ready).contains(reason), "{again:?}");
    }
}

#[test]
fn the_answer_to_a_deploy_says_which_one_it_is() {
    let mut h = shop_live("names-deploy");
    assert_eq!(ask(&h, start(V2)).unwrap().deploy, Some(2));
    ask(&h, deploys::Cmd::Cancel { id: 2 }).unwrap();
    let again = ask(&h, deploys::Cmd::Retry { id: 2 }).unwrap();
    assert_eq!(again.deploy, Some(3));
    h.wait(10);
    let app = "shop".to_owned();
    let back = ask(&h, apps::Cmd::Rollback { app, to: 1 }).unwrap();
    assert_eq!(back.deploy, Some(4));
}

#[test]
fn an_app_with_a_running_deploy_is_not_deleted_and_restarts_only_what_serves() {
    let mut h = shop_live("busy");
    ask(&h, start(V2)).unwrap();
    h.wait(3);
    assert_eq!(containers(&h).len(), 2, "both releases run");
    let app = || "shop".to_owned();
    let process = "web".to_owned();
    let restarting = ask(
        &h,
        apps::Cmd::Restart {
            app: app(),
            process,
        },
    )
    .unwrap();
    assert_eq!(restarting.note.as_deref(), Some("Restarting web."));

    let refused = ask(&h, apps::Cmd::Delete { app: app() }).unwrap_err();
    assert_eq!(
        refused.message,
        "A deploy of shop is running. Cancel it first."
    );
    ask(&h, deploys::Cmd::Cancel { id: 2 }).unwrap();
    ask(&h, apps::Cmd::Delete { app: app() }).unwrap();
}

#[test]
fn a_rollback_does_not_start_a_stopped_app() {
    let mut h = shop_live("stopped-back");
    ask(&h, start(V2)).unwrap();
    h.wait(12);
    let app = || "shop".to_owned();
    ask(&h, apps::Cmd::Stop { app: app() }).unwrap();
    let refused = ask(&h, apps::Cmd::Rollback { app: app(), to: 1 }).unwrap_err();
    assert_eq!(refused.message, "shop is stopped. Start it first.");
    ask(&h, apps::Cmd::Start { app: app() }).unwrap();
    h.wait(12);
    ask(&h, apps::Cmd::Rollback { app: app(), to: 1 }).unwrap();

    // Nor when it was called off and is run again.
    ask(&h, deploys::Cmd::Cancel { id: 3 }).unwrap();
    ask(&h, apps::Cmd::Stop { app: app() }).unwrap();
    let refused = ask(&h, deploys::Cmd::Retry { id: 3 }).unwrap_err();
    assert_eq!(refused.message, "shop is stopped. Start it first.");
    h.open(Route::Deploy(app(), 3)).wait(1);
    assert!(!h.button("Run again").unwrap().is_enabled());
}

#[test]
fn a_rollback_waits_for_the_deploy_that_runs() {
    let mut h = shop_live("rollback-waits");
    ask(&h, start(V2)).unwrap();
    h.wait(12);
    ask(&h, start("ghcr.io/acme/shop:3.0")).unwrap();
    h.open(Route::app("shop")).wait(1);
    h.press_in("1", "Roll back");
    assert!(h.sees("It begins once deploy 3 has ended"), "{}", h.text());
    h.press("Roll back to v1").wait(1);
    assert!(
        h.sees("Deploy 4 takes shop back to v1. It waits its turn."),
        "{}",
        h.text()
    );
    assert_eq!(h.world.data().active_deploy("shop").unwrap().id, 3);
    h.wait(40);
    assert_eq!(live(&h), Some(4));
    let app = h.world.data().app("shop").unwrap().clone();
    assert_eq!(app.release(4).unwrap().image, app.release(1).unwrap().image);
}

#[test]
fn the_container_before_is_one_that_ran() {
    let mut h = shop_live("before");
    ask(&h, start(V2)).unwrap();
    h.wait(2);
    h.world.crash("shop-web-r2-0", 1);
    h.wait(5);
    ask(&h, start(V2)).unwrap();
    h.wait(15);
    h.open(Route::Container("shop-web-r3-0".into()))
        .press("The one before");
    assert!(
        h.sees("in this place before was shop-web-r1-0"),
        "{}",
        h.text()
    );
}

#[test]
fn stopping_starting_and_deleting_an_app_follow_through_to_the_runtime() {
    let mut h = shop_live("stop-start-delete");
    let run = |h: &mut Harness<Sim>, command: apps::Cmd| {
        h.world.engine.execute(&admin(), Command::Apps(command))
    };
    run(&mut h, apps::Cmd::Stop { app: "shop".into() }).unwrap();
    h.wait(2);
    assert_eq!(h.world.runtime_containers(), 0);
    run(&mut h, apps::Cmd::Start { app: "shop".into() }).unwrap();
    h.wait(2);
    assert_eq!(containers(&h), vec![(1, ContainerState::Running)]);
    run(&mut h, apps::Cmd::Delete { app: "shop".into() }).unwrap();
    h.wait(2);
    assert_eq!(h.world.runtime_containers(), 0);
    assert!(h.world.data().cluster.containers.is_empty());
}

#[test]
fn everything_is_still_there_after_a_restart() {
    let mut h = shop_live("restart");
    h.open(Route::app("shop")).press_in("web", "More").wait(3);
    let before = h.world.data();
    let Harness { world, .. } = h;

    // The mock runtime forgets its containers, as it does when Havn stops:
    // the engine starts them again from what it kept.
    let sim = world.restart(false);
    let after = sim.data();
    assert_eq!(after.apps.len(), 1);
    assert_eq!(after.app("shop").unwrap().live, Some(1));
    assert_eq!(after.deploys.len(), before.deploys.len());
    assert_eq!(after.audit.len(), before.audit.len());
    let mut h = sim.harness(Route::app("shop"));
    h.wait(3);
    assert_eq!(
        containers(&h),
        vec![(1, ContainerState::Running), (1, ContainerState::Running)]
    );
    assert_eq!(h.world.runtime_containers(), 2);

    // With a runtime that kept them (Docker), they are taken as they are.
    let Harness { world, .. } = h;
    let mut h = world.restart(true).harness(Route::app("shop"));
    h.wait(3);
    assert_eq!(h.world.runtime_containers(), 2, "none started twice");
    assert_eq!(containers(&h).len(), 2);
}

#[test]
fn an_app_set_up_for_an_image_has_no_code_to_build() {
    let mut h = fresh("image-only");
    create(&mut h, "shop");
    let outcome = h.world.engine.execute(
        &admin(),
        Command::Deploys(deploys::Cmd::Start {
            app: "shop".into(),
            source: "git main".into(),
            anyway: false,
        }),
    );
    let refusal = outcome.unwrap_err();
    assert_eq!(refusal.why, Why::Refused);
    assert!(
        refusal
            .message
            .contains("shop is set up to deploy an image"),
        "{}",
        refusal.message
    );
}

// ---- deploys from a Git repository ----

const COMMIT: &str = "4f2c1a9e0b7d4c3a2f1e0d9c8b7a6f5e4d3c2b1a";
const NEXT: &str = "9a8b7c6d5e4f3a2b1c0d9e8f7a6b5c4d3e2f1a0b";
const REPOSITORY: &str = "https://github.com/acme/shop";

/// A fresh installation whose Git host has every branch at [`COMMIT`],
/// with an app called shop.
fn with_git(test: &str) -> (Harness<Sim>, Arc<FakeGit>) {
    let git = FakeGit::at(COMMIT);
    let remote = git.clone();
    let sim = Sim::start_with(&fresh_dir(test), move |config| config.git = Some(remote));
    let mut h = sim.harness(Route::Apps);
    create(&mut h, "shop");
    (h, git)
}

/// Sets shop to be built from `repository` through the Deploy page, with
/// "deploy when the branch changes" as `watch` says.
fn from_repository(h: &mut Harness<Sim>, repository: &str, watch: bool) {
    h.open(Route::App("shop".into(), AppTab::Deploy))
        .press("Change")
        .press("Git repository")
        .type_into("Repository", repository);
    if !watch {
        h.press("Deploy when the branch changes");
    }
    h.press("Save").wait(1);
    assert!(h.button("Save").is_none(), "{}", h.text());
}

#[test]
fn a_repository_is_built_and_deployed_and_its_commit_recorded() {
    let (mut h, _) = with_git("git-deploy");
    from_repository(&mut h, REPOSITORY, false);
    assert!(!h.sees("Choose an image built elsewhere"), "{}", h.text());
    h.press("Deploy now").wait(10);

    let deploy = newest_deploy(&h);
    assert_eq!(deploy.state, DeployState::Succeeded, "{:?}", deploy.log);
    assert_eq!(deploy.source, format!("git {REPOSITORY} main 4f2c1a9"));
    let build = deploy.step(StepKind::Build).unwrap();
    assert_eq!(build.progress, StepProgress::Done);
    let log: Vec<&str> = deploy.log.iter().map(|line| line.text.as_str()).collect();
    assert!(
        log.contains(&"Building commit 4f2c1a9 of main from Dockerfile."),
        "{log:?}"
    );
    let data = h.world.data();
    let release = data.app("shop").unwrap().release(1).unwrap();
    let named = "registry.havn.internal/shop:4f2c1a9e0b7d-1-";
    assert!(release.image.starts_with(named), "{}", release.image);
    assert_eq!(release.state, ReleaseState::Live);
    assert_eq!(containers(&h), vec![(1, ContainerState::Running)]);
    h.open(Route::App("shop".into(), AppTab::Deploy));
    assert!(
        h.sees("4f2c1a9"),
        "the history says which commit: {}",
        h.text()
    );
    assert!(h.problems().is_empty(), "{:?}", h.problems());
}

#[test]
fn what_a_build_prints_and_why_it_failed_are_kept_without_the_app_s_secrets() {
    let (mut h, _) = with_git("git-secrets");
    deploy(&mut h, "shop", V1);
    h.wait(10);
    let app = || "shop".to_owned();
    let secret = |name: &str, value: &str| Change::Set {
        name: name.into(),
        value: value.into(),
        secret: true,
    };
    // Words of what the build says, and of what it fails with.
    let changes = vec![secret("FIRST", "busybox"), secret("SECOND", "non-zero")];
    let stage = config::Cmd::Stage {
        app: app(),
        changes,
    };
    ask(&h, stage).unwrap();
    let seen = h.world.data().config.get("shop").staged_rev;
    ask(&h, config::Cmd::Release { app: app(), seen }).unwrap();
    h.wait(10);
    from_repository(&mut h, "https://github.com/acme/fail-to-build", false);
    h.press("Deploy now").wait(5);

    let deploy = newest_deploy(&h);
    let log: Vec<&str> = deploy.log.iter().map(|line| line.text.as_str()).collect();
    assert!(
        log.contains(&"Step 1/2 : FROM [hidden] (from Dockerfile)"),
        "{log:?}"
    );
    let why = deploy.state.failure().unwrap();
    assert!(why.contains("returned a [hidden] code: 2"), "{why}");
}

#[test]
fn a_failed_build_fails_the_deploy_and_leaves_what_runs() {
    let (mut h, _) = with_git("git-fails");
    deploy(&mut h, "shop", V1);
    h.wait(10);
    assert_eq!(live(&h), Some(1));
    from_repository(&mut h, "https://github.com/acme/fail-to-build", false);
    h.press("Deploy now").wait(5);

    let deploy = newest_deploy(&h);
    let DeployState::Failed { reason } = &deploy.state else {
        panic!("{:?}", deploy.state);
    };
    assert!(
        reason.starts_with("The image could not be built:"),
        "{reason}"
    );
    assert_eq!(
        deploy.step(StepKind::Build).unwrap().progress,
        StepProgress::Failed
    );
    assert_eq!(
        deploy.step(StepKind::Start).unwrap().progress,
        StepProgress::Skipped
    );
    assert_eq!(live(&h), Some(1), "what ran is untouched");
    assert_eq!(containers(&h), vec![(1, ContainerState::Running)]);

    // A branch that cannot be read fails the same way, before any build.
    from_repository(&mut h, "https://github.com/acme/missing", false);
    h.press("Deploy now").wait(3);
    let DeployState::Failed { reason } = newest_deploy(&h).state else {
        panic!("the deploy did not fail");
    };
    assert_eq!(
        reason,
        "Havn could not read main of https://github.com/acme/missing: it was not found. Nothing was built."
    );
    assert_eq!(live(&h), Some(1));
}

#[test]
fn a_repository_token_is_used_and_never_shown_or_written_down() {
    const TOKEN: &str = "ghp_s3cretT0kenValue";
    let (mut h, git) = with_git("git-token");
    from_repository(&mut h, REPOSITORY, false);
    h.press("Give a token")
        .type_into("Access token", TOKEN)
        .press("Keep the token")
        .wait(1);
    assert!(h.sees("A token is kept"), "{}", h.text());
    h.press("Deploy now").wait(10);
    assert_eq!(newest_deploy(&h).state, DeployState::Succeeded);
    assert_eq!(
        git.tokens
            .lock()
            .unwrap()
            .last()
            .cloned()
            .flatten()
            .as_deref(),
        Some(TOKEN),
        "the repository was read with it"
    );

    let snapshot = serde_json::to_string(&h.world.data()).unwrap();
    assert!(!snapshot.contains(TOKEN), "the snapshot holds the token");
    assert!(!h.text().contains(TOKEN));
    let audit = &h.world.data().audit;
    assert!(
        audit
            .iter()
            .any(|entry| entry.action == "set_repository_token")
    );
    h.world.engine.save().unwrap();
    for file in ["state.json", "audit.jsonl"] {
        let written = std::fs::read_to_string(h.world.dir.join(file)).unwrap();
        assert!(!written.contains(TOKEN), "{file} holds the token");
    }

    h.open(Route::App("shop".into(), AppTab::Deploy))
        .press("Forget it")
        .wait(1);
    assert!(h.sees("No token"), "{}", h.text());
}

#[test]
fn a_new_commit_on_the_branch_is_deployed_by_itself() {
    let (mut h, git) = with_git("git-watch");
    from_repository(&mut h, REPOSITORY, true);
    h.wait(3);
    assert!(
        h.world.data().deploys.is_empty(),
        "the first look only learns where the branch is"
    );
    assert_eq!(
        h.world.data().work.upstream("shop").head.as_deref(),
        Some(COMMIT)
    );

    git.moves_to(NEXT);
    h.wait(60);
    let deploy = newest_deploy(&h);
    assert_eq!(deploy.by, "Havn");
    h.wait(10);
    let deploy = newest_deploy(&h);
    assert_eq!(deploy.state, DeployState::Succeeded, "{:?}", deploy.log);
    assert_eq!(deploy.source, format!("git {REPOSITORY} main 9a8b7c6"));

    h.wait(120);
    assert_eq!(
        h.world.data().deploys.len(),
        1,
        "a commit that was deployed is not deployed again"
    );
}

#[test]
fn a_commit_that_comes_in_a_freeze_is_deployed_when_it_ends() {
    let (mut h, git) = with_git("git-freeze");
    from_repository(&mut h, REPOSITORY, true);
    h.wait(3);
    let now = h.world.data().now;
    let window = system::Cmd::SaveFreeze {
        id: None,
        name: "Fair".into(),
        when: system::When::Once {
            from: now,
            until: now.plus(Duration::from_secs(600)),
        },
    };
    h.world.engine.execute(&admin(), window.into()).unwrap();

    git.moves_to("1111111d5e4f3a2b1c0d9e8f7a6b5c4d3e2f1a0b");
    h.wait(300);
    let data = h.world.data();
    assert!(data.deploys.is_empty());
    assert!(
        h.sees("Commit 1111111 waits: deploys are frozen until"),
        "{}",
        h.text()
    );
    let refused = data.audit.iter().filter(|entry| entry.action == "deploy");
    assert_eq!(refused.count(), 1, "it is not asked for every minute");

    // The newest commit then is the one that goes, once.
    git.moves_to(NEXT);
    h.wait(320);
    let deploys = h.world.data().deploys;
    assert_eq!(deploys.len(), 1, "{deploys:?}");
    assert_eq!(deploys[0].source, format!("git {REPOSITORY} main 9a8b7c6"));
    assert!(!h.sees("waits: deploys are frozen"), "{}", h.text());
}

#[test]
fn the_deploy_hook_deploys_and_only_its_own_branch() {
    let (mut h, _) = with_git("git-hook");
    from_repository(&mut h, REPOSITORY, false);
    h.press("Make a deploy hook").wait(1);
    let address = h.world.data().work.upstream("shop").hook;
    assert!(address.is_some());
    let shown = h
        .text()
        .lines()
        .find_map(|line| line.trim().strip_prefix("curl -X POST ").map(str::to_owned))
        .unwrap_or_else(|| panic!("the address is shown once: {}", h.text()));
    let secret = shown
        .strip_prefix(&format!(
            "http://localhost:7080{}",
            havn_engine::builds::HOOK_PATH
        ))
        .unwrap()
        .to_owned();
    h.press("I have copied it");
    assert!(!h.text().contains(&secret), "it is shown only once");

    let ignored = h
        .world
        .engine
        .hook(&secret, Some("feature"), "203.0.113.9")
        .unwrap()
        .unwrap();
    assert_eq!(
        ignored.note.as_deref(),
        Some("A push to feature is not deployed: shop deploys main.")
    );
    assert!(h.world.data().deploys.is_empty());

    h.world
        .engine
        .hook(&secret, Some("main"), "203.0.113.9")
        .unwrap()
        .unwrap();
    h.wait(10);
    let deploy = newest_deploy(&h);
    assert_eq!(
        (deploy.by.as_str(), &deploy.state),
        ("Deploy hook", &DeployState::Succeeded)
    );
    let entry = &h
        .world
        .data()
        .audit
        .into_iter()
        .find(|entry| entry.action == "deploy")
        .unwrap();
    assert_eq!(entry.address, "203.0.113.9");

    assert!(
        h.world
            .engine
            .hook("not-the-secret", None, "203.0.113.9")
            .is_none()
    );
    h.press("Make a new address").wait(1);
    assert!(
        h.world.engine.hook(&secret, None, "203.0.113.9").is_none(),
        "the earlier address stops working"
    );
}

fn start_from_repository(h: &mut Harness<Sim>, app: &str) {
    let mut setup = deploys::Setup::new(app);
    setup.source = deploys::Source::Repository;
    setup.repository = REPOSITORY.into();
    setup.on_push = false;
    let start = deploys::Cmd::Start {
        app: app.into(),
        source: setup.source_line(),
        anyway: false,
    };
    for command in [deploys::Cmd::Configure { setup }, start] {
        let done = h.world.engine.execute(&admin(), command.into());
        done.unwrap();
    }
}

#[test]
fn a_late_build_of_a_deleted_app_does_not_reach_the_next_deploy() {
    let (mut h, _) = with_git("git-deleted");
    create(&mut h, "docs");
    start_from_repository(&mut h, "shop");
    // The build of deploy 1 ends in this tick, and is heard of in the next.
    h.wait(1);
    ask(&h, deploys::Cmd::Cancel { id: 1 }).unwrap();
    ask(&h, apps::Cmd::Delete { app: "shop".into() }).unwrap();
    start_from_repository(&mut h, "docs");
    h.wait(10);

    let deploy = newest_deploy(&h);
    assert_eq!((deploy.app.as_str(), deploy.id), ("docs", 2));
    assert_eq!(deploy.state, DeployState::Succeeded, "{:?}", deploy.log);
    let data = h.world.data();
    let release = data.app("docs").unwrap().release(1).unwrap();
    let named = "registry.havn.internal/docs:4f2c1a9e0b7d-2-";
    assert!(release.image.starts_with(named), "{}", release.image);
}

#[test]
fn deploy_numbers_go_on_in_a_state_that_does_not_say_the_next_one() {
    let mut h = shop_live("old-numbers");
    deploy(&mut h, "shop", V2);
    h.wait(12);
    let file = h.world.dir.join("state.json");
    let mut state: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    let next = state["world"]
        .as_object_mut()
        .unwrap()
        .remove("next_deploy");
    assert_eq!(next, Some(3.into()));
    std::fs::write(&file, serde_json::to_vec(&state).unwrap()).unwrap();

    let Harness { world, .. } = h;
    let mut h = world.restart(true).harness(Route::Apps);
    deploy(&mut h, "shop", V1);
    assert_eq!(newest_deploy(&h).id, 3);
}

/// A Git host that never answers. Whoever asks it holds on to `asking`.
#[derive(Debug)]
struct SilentGit {
    asking: Arc<()>,
}

#[async_trait::async_trait]
impl havn_engine::GitRemote for SilentGit {
    async fn head(&self, _: &str, _: &str, _: Option<&str>) -> Result<String, String> {
        let _asking = Arc::clone(&self.asking);
        std::future::pending().await
    }

    fn archive(&self, _: &str, _: &str, _: &str, _: Option<&str>) -> havn_engine::builds::Pieces {
        unreachable!("it never said which commit")
    }
}

#[tokio::test]
async fn cancelling_a_deploy_stops_its_build() {
    use havn_engine::{Config, Engine, Settle, SystemClock};
    use havn_runtime_mock::MockRuntime;

    let asking = Arc::new(());
    let mut config = Config::new("local");
    config.settle = Settle::Background;
    config.host = havn_engine::Host::new(support::Unreadable);
    config.git = Some(Arc::new(SilentGit {
        asking: Arc::clone(&asking),
    }));
    let runtime = Arc::new(MockRuntime::default());
    let engine = Engine::start(runtime, Arc::new(SystemClock), config)
        .await
        .unwrap();
    let mut setup = deploys::Setup::new("shop");
    setup.source = deploys::Source::Repository;
    setup.repository = REPOSITORY.into();
    setup.on_push = false;
    let source = setup.source_line();
    let commands: [Command; 3] = [
        apps::Cmd::Create {
            name: "shop".into(),
        }
        .into(),
        deploys::Cmd::Configure { setup }.into(),
        deploys::Cmd::Start {
            app: "shop".into(),
            source,
            anyway: false,
        }
        .into(),
    ];
    for command in commands {
        engine.execute(&admin(), command).unwrap();
    }
    let idle = Arc::strong_count(&asking);
    engine.tick().await;
    tokio::task::yield_now().await;
    assert_eq!(Arc::strong_count(&asking), idle + 1);

    engine
        .execute(&admin(), deploys::Cmd::Cancel { id: 1 }.into())
        .unwrap();
    engine.tick().await;
    tokio::task::yield_now().await;
    assert_eq!(Arc::strong_count(&asking), idle, "the build goes on");
}

#[test]
fn only_the_newest_deploys_keep_their_log() {
    let mut h = fresh("old-logs");
    create(&mut h, "shop");
    let run = |h: &Harness<Sim>, command: deploys::Cmd| {
        h.world.engine.execute(&admin(), command.into()).unwrap();
    };
    for id in 1..=22 {
        run(
            &h,
            deploys::Cmd::Start {
                app: "shop".into(),
                source: format!("image {V1}"),
                anyway: false,
            },
        );
        run(&h, deploys::Cmd::Cancel { id });
    }
    let data = h.world.data();
    assert_eq!(data.deploys.len(), 22, "the deploys themselves stay");
    let log = |id| &data.deploy("shop", id).unwrap().log;
    for id in 1..=2 {
        let lines: Vec<&str> = log(id).iter().map(|line| line.text.as_str()).collect();
        assert_eq!(
            lines,
            ["This log is no longer kept. Havn keeps the logs of each app's newest 20 deploys."]
        );
    }
    for id in 3..=22 {
        assert!(log(id).len() > 1, "deploy {id}: {:?}", log(id));
    }
    h.open(Route::Deploy("shop".into(), 1)).wait(1);
    assert!(h.sees("This log is no longer kept."), "{}", h.text());
}

#[test]
fn whoever_deploys_is_told_that_the_built_image_will_wait_for_a_second_admin() {
    let (mut h, _) = with_git("git-second-admin");
    from_repository(&mut h, REPOSITORY, false);
    let rule = system::Cmd::SetRule {
        rule: system::Rule::SecondAdmin,
        on: true,
    };
    h.world.engine.execute(&admin(), rule.into()).unwrap();
    let start = deploys::Cmd::Start {
        app: "shop".into(),
        source: format!("git {REPOSITORY} main"),
        anyway: false,
    };
    let receipt = h.world.engine.execute(&admin(), start.into()).unwrap();
    assert_eq!(
        receipt.note.as_deref(),
        Some(
            "Deploy 1 of shop started. It waits for a second admin to approve it before anything goes live."
        )
    );
    h.wait(5);
    assert_eq!(newest_deploy(&h).state, DeployState::WaitingForApproval);
}

#[test]
fn a_repository_token_stays_with_the_server_it_was_given_for() {
    let (mut h, git) = with_git("git-moved");
    from_repository(&mut h, REPOSITORY, false);
    let give = deploys::Cmd::SetToken {
        app: "shop".into(),
        token: "ghp_s3cret".into(),
    };
    h.world.engine.execute(&admin(), give.into()).unwrap();
    let configure = |h: &Harness<Sim>, repository: &str| {
        let mut setup = h.world.data().work.setup("shop");
        setup.repository = repository.into();
        let command = deploys::Cmd::Configure { setup };
        let receipt = h.world.engine.execute(&admin(), command.into()).unwrap();
        receipt.note.unwrap()
    };
    let saved = "Saved. It applies from the next deploy.";

    assert_eq!(configure(&h, "https://github.com/acme/store"), saved);
    assert!(
        h.world.data().work.upstream("shop").token,
        "the same server"
    );

    // Another port is another server.
    assert_eq!(
        configure(&h, "https://github.com:8443/acme/store"),
        format!(
            "{saved} The repository's token was for another server, so it was removed. Give one for this server if the repository is private."
        )
    );
    assert!(!h.world.data().work.upstream("shop").token);
    h.open(Route::App("shop".into(), AppTab::Deploy))
        .press("Deploy now")
        .wait(3);
    assert_eq!(git.tokens.lock().unwrap().last(), Some(&None));
    assert_eq!(configure(&h, REPOSITORY), saved, "there is none to remove");
}

#[test]
fn object_storage_that_is_off_is_refused_and_changes_nothing() {
    let h = fresh("not-available");
    let outcome = h.world.engine.execute(
        &admin(),
        Command::Storage(storage::Cmd::CreateBucket {
            name: "uploads".into(),
        }),
    );
    let refusal = outcome.unwrap_err();
    assert_eq!(refusal.why, Why::Refused);
    assert!(
        refusal
            .message
            .contains("Object storage is off on this server."),
        "{}",
        refusal.message
    );
    let data = h.world.data();
    assert!(data.storage.buckets.is_empty());
    assert_eq!(data.audit[0].action, "create_bucket");
}

#[test]
fn the_snapshot_crosses_the_wire_unchanged() {
    let h = shop_live("wire");
    let data = h.world.data();
    let json = serde_json::to_value(&data).unwrap();
    let back: havn_ui_contract::data::Snapshot = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(serde_json::to_value(&back).unwrap(), json);
}

#[test]
fn every_page_reads_honestly_on_a_real_installation() {
    use havn_ui_core::route::{AdminTab, AttentionTab};
    let mut h = shop_live("every-page");
    let mut routes = vec![
        Route::Fleet,
        Route::Node("local".into()),
        Route::Apps,
        Route::Deploy("shop".into(), 1),
        Route::Container("shop-web-r1-0".into()),
        Route::Databases,
        Route::DatabaseNew(None),
        Route::Storage,
        Route::Analytics,
        Route::Account,
    ];
    routes.extend(AppTab::ALL.map(|tab| Route::App("shop".into(), tab)));
    routes.extend(AdminTab::ALL.map(Route::Admin));
    routes.extend(AttentionTab::ALL.map(Route::Attention));
    let mut problems = Vec::new();
    for route in routes {
        h.open(route.clone());
        assert!(!h.frame().page.missing, "{} shows nothing", route.path());
        problems.extend(h.problems().into_iter().map(|problem| problem.to_string()));
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn traffic_survives_json_save_and_restart() {
    let h = shop_live("traffic-save");
    let engine = &h.world.engine;
    engine.record_traffic(vec![havn_types::routing::TrafficMinute {
        app: "shop".into(),
        minute: h.world.data().now,
        requests: 12,
        errors: 1,
        p50_ms: 10,
        p95_ms: 20,
        p99_ms: 30,
    }]);
    engine.save().unwrap();
    let after = h.world.restart(true).data();
    assert_eq!(after.analytics.traffic[0].requests, 12);
}

#[test]
fn a_blocked_save_reports_unsaved_changes_and_recovers() {
    let mut h = fresh("blocked-save");
    let blocked = h.world.dir.join("state.json.partial");
    std::fs::create_dir(&blocked).unwrap();
    let result = h.world.engine.execute(
        &admin(),
        Command::Apps(apps::Cmd::Create {
            name: "shop".into(),
        }),
    );
    assert_eq!(result.unwrap_err().why, Why::Failed);
    assert!(h.world.data().capabilities.save_failed);
    std::fs::remove_dir(blocked).unwrap();
    h.wait(6);
    assert!(!h.world.data().capabilities.save_failed);
    assert!(h.world.restart(true).data().app("shop").is_some());
}

#[test]
fn commands_given_at_once_are_all_saved_and_logged_once_and_in_order() {
    let h = fresh("at-once");
    let blocked = h.world.dir.join("state.json.partial");
    let create_at_once = |round: &str| -> Vec<Outcome> {
        std::thread::scope(|threads| {
            let started: Vec<_> = (0..8)
                .map(|index| {
                    let command = apps::Cmd::Create {
                        name: format!("{round}-{index}"),
                    };
                    let engine = &h.world.engine;
                    threads.spawn(move || engine.execute(&admin(), command.into()))
                })
                .collect();
            started.into_iter().map(|t| t.join().unwrap()).collect()
        })
    };
    assert!(create_at_once("first").iter().all(Result::is_ok));
    // Every answer came after its own change was on disk.
    let state = std::fs::read_to_string(h.world.dir.join("state.json")).unwrap();
    for index in 0..8 {
        assert!(state.contains(&format!("first-{index}")));
    }

    std::fs::create_dir(&blocked).unwrap();
    assert!(create_at_once("unsaved").iter().all(Result::is_err));
    assert_eq!(h.world.data().capabilities.audit_backlog, 8);
    std::fs::remove_dir(&blocked).unwrap();
    assert!(create_at_once("last").iter().all(Result::is_ok));
    assert_eq!(h.world.data().capabilities.audit_backlog, 0);

    let log = std::fs::read_to_string(h.world.dir.join("audit.jsonl")).unwrap();
    let ids: Vec<u64> = log
        .lines()
        .map(|line| {
            let entry: serde_json::Value = serde_json::from_str(line).unwrap();
            entry["id"].as_u64().unwrap()
        })
        .collect();
    assert_eq!(ids, (1..=24).collect::<Vec<u64>>());
    assert_eq!(h.world.restart(true).data().apps.len(), 24);
}

#[test]
fn audit_backlog_survives_restart_and_a_torn_append() {
    let h = fresh("audit-replay");
    let path = h.world.dir.join("audit.jsonl");
    std::fs::create_dir(&path).unwrap();
    for name in ["shop", "market"] {
        h.world
            .engine
            .execute(
                &admin(),
                Command::Apps(apps::Cmd::Create { name: name.into() }),
            )
            .unwrap();
    }
    let snapshot = h.world.data();
    assert_eq!(snapshot.capabilities.audit_backlog, 2);
    assert!(snapshot.capabilities.last_saved.is_some());
    let restarted = h.world.restart(true);
    assert_eq!(restarted.data().capabilities.audit_backlog, 2);
    std::fs::remove_dir(&path).unwrap();
    let mut lines = serde_json::to_vec(&snapshot.audit[1]).unwrap();
    lines.extend_from_slice(b"\n{\"who\":\"\xc3");
    std::fs::write(&path, lines).unwrap();
    let sim = restarted.restart(true).restart(true);
    let after = sim.data();
    assert!(after.app("market").is_some());
    assert_eq!(
        serde_json::to_value(after.audit).unwrap(),
        serde_json::to_value(snapshot.audit).unwrap()
    );
    assert_eq!(after.capabilities.audit_backlog, 0);
    assert!(!after.capabilities.audit_pending);
}

#[test]
fn domains_and_system_follow_the_actual_proxy_table() {
    use havn_ui_core::route::AdminTab;

    let mut h = shop_live("proxy-off");
    h.open(Route::App("shop".into(), AppTab::Domains));
    assert!(h.sees("Proxy off"), "{}", h.text());
    h.open(Route::Deploy("shop".into(), 1));
    assert!(h.sees("Proxy off"), "{}", h.text());
    assert!(!h.sees("serves as soon as it is healthy"));
    h.open(Route::App("shop".into(), AppTab::Deploy));
    assert!(!h.sees("moves visitors over"));
    h.open(Route::Admin(AdminTab::System));
    for label in [
        "Last successful save",
        "Audit entries waiting",
        "Reverse proxy",
        "HTTP readiness checks",
    ] {
        assert!(h.sees(label), "{}", h.text());
    }

    for (test, upstream, expected) in [
        ("no-endpoint", None, "No ready targets"),
        (
            "with-endpoint",
            Some("127.0.0.1:9999".parse().unwrap()),
            "1 proxy target",
        ),
    ] {
        let mut h = Sim::start_with(&fresh_dir(test), |cfg| {
            cfg.proxy = true;
            cfg.dev_upstream = upstream;
        })
        .harness(Route::Apps);
        create(&mut h, "shop");
        deploy(&mut h, "shop", V1);
        h.wait(10);
        h.open(Route::App("shop".into(), AppTab::Domains));
        assert!(h.sees(expected), "{}", h.text());
    }
}

#[test]
fn slow_host_surveys_do_not_block_ticks_or_stack_up() {
    use havn_engine::host::{HostLoad, HostSurvey};
    use havn_engine::{Host, HostProbe, Settle};
    use std::sync::{Mutex, mpsc};
    use std::time::Duration;

    struct Slow {
        started: mpsc::Sender<()>,
        release: Mutex<mpsc::Receiver<()>>,
    }
    impl HostProbe for Slow {
        fn load(&self) -> Option<HostLoad> {
            self.started.send(()).unwrap();
            None
        }
        fn survey(&self) -> Option<HostSurvey> {
            self.release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(10))
                .unwrap();
            None
        }
    }
    let (started, starts) = mpsc::channel();
    let (release, resume) = mpsc::channel();
    let mut sim = Sim::start_with(&fresh_dir("slow-host"), |cfg| {
        cfg.settle = Settle::Background;
        cfg.host = Host::new(Slow {
            started,
            release: Mutex::new(resume),
        });
    });
    starts.recv_timeout(Duration::from_secs(5)).unwrap();
    sim.pass(15);
    assert!(starts.try_recv().is_err());
    release.send(()).unwrap();
}

#[test]
fn a_failed_state_rename_cannot_commit_a_phantom_audit_entry() {
    let mut h = fresh("rename-blocked");
    create(&mut h, "shop");
    let state = h.world.dir.join("state.json");
    let previous = h.world.dir.join("saved-for-test");
    let log = h.world.dir.join("audit.jsonl");
    let before = std::fs::read(&log).unwrap();
    let last_saved = h.world.data().capabilities.last_saved;
    std::fs::rename(&state, &previous).unwrap();
    std::fs::create_dir(&state).unwrap();
    let result = h.world.engine.execute(
        &admin(),
        Command::Apps(apps::Cmd::Create {
            name: "uncommitted".into(),
        }),
    );
    assert_eq!(result.unwrap_err().why, Why::Failed);
    assert_eq!(h.world.data().capabilities.last_saved, last_saved);
    assert_eq!(std::fs::read(&log).unwrap(), before);
    std::fs::remove_dir(&state).unwrap();
    std::fs::rename(&previous, &state).unwrap();
    let sim = h.world.restart(true);
    assert!(sim.data().app("shop").is_some());
    assert!(sim.data().app("uncommitted").is_none());
    assert_eq!(std::fs::read(log).unwrap(), before);
}

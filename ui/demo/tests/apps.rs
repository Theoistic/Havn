//! Flows around apps: creating one, scaling, rolling back, and the things
//! that go wrong on the way.

#![allow(clippy::unwrap_used)]

use havn_ui_core::Route;
use havn_ui_core::data::apps::Cmd;
use havn_ui_core::data::cluster::ContainerState;
use havn_ui_core::data::{Command, deploys};
use havn_ui_core::route::AppTab;
use havn_ui_demo::{Harness, Scenario, World};

#[test]
fn creating_an_app_lands_on_its_page() {
    let mut h = Harness::at(Route::Apps);
    h.press("New app")
        .type_into("Name", "billing")
        .press("Create app");
    assert_eq!(
        h.sent(),
        vec![Command::Apps(Cmd::Create {
            name: "billing".into(),
        })]
    );
    h.wait(1);
    assert_eq!(h.ui.route, Route::app("billing"));
    assert!(h.sees("Nothing deployed yet"), "{}", h.text());
    assert!(h.problems().is_empty(), "{:?}", h.problems());
}

#[test]
fn a_bad_name_is_called_out_and_nothing_is_sent() {
    let mut h = Harness::at(Route::Apps);
    h.press("New app");
    assert!(
        !h.sees("must"),
        "nothing is called out before anything is typed"
    );
    h.type_into("Name", "Not valid!").press("Create app");
    assert!(h.sent().is_empty());
    assert!(h.frame().page.dialog.is_none());
    let text = h.text();
    assert!(
        text.contains("not-valid!") || text.to_lowercase().contains("letters"),
        "{text}"
    );
}

#[test]
fn capitals_are_lowered_and_an_empty_name_is_called_out_only_after_trying() {
    let mut h = Harness::at(Route::Apps);
    h.press("New app").type_into("Name", "  Billing ");
    h.press("Create app");
    assert_eq!(
        h.sent(),
        vec![Command::Apps(Cmd::Create {
            name: "billing".into(),
        })]
    );

    let mut h = Harness::at(Route::Apps);
    h.press("New app").press("Create app");
    assert!(h.sent().is_empty());
    let field = h.frame();
    let mut error = None;
    field.walk(&mut |part| {
        if let havn_ui_core::kit::Part::Field(f) = part
            && f.label == "Name"
        {
            error = f.error.clone();
        }
    });
    assert!(
        error.is_some(),
        "an empty name is an error once Create was pressed"
    );
}

#[test]
fn a_name_someone_else_just_took_is_refused_at_the_field() {
    let mut h = Harness::at(Route::Apps);
    h.press("New app")
        .type_into("Name", "billing")
        .press("Create app");
    // A colleague creates the same app before the request arrives.
    let mut theirs = Harness::with(h.world.clone(), Route::Apps);
    theirs
        .press("New app")
        .type_into("Name", "billing")
        .press("Create app")
        .wait(1);
    h.world = theirs.world;
    h.wait(1);
    assert_eq!(h.ui.route, Route::Apps, "the form stays open");
    assert!(h.sees("already an app called billing"), "{}", h.text());
}

#[test]
fn scaling_up_shows_the_replica_starting_and_then_running() {
    let mut h = Harness::at(Route::app("shop"));
    h.press_in("web", "More").wait(1);
    assert!(h.sees("3 running, 1 starting"), "{}", h.text());
    h.wait(4);
    assert!(h.sees("4 running"), "{}", h.text());
    assert!(!h.sees("starting"));
}

#[test]
fn scaling_down_lets_the_replica_finish_its_requests() {
    let mut h = Harness::at(Route::app("shop"));
    h.press_in("web", "Fewer").wait(1);
    assert!(
        h.sees("2 running, 1 stopping, finishing their requests"),
        "{}",
        h.text()
    );
    h.wait(4);
    assert!(!h.sees("stopping"));
}

#[test]
fn a_replica_that_fits_nowhere_is_refused_with_each_server_and_why() {
    let mut h = Harness::at(Route::app("reports"));
    h.press_in("web", "More").wait(1);
    let text = h.text();
    assert!(
        text.contains("No server has room for another web of reports"),
        "{text}"
    );
    for server in ["tor-1", "tor-2", "win-1"] {
        assert!(text.contains(server), "{server} is named: {text}");
    }
    assert!(text.contains("Nothing that runs was touched"));
    assert_eq!(
        h.world.data.app("reports").unwrap().processes[0].replicas,
        1
    );
}

#[test]
fn the_bounds_stop_the_stepper_and_say_where_to_change_them() {
    let h = Harness::at(Route::app("crm-sync"));
    let fewer = h.button("Fewer").unwrap();
    assert!(!fewer.is_enabled());
    assert!(format!("{:?}", fewer.ready).contains("fewest allowed"));
}

#[test]
fn rolling_back_asks_first_and_says_what_does_not_go_back() {
    let mut h = Harness::at(Route::app("booking-api"));
    h.press_in("13", "Roll back");
    assert!(h.sent().is_empty(), "asking sends nothing");
    assert!(h.sees("Roll back booking-api to v13?"));
    assert!(h.sees("Migrations that ran since are not undone"));
    h.press("Cancel");
    assert!(h.frame().page.dialog.is_none());

    h.press_in("13", "Roll back").press("Roll back to v13");
    assert_eq!(
        h.sent(),
        vec![Command::Apps(Cmd::Rollback {
            app: "booking-api".into(),
            to: 13
        })]
    );
    h.wait(1);
    assert!(h.sees("Deploy 42 of v15"), "{}", h.text());
    h.wait(30);
    let app = h.world.data.app("booking-api").unwrap();
    assert_eq!(app.live, Some(15));
    assert!(h.sees("v15 is live"), "{}", h.text());
    assert!(
        h.world
            .data
            .cluster
            .of_app("booking-api")
            .all(|c| c.release == 15)
    );
}

#[test]
fn while_a_deploy_runs_nothing_is_scaled_and_a_rollback_waits() {
    let mut h = Harness::at(Route::app("booking-api"));
    h.happen(Scenario::ColleaguePushes("booking-api".into()))
        .wait(1);
    assert!(h.sees("Deploy 42 of v15 is running"), "{}", h.text());
    assert!(!h.button("More").unwrap().is_enabled());
    h.press_in("13", "Roll back");
    assert!(h.sees("It begins once deploy 42 has ended"), "{}", h.text());
    h.press("Roll back to v13").wait(1);
    assert!(h.sees("It waits its turn."), "{}", h.text());
    h.wait(60);
    assert!(h.sees("v16 is live"), "{}", h.text());
}

#[test]
fn an_app_deleted_by_someone_else_becomes_a_page_that_says_so() {
    let mut h = Harness::at(Route::app("docs"));
    h.happen(Scenario::ColleagueDeletes("docs".into())).wait(1);
    assert!(h.frame().page.missing);
    assert!(h.sees("There is no app called docs"));
    assert!(h.sees("deleted or renamed"));
    // Its containers are let go, not left behind.
    h.wait(5);
    assert_eq!(h.world.data.cluster.of_app("docs").count(), 0);
}

#[test]
fn a_question_about_one_app_never_shows_on_another() {
    let mut h = Harness::at(Route::app("shop"));
    h.press("Stop the app");
    assert!(h.sees("Stop shop?"));
    h.open(Route::app("docs"));
    assert!(h.frame().page.dialog.is_none());
}

#[test]
fn stopping_and_starting_an_app() {
    let mut h = Harness::at(Route::app("docs"));
    h.press("Stop the app")
        .press_in_dialog("Stop the app")
        .wait(5);
    assert_eq!(h.world.data.cluster.of_app("docs").count(), 0);
    assert!(h.sees("Stopped"));
    assert!(!h.button("More").unwrap().is_enabled());
    h.press("Start the app").wait(5);
    assert!(h.sees("1 running"), "{}", h.text());
}

#[test]
fn a_failed_deploy_leaves_the_live_release_alone_and_says_so() {
    let mut h = Harness::at(Route::app("shop"));
    h.happen(Scenario::NextDeploy(havn_ui_demo::Plan::HealthCheckFails));
    h.happen(Scenario::ColleaguePushes("shop".into())).wait(40);
    let app = h.world.data.app("shop").unwrap();
    assert_eq!(app.live, Some(31));
    let deploy = &h.world.data.deploys[0];
    assert!(matches!(deploy.state, deploys::DeployState::Failed { .. }));
    assert!(h.sees("The last deploy failed"), "{}", h.text());
    assert!(h.sees("Current release is v31."));
    assert!(h.world.data.cluster.of_app("shop").all(|c| c.release == 31));
}

#[test]
fn an_app_that_was_never_deployed_says_how_to_deploy() {
    let h = Harness::at(Route::app("status-page"));
    assert!(h.sees("Nothing deployed yet"));
    assert!(h.sees("havn deploy status-page --image <image>"));
    assert!(h.problems().is_empty(), "{:?}", h.problems());
}

#[test]
fn every_app_page_of_the_seeded_cluster_is_sound() {
    let world = World::seeded();
    for app in &world.data.apps {
        for tab in AppTab::ALL {
            let h = Harness::with(world.clone(), Route::App(app.name.clone(), tab));
            assert!(
                h.problems().is_empty(),
                "{}",
                h.problems()
                    .iter()
                    .map(|p| p.to_string())
                    .collect::<Vec<_>>()
                    .join("\n")
            );
        }
    }
}

#[test]
fn a_container_keeps_its_memory_until_it_is_gone() {
    let mut data = World::seeded().data;
    let node = data.cluster.nodes[0].clone();
    let before = data.cluster.free_memory(&node, &data.databases);
    // One that exited is started again; one that is stopping still runs.
    for state in [ContainerState::Exited, ContainerState::Stopping] {
        for container in &mut data.cluster.containers {
            container.state = state;
        }
        let free = data.cluster.free_memory(&node, &data.databases);
        assert_eq!(free, before, "{state:?}");
    }
    data.cluster.containers.clear();
    assert!(data.cluster.free_memory(&node, &data.databases) > before);
}

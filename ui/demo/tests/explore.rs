//! Pressing everything. Each test starts somewhere, lets the harness do
//! whatever can be done from there, and fails with the steps that led to
//! each thing that broke a rule.

use havn_ui_core::Route;
use havn_ui_core::route::AttentionTab;
use havn_ui_core::route::{AdminTab, AppTab};
use havn_ui_demo::{Harness, Scenario, World};

fn clean(name: &str, harness: &Harness, states: usize, depth: usize) {
    let report = harness.explore(states, depth);
    assert!(
        report.problems.is_empty(),
        "{name}: {} problems in {} screens, {} steps:\n{}",
        report.problems.len(),
        report.states,
        report.steps,
        report.list()
    );
    assert!(report.states > 1, "{name}: nothing could be done");
}

#[test]
fn from_the_fleet() {
    clean("fleet", &Harness::new(), 250, 3);
}

#[test]
fn from_the_apps_list() {
    clean("apps", &Harness::at(Route::Apps), 300, 4);
}

#[test]
fn from_an_app() {
    clean(
        "booking-api",
        &Harness::at(Route::app("booking-api")),
        300,
        4,
    );
    clean("reports", &Harness::at(Route::app("reports")), 150, 3);
    clean(
        "status-page",
        &Harness::at(Route::app("status-page")),
        100,
        3,
    );
    clean(
        "legacy-export",
        &Harness::at(Route::app("legacy-export")),
        100,
        3,
    );
}

fn from_each(starts: impl IntoIterator<Item = Route>) {
    for route in starts {
        clean(&route.path(), &Harness::at(route.clone()), 120, 3);
    }
}

#[test]
fn from_the_pages_about_everything() {
    from_each([
        Route::Databases,
        Route::DatabaseNew(None),
        Route::Storage,
        Route::Volume("reports-var-cache-reports".into()),
        Route::Analytics,
        Route::Account,
    ]);
    from_each(AttentionTab::ALL.map(Route::Attention));
}

#[test]
fn from_the_admin_pages() {
    from_each(AdminTab::ALL.map(Route::Admin));
}

#[test]
fn from_the_pages_of_an_app() {
    from_each(AppTab::ALL.map(|tab| Route::App("shop".into(), tab)));
}

#[test]
fn from_a_server_a_container_and_a_deploy() {
    from_each([
        Route::Node("tor-1".into()),
        Route::Node("win-1".into()),
        Route::Container("shop-web-r31-0".into()),
        Route::Deploy("booking-api".into(), 41),
        Route::Deploy("crm-sync".into(), 40),
    ]);
}

#[test]
fn on_a_bad_day() {
    for (name, scenario) in [
        (
            "a silent server",
            Scenario::NodeStopsReporting("tor-2".into()),
        ),
        ("no connection", Scenario::ConnectionLost),
        ("an ended session", Scenario::SessionEnds),
        ("a load spike", Scenario::LoadSpike("shop".into())),
    ] {
        for route in [
            Route::Fleet,
            Route::Apps,
            Route::app("shop"),
            Route::app("reports"),
        ] {
            let mut harness = Harness::at(route.clone());
            harness.happen(scenario.clone()).wait(2);
            clean(&format!("{name} at {}", route.path()), &harness, 120, 3);
        }
    }
}

#[test]
fn on_the_first_day() {
    for route in [
        Route::Fleet,
        Route::Apps,
        Route::Attention(AttentionTab::Now),
        Route::Databases,
        Route::Analytics,
    ] {
        clean(
            &format!("first run at {}", route.path()),
            &Harness::with(World::first_run(), route),
            120,
            4,
        );
    }
}

/// Guards the guard: an exploration that reaches nothing would pass every
/// test above without checking anything.
#[test]
fn exploring_really_does_things() {
    let apps = Harness::at(Route::Apps).explore(300, 4);
    println!(
        "apps: {} screens, {} steps, sent {:?}, opened {} places",
        apps.states,
        apps.steps,
        apps.commands,
        apps.places.len()
    );
    assert!(apps.commands.contains("create_app"), "{:?}", apps.commands);
    assert!(apps.places.len() > 5, "{:?}", apps.places);

    let app = Harness::at(Route::app("booking-api")).explore(400, 4);
    println!(
        "app: {} screens, {} steps, sent {:?}, opened {} places",
        app.states,
        app.steps,
        app.commands,
        app.places.len()
    );
    for command in ["scale_process", "rollback", "restart_process", "stop_app"] {
        assert!(
            app.commands.contains(command),
            "{command} was never sent: {:?}",
            app.commands
        );
    }

    let stopped = Harness::at(Route::app("legacy-export")).explore(100, 3);
    assert!(
        stopped.commands.contains("start_app"),
        "{:?}",
        stopped.commands
    );
}

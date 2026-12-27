//! Every page, in every situation.
//!
//! The crawler follows every link to every page that can be reached and
//! checks each against the rules that hold everywhere. It runs once for
//! each thing the simulated cluster can be made to do, so a new screen or
//! a new way for things to go wrong is covered without a new test.

use havn_ui_core::Route;
use havn_ui_demo::{Harness, Scenario, World};

fn sound(name: &str, harness: &Harness) -> usize {
    let report = harness.crawl();
    assert!(
        report.problems.is_empty(),
        "{name}: {} problems on {} pages:\n{}",
        report.problems.len(),
        report.states,
        report.list()
    );
    report.states
}

#[test]
fn on_a_normal_day() {
    let pages = sound("a normal day", &Harness::new());
    assert!(
        pages > 60,
        "only {pages} pages were reached: is something not linked?"
    );
}

#[test]
fn on_the_first_day() {
    let pages = sound(
        "the first day",
        &Harness::with(World::first_run(), Route::Fleet),
    );
    assert!(pages > 15, "only {pages} pages were reached");
}

/// Every fourth situation the cluster can be put in, from `first` on: four
/// tests share them, to run side by side.
fn in_every_situation(first: usize) {
    for (label, scenario) in Scenario::menu().into_iter().skip(first).step_by(4) {
        let mut harness = Harness::new();
        harness.happen(scenario.clone()).wait(3);
        sound(label, &harness);
        // And once it has gone on for a while.
        harness.wait(120);
        sound(&format!("{label}, two minutes on"), &harness);
    }
}

#[test]
fn in_every_situation_first_quarter() {
    in_every_situation(0);
}

#[test]
fn in_every_situation_second_quarter() {
    in_every_situation(1);
}

#[test]
fn in_every_situation_third_quarter() {
    in_every_situation(2);
}

#[test]
fn in_every_situation_last_quarter() {
    in_every_situation(3);
}

#[test]
fn with_several_things_wrong_at_once() {
    let mut harness = Harness::new();
    for scenario in [
        Scenario::NodeStopsReporting("tor-2".into()),
        Scenario::NextDeploy(havn_ui_demo::Plan::HealthCheckFails),
        Scenario::ColleaguePushes("shop".into()),
        Scenario::ColleagueDeletes("docs".into()),
        Scenario::LoadSpike("booking-api".into()),
    ] {
        harness.happen(scenario);
    }
    harness.wait(60);
    sound("several things wrong", &harness);
    harness.happen(Scenario::ConnectionLost).wait(5);
    sound("several things wrong and no connection", &harness);
}

#[test]
fn nobody_signed_in_sees_only_the_sign_in_page() {
    use havn_ui_core::data::{Backend, Command, session};
    let mut harness = Harness::new();
    harness
        .world
        .submit(0, Command::Session(session::Cmd::SignOut));
    harness.wait(1);
    for route in [
        Route::Fleet,
        Route::Apps,
        Route::app("shop"),
        Route::Account,
    ] {
        harness.open(route.clone());
        let frame = harness.frame();
        assert!(!frame.chrome, "{} shows the menu to nobody", route.path());
        assert_eq!(
            harness.ui.route, route,
            "the address is kept for after signing in"
        );
    }
}

/// The website's documentation links to pages of the simulated cluster, as
/// in `[the deploy page](demo:/apps/shop/deploy)`.
#[test]
fn where_the_documentation_links_to() {
    let docs = concat!(env!("CARGO_MANIFEST_DIR"), "/../../website/docs");
    let mut links = 0;
    for file in std::fs::read_dir(docs).unwrap() {
        let file = file.unwrap().path();
        let markdown = std::fs::read_to_string(&file).unwrap();
        for link in markdown.split("](demo:").skip(1) {
            let path = link.split(')').next().unwrap_or_default();
            let harness = Harness::with(World::seeded(), Route::parse(path));
            assert!(
                !harness.frame().page.missing,
                "{}: there is no {path} in the demo",
                file.display()
            );
            links += 1;
        }
    }
    assert!(links > 0, "no page links to the demo");
}

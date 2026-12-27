//! An app whose old containers stop before the new ones start: the switch,
//! what is said before a deploy, and a deploy that goes through, fails or is
//! cancelled.

use havn_ui_core::data::cluster::ContainerState;
use havn_ui_core::data::databases;

use super::*;

const WARNING: &str =
    "Until the new release is healthy, visitors get an error, or the maintenance page";

/// shop on its Deploy page, set to stop v31 before a new release starts.
fn shop_that_locks() -> Harness {
    let mut h = Harness::at(setup_of("shop"));
    assert!(!h.sees(WARNING));
    h.press("Stop the old containers first").wait(1);
    assert!(h.world.data.config.stops_first("shop"));
    h
}

/// Starts a deploy that goes as `plan` says.
fn deploying(plan: Plan) -> Harness {
    let mut h = shop_that_locks();
    h.happen(Scenario::NextDeploy(plan));
    h.press("Deploy now").wait(1);
    h
}

/// Lets `seconds` pass. At no time are there two releases of shop.
fn wait_alone(h: &mut Harness, seconds: u32) {
    for _ in 0..seconds {
        h.wait(1);
        let containers = h.world.data.cluster.of_app("shop");
        let releases: std::collections::BTreeSet<u32> = containers.map(|c| c.release).collect();
        assert!(releases.len() < 2, "side by side: {releases:?}");
    }
}

/// How many containers of `release` shop runs.
fn running(h: &Harness, release: u32) -> usize {
    let containers = h.world.data.cluster.of_app("shop");
    let running = containers.filter(|c| c.state == ContainerState::Running);
    running.filter(|c| c.release == release).count()
}

/// Waits until deploy 42 is in step `kind`.
fn until(h: &mut Harness, kind: StepKind) {
    for _ in 0..40 {
        if step(h, 42, kind) == StepProgress::Running {
            return;
        }
        wait_alone(h, 1);
    }
    panic!("never in {kind:?}: {}", h.text());
}

#[test]
fn a_person_is_told_before_a_deploy_that_nothing_serves_meanwhile() {
    let mut h = shop_that_locks();
    assert!(
        h.sees("Stops the current release, and then starts"),
        "{}",
        h.text()
    );
    assert!(h.sees(WARNING));
    h.open(Route::app("shop")).press_in("30", "Roll back");
    assert!(h.sees(WARNING), "{}", h.text());
    assert!(problems(&h).is_empty(), "{}", problems(&h));

    // It says so of an app that a new password restarts, too.
    let list = &h.world.data.databases.list;
    let used = list.iter().find(|database| database.is_linked("shop"));
    let name = used.unwrap().name.clone();
    h.open(Route::Database(name)).press("Change the password");
    assert!(
        h.sees("shop stops before its new release starts."),
        "{}",
        h.text()
    );

    h.open(setup_of("shop"))
        .press("Stop the old containers first")
        .wait(1);
    assert!(!h.sees(WARNING), "{}", h.text());
}

#[test]
fn the_old_release_stops_and_the_new_one_goes_live() {
    let mut h = deploying(Plan::Succeeds);
    assert!(h.sees("v31 serves until it is stopped"), "{}", h.text());
    until(&mut h, StepKind::HealthCheck);
    assert!(h.sees("v31 was stopped first."), "{}", h.text());
    assert!(h.sees("There is no traffic to move"));
    assert!(problems(&h).is_empty(), "{}", problems(&h));
    wait_alone(&mut h, 12);
    assert!(h.sees("v32 is live"), "{}", h.text());
    assert_eq!(running(&h, 32), 3);
    let app = h.world.data.app("shop").unwrap();
    assert_eq!(app.live, Some(32));
    assert_eq!(app.release(31).unwrap().state, ReleaseState::Superseded);
}

#[test]
fn a_release_that_fails_gives_way_to_the_old_one() {
    let mut h = deploying(Plan::HealthCheckFails);
    until(&mut h, StepKind::HealthCheck);
    wait_alone(&mut h, 6);
    assert_eq!(step(&h, 42, StepKind::HealthCheck), StepProgress::Failed);
    assert!(h.sees("v31 starts again"), "{}", h.text());
    wait_alone(&mut h, 15);
    assert_eq!(h.world.data.app("shop").unwrap().live, Some(31));
    assert_eq!(running(&h, 31), 3);
    assert!(problems(&h).is_empty(), "{}", problems(&h));

    // One that fails before the old containers stop leaves them alone.
    let mut h = deploying(Plan::ReleaseCommandFails);
    h.wait(20);
    assert_eq!(step(&h, 42, StepKind::ReleaseCommand), StepProgress::Failed);
    assert!(h.sees("v31 still serves"), "{}", h.text());
    assert_eq!(running(&h, 31), 3);
}

#[test]
fn a_cancelled_deploy_gives_way_to_the_old_release() {
    for kind in [StepKind::StopOld, StepKind::Start, StepKind::HealthCheck] {
        let mut h = deploying(Plan::Succeeds);
        until(&mut h, kind);
        h.press("Cancel the deploy");
        assert!(
            h.sees("v31 stays the current release, and starts again."),
            "{}",
            h.text()
        );
        h.press_in_dialog("Cancel the deploy");
        wait_alone(&mut h, 15);
        assert!(h.sees("Cancelled by"), "{}", h.text());
        assert_eq!(running(&h, 31), 3, "cancelled in {kind:?}");
        assert!(problems(&h).is_empty(), "{}", problems(&h));
    }
}

#[test]
fn a_new_password_restarts_the_app_without_two_releases() {
    let mut h = shop_that_locks();
    let list = &h.world.data.databases.list;
    let used = list.iter().find(|database| database.is_linked("shop"));
    let name = used.unwrap().name.clone();
    h.world
        .submit(9_000, databases::Cmd::RotatePassword { name }.into());
    wait_alone(&mut h, 40);
    assert_eq!(running(&h, 31), 3, "{}", h.text());
}

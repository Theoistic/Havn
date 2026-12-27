//! An app whose old containers stop before the new ones start: a deploy that
//! goes through, fails or is cancelled, and a Havn that is killed meanwhile.

use havn_ui_contract::data::deploys::stop_first;

use super::*;

fn set(h: &Harness<Sim>, on: bool) {
    let app = "shop".to_owned();
    ask(h, config::Cmd::SetStopFirst { app, on }).unwrap();
}

/// shop with v1 live, set to stop it before a new release starts.
fn shop_that_locks(test: &str) -> Harness<Sim> {
    let h = shop_live(test);
    set(&h, true);
    h
}

/// The releases of shop that the runtime has a container of, running or not.
fn there(h: &Harness<Sim>) -> Vec<u32> {
    let has = |release: &u32| {
        let found = h.world.mock.labelled("havn.release", &release.to_string());
        !found.is_empty()
    };
    (1..=9).filter(has).collect()
}

/// Lets `seconds` pass. At no time are there two releases of shop.
fn wait_alone(h: &mut Harness<Sim>, seconds: u32) {
    for _ in 0..seconds {
        h.wait(1);
        let there = there(h);
        assert!(there.len() < 2, "side by side: {there:?}");
    }
}

/// The oldest container of `release` is not removed, however often Havn asks.
fn stuck(h: &Harness<Sim>, release: u32, refuse: bool) {
    let found = h.world.mock.labelled("havn.release", &release.to_string());
    h.world.mock.refuse_removal(&found[0], refuse);
}

/// Waits until the new container is there, and the old one is not.
fn new_one_runs(h: &mut Harness<Sim>, release: u32) {
    for _ in 0..10 {
        if there(h) == [release] {
            return;
        }
        wait_alone(h, 1);
    }
    panic!("v{release} never started: {:?}", newest_deploy(h).log);
}

fn lines(deploy: &deploys::Deploy) -> Vec<&str> {
    deploy.log.iter().map(|line| line.text.as_str()).collect()
}

#[test]
fn the_old_release_is_gone_before_the_new_one_starts() {
    let mut h = shop_that_locks("stop-first");
    ask(&h, start(V2)).unwrap();
    wait_alone(&mut h, 15);
    let deploy = newest_deploy(&h);
    assert_eq!(deploy.state, DeployState::Succeeded, "{:?}", deploy.log);
    assert_eq!(
        lines(&deploy)[1..4],
        [
            "Stopping 1 old containers before the new ones start.",
            "Running ghcr.io/acme/shop:2.0.",
            "Starting shop-web-r2-0 on local.",
        ]
    );
    assert_eq!(lines(&deploy).last(), Some(&"v2 is live."));
    let traffic = deploy.step(StepKind::SwitchTraffic).unwrap();
    assert_eq!(
        (traffic.progress, traffic.detail.as_str()),
        (StepProgress::Skipped, stop_first::NO_TRAFFIC)
    );
    assert_eq!(live(&h), Some(2));
    assert_eq!(containers(&h), [(2, ContainerState::Running)]);
    let app = h.world.data().app("shop").cloned().unwrap();
    assert_eq!(app.release(1).unwrap().state, ReleaseState::Superseded);

    // A restart of the live image and new variables are deploys as well.
    let app = "shop".to_owned();
    let change = Change::Set {
        name: "LOG_LEVEL".into(),
        value: "debug".into(),
        secret: false,
    };
    ask(
        &h,
        config::Cmd::Stage {
            app: app.clone(),
            changes: vec![change],
        },
    )
    .unwrap();
    let seen = h.world.data().config.get("shop").staged_rev;
    ask(&h, config::Cmd::Release { app, seen }).unwrap();
    wait_alone(&mut h, 15);
    assert_eq!(live(&h), Some(3));

    // Without the setting they run side by side again.
    set(&h, false);
    ask(&h, start(V1)).unwrap();
    h.wait(3);
    assert_eq!(there(&h), [3, 4]);
}

#[test]
fn a_release_that_fails_gives_way_to_the_old_one() {
    let mut h = shop_that_locks("stop-first-fails");
    ask(&h, start(V2)).unwrap();
    new_one_runs(&mut h, 2);
    h.world.crash("shop-web-r2-0", 1);
    // The new container takes its time to go, and has the files until then.
    stuck(&h, 2, true);
    wait_alone(&mut h, 30);
    let deploy = newest_deploy(&h);
    assert!(
        matches!(deploy.state, DeployState::Failed { .. }),
        "{:?}",
        deploy.state
    );
    assert_eq!(lines(&deploy).last(), Some(&"v1 starts again."));
    assert_eq!(containers(&h), [(2, ContainerState::Stopping)]);
    let alerts = h.world.data().alerts.alerts;
    let mut said = alerts.iter().map(|alert| alert.text.as_str());
    assert!(
        said.any(|text| text.ends_with("v1 was stopped for it, and starts again.")),
        "{alerts:?}"
    );
    stuck(&h, 2, false);
    wait_alone(&mut h, 15);
    assert_eq!(live(&h), Some(1));
    assert_eq!(containers(&h), [(1, ContainerState::Running)]);
}

#[test]
fn a_deploy_can_be_cancelled_while_the_old_release_stops_and_after() {
    let mut h = shop_that_locks("stop-first-cancel");
    stuck(&h, 1, true);
    ask(&h, start(V2)).unwrap();
    wait_alone(&mut h, 5);
    let deploy = newest_deploy(&h);
    assert_eq!(deploy.current().unwrap().kind, StepKind::StopOld);
    let told = ask(&h, deploys::Cmd::Cancel { id: deploy.id }).unwrap();
    assert_eq!(
        told.note.as_deref(),
        Some("Deploy 2 cancelled. The release that was live starts again.")
    );
    stuck(&h, 1, false);
    wait_alone(&mut h, 15);
    assert_eq!(containers(&h), [(1, ContainerState::Running)]);

    ask(&h, start(V2)).unwrap();
    new_one_runs(&mut h, 3);
    let id = newest_deploy(&h).id;
    ask(&h, deploys::Cmd::Cancel { id }).unwrap();
    // The next deploy waits until the one called off is gone.
    ask(&h, start(V2)).unwrap();
    wait_alone(&mut h, 20);
    assert_eq!(live(&h), Some(4));
    assert_eq!(containers(&h), [(4, ContainerState::Running)]);
}

#[test]
fn old_containers_that_do_not_stop_fail_the_deploy() {
    let mut h = shop_that_locks("stop-first-stuck");
    stuck(&h, 1, true);
    ask(&h, start(V2)).unwrap();
    wait_alone(&mut h, 330);
    let deploy = newest_deploy(&h);
    let reason = stop_first::not_stopped(5);
    assert_eq!(deploy.state, DeployState::Failed { reason });
    assert_eq!(live(&h), Some(1));
    stuck(&h, 1, false);
    h.wait(30);
    assert_eq!(containers(&h), [(1, ContainerState::Running)]);
}

#[test]
fn the_old_release_stops_only_for_one_that_has_room() {
    let mut h = shop_that_locks("stop-first-room");
    let limits = |min, memory_mib| config::Cmd::SetProcess {
        app: "shop".into(),
        process: "web".into(),
        min,
        max: 6,
        cpu_millis: 500,
        memory_mib,
    };
    // More than half of the 16 GiB: two of them never fit side by side.
    ask(&h, limits(1, 9 * 1024)).unwrap();
    wait_alone(&mut h, 15);
    ask(&h, limits(1, 10 * 1024)).unwrap();
    wait_alone(&mut h, 15);
    assert_eq!(live(&h), Some(3), "{:?}", newest_deploy(&h).log);
    let refused = ask(&h, limits(2, 10 * 1024)).unwrap_err();
    assert!(
        refused.message.ends_with("Nothing was changed."),
        "{}",
        refused.message
    );

    // The server is closed: v3 runs on, and nothing new can start there.
    let node = "local".to_owned();
    ask(&h, havn_ui_contract::data::nodes::Cmd::Close { node }).unwrap();
    ask(&h, start(V2)).unwrap();
    wait_alone(&mut h, 3);
    let deploy = newest_deploy(&h);
    assert!(
        matches!(deploy.state, DeployState::Failed { .. }),
        "{:?}",
        deploy.state
    );
    let step = |kind| deploy.step(kind).unwrap().clone();
    assert_eq!(step(StepKind::Start).detail, stop_first::NO_ROOM);
    assert_eq!(step(StepKind::StopOld).started, None);
    assert_eq!(containers(&h), [(3, ContainerState::Running)]);
}

#[test]
fn a_stopped_app_has_nothing_to_stop_first() {
    let mut h = shop_that_locks("stop-first-stopped");
    ask(&h, apps::Cmd::Stop { app: "shop".into() }).unwrap();
    h.wait(3);
    ask(&h, start(V2)).unwrap();
    wait_alone(&mut h, 12);
    let deploy = newest_deploy(&h);
    assert_eq!(deploy.state, DeployState::Succeeded, "{:?}", deploy.log);
    let stop = deploy.step(StepKind::StopOld).unwrap();
    assert_eq!(stop.progress, StepProgress::Skipped);
}

/// Havn is killed, and starts again with the containers it left.
fn killed(h: Harness<Sim>) -> Harness<Sim> {
    h.world.restart(true).harness(Route::app("shop"))
}

#[test]
fn a_havn_that_is_killed_meanwhile_carries_on() {
    let mut h = shop_that_locks("stop-first-killed");
    // While the old containers stop, and while the new ones start.
    stuck(&h, 1, true);
    ask(&h, start(V2)).unwrap();
    wait_alone(&mut h, 3);
    let mut h = killed(h);
    wait_alone(&mut h, 3);
    assert_eq!(newest_deploy(&h).current().unwrap().kind, StepKind::StopOld);
    stuck(&h, 1, false);
    new_one_runs(&mut h, 2);
    let mut h = killed(h);
    wait_alone(&mut h, 15);
    assert_eq!(live(&h), Some(2), "{:?}", newest_deploy(&h).log);

    // While a release that failed goes, with nothing else there.
    ask(&h, start(V1)).unwrap();
    new_one_runs(&mut h, 3);
    h.world.crash("shop-web-r3-0", 1);
    stuck(&h, 3, true);
    wait_alone(&mut h, 3);
    let state = newest_deploy(&h).state;
    assert!(matches!(state, DeployState::Failed { .. }), "{state:?}");
    let mut h = killed(h);
    wait_alone(&mut h, 3);
    stuck(&h, 3, false);
    wait_alone(&mut h, 15);
    assert_eq!(live(&h), Some(2));
    assert_eq!(containers(&h), [(2, ContainerState::Running)]);
}

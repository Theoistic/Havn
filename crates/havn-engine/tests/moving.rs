//! Taking work off a server that is one of several: emptying it, giving up on
//! it while it is silent, and removing it, with what each leaves behind.

#![allow(clippy::unwrap_used)]

mod support;

use havn_engine::SERVICE_LABEL;
use havn_engine::observe::{CONTAINER_LABEL, ONCE_LABEL};
use havn_runtime_mock::{ExecReply, MockRuntime};
use havn_types::ContainerId;
use havn_ui_contract::data::audit::Via;
use havn_ui_contract::data::cluster::{Container, ContainerState, NodeState};
use havn_ui_contract::data::deploys::DeployState;
use havn_ui_contract::data::nodes::{Cmd, MOVE_AT_ONCE};
use havn_ui_contract::data::work::{self, RunState};
use havn_ui_contract::data::{Why, apps, config, databases};

use support::servers::{Havn, there};

const FRA: &str = "fra-2";

fn empty() -> Cmd {
    Cmd::Empty { node: FRA.into() }
}

fn remove() -> Cmd {
    Cmd::Remove { node: FRA.into() }
}

fn give_up() -> Cmd {
    Cmd::GiveUpOn { node: FRA.into() }
}

/// How many containers of the shop serve, wherever they are.
fn serving(havn: &Havn) -> usize {
    let containers = havn.data().cluster.containers.into_iter();
    let up = containers.filter(|c| c.app == "shop" && c.state == ContainerState::Running);
    up.count()
}

/// Everything on `mock` that Havn made for an app.
fn all_on(mock: &MockRuntime) -> usize {
    mock.labelled("havn.app", "shop").len()
}

fn on(mock: &MockRuntime, container: &Container) -> Option<ContainerId> {
    mock.labelled(CONTAINER_LABEL, &container.id).pop()
}

/// The shop runs all of its `replicas` on another server, which has joined.
async fn shop_on_fra(test: &str, replicas: u32) -> (Havn, MockRuntime, u64) {
    let havn = Havn::start(test).await;
    let (fra, number) = havn.join(FRA).await;
    havn.run(Cmd::Close {
        node: "local".into(),
    });
    havn.shop(replicas).await;
    assert_eq!(havn.containers(FRA).len(), replicas as usize);
    havn.run(Cmd::Open {
        node: "local".into(),
    });
    (havn, fra, number)
}

#[tokio::test(start_paused = true)]
async fn emptying_a_server_never_leaves_an_app_with_less_than_it_wants() {
    let (havn, fra, _) = shop_on_fra("moving-empty", 5).await;
    havn.run(empty());
    assert_eq!(havn.state(FRA), NodeState::Draining);
    assert_eq!(havn.try_run(empty()).unwrap_err().why, Why::Conflict);
    for _ in 0..60 {
        havn.pass(1).await;
        assert!(serving(&havn) >= 5, "{:?}", havn.data().cluster.containers);
        assert!(all_on(&fra) + all_on(&havn.own) <= 5 + MOVE_AT_ONCE);
    }
    assert_eq!(havn.state(FRA), NodeState::Cordoned, "it stays closed");
    assert_eq!((all_on(&fra), all_on(&havn.own)), (0, 5));
    assert_eq!(havn.containers("local").len(), 5);
    assert_eq!(havn.log(FRA)[0], "Emptied. Nothing runs here now.");
}

#[tokio::test(start_paused = true)]
async fn a_restart_and_a_silence_half_way_do_not_stop_a_server_from_being_emptied() {
    let (havn, fra, _) = shop_on_fra("moving-restart", 5).await;
    havn.run(empty());
    havn.pass(4).await;
    let half_way = havn.containers("local").len();
    assert!((1..5).contains(&half_way), "{half_way}");

    let havn = havn.restart().await;
    havn.pass(20).await;
    assert!(!havn.is_reporting(FRA));
    let number = havn.connect(FRA, &fra);
    havn.pass(3).await;
    assert_eq!(havn.state(FRA), NodeState::Draining);
    havn.disconnect(FRA, number, "gone");
    havn.pass(20).await;
    havn.connect(FRA, &fra);
    havn.pass(60).await;
    assert_eq!(havn.state(FRA), NodeState::Cordoned);
    assert_eq!((all_on(&fra), all_on(&havn.own)), (0, 5));
    assert_eq!(serving(&havn), 5);
}

#[tokio::test(start_paused = true)]
async fn a_container_whose_replacement_fails_stays_where_it_is() {
    let (havn, fra, _) = shop_on_fra("moving-fails", 1).await;
    let old = havn.containers(FRA).remove(0);
    let ran = there(&fra, std::slice::from_ref(&old));
    havn.run(empty());
    havn.pass(2).await;
    let new = havn.containers("local").remove(0);
    havn.own.crash(&on(&havn.own, &new).unwrap(), 3).unwrap();
    havn.pass(20).await;
    assert_eq!(havn.containers(FRA).len(), 1);
    assert_eq!(
        there(&fra, std::slice::from_ref(&old)),
        ran,
        "it was not touched"
    );
    assert_eq!((all_on(&havn.own), serving(&havn)), (0, 1));
    assert_eq!(havn.state(FRA), NodeState::Cordoned);
    let why = format!(
        "its replacement on local did not work: {} exited with code 3",
        new.id
    );
    let log = havn.log(FRA);
    assert_eq!(log[1], format!("{} stays here: {why}.", old.id));
    assert_eq!(
        log[0],
        format!(
            "Emptied as far as possible: 1 container could not move and still runs here: {} ({why}).",
            old.id
        )
    );

    // Asked again, it is tried again.
    havn.run(empty());
    havn.pass(20).await;
    assert_eq!((all_on(&fra), all_on(&havn.own)), (0, 1));
}

#[tokio::test(start_paused = true)]
async fn what_is_tied_to_a_server_is_not_moved_and_is_named() {
    let (havn, fra, _) = shop_on_fra("moving-tied", 2).await;
    havn.database("pg-shop", FRA).await;
    let moves = havn.data().nodes.detail(FRA).unwrap().moves.clone();
    assert!(moves.iter().all(|one| one.to.is_none()), "{moves:?}");
    assert_eq!(havn.data().stays_on(FRA), ["the database pg-shop"]);
    havn.run(empty());
    havn.pass(20).await;
    assert_eq!((all_on(&fra), all_on(&havn.own)), (2, 0));
    let line = &havn.log(FRA)[0];
    for said in [
        "2 containers could not move and still run here",
        "local does not have its database pg-shop",
        "Not moved: the database pg-shop.",
    ] {
        assert!(line.contains(said), "{said}: {line}");
    }
}

/// The page of a server and the command line say it from what Havn worked out
/// before.
#[tokio::test(start_paused = true)]
async fn where_containers_would_go_is_known_as_soon_as_a_server_opens_or_closes() {
    let (havn, _, _) = shop_on_fra("moving-plan", 1).await;
    let node = "local".to_owned();
    let goes_to = |command| {
        havn.run(command);
        let data = havn.data();
        data.nodes.detail(FRA).unwrap().moves[0].to.clone()
    };
    assert_eq!(goes_to(Cmd::Close { node: node.clone() }), None);
    let opened = goes_to(Cmd::Open { node: node.clone() });
    assert_eq!(opened, Some(node));
}

#[tokio::test(start_paused = true)]
async fn opening_a_server_again_calls_off_emptying_and_removing_it() {
    let (havn, fra, _) = shop_on_fra("moving-off", 4).await;
    for command in [empty(), remove()] {
        havn.run(command);
        havn.pass(1).await;
        assert_eq!(havn.state(FRA), NodeState::Draining);
        havn.run(Cmd::Open { node: FRA.into() });
        havn.pass(20).await;
        assert_eq!(havn.state(FRA), NodeState::Ready);
        assert_eq!(all_on(&fra) + all_on(&havn.own), 4, "none is there twice");
        assert_eq!(serving(&havn), 4);
    }
}

#[tokio::test(start_paused = true)]
async fn what_a_silent_server_ran_starts_elsewhere_and_goes_once_that_serves() {
    let (havn, fra, number) = shop_on_fra("moving-give-up", 3).await;
    let refused = havn.try_run(give_up()).unwrap_err();
    assert_eq!(refused.why, Why::Conflict, "{}", refused.message);
    havn.disconnect(FRA, number, "gone");
    havn.pass(5).await;
    assert_eq!(havn.states(FRA), [ContainerState::Unknown]);
    assert_eq!(all_on(&havn.own), 0, "nobody decides that but a person");
    let before = havn.containers(FRA);

    havn.run(give_up());
    havn.pass(10).await;
    assert!(havn.containers(FRA).is_empty());
    assert_eq!((all_on(&havn.own), serving(&havn)), (3, 3));
    assert_eq!(all_on(&fra), 3, "Havn cannot reach those");
    assert_eq!(
        havn.log(FRA)[0],
        "admin had 3 containers of it started elsewhere."
    );
    let new = havn.containers("local");
    let is_old = |c: &Container| before.iter().any(|old| old.id == c.id);
    assert!(!new.iter().any(is_old), "{new:?}");

    // Known also by a Havn that was restarted meanwhile.
    let havn = havn.restart().await;
    havn.pass(5).await;
    havn.connect(FRA, &fra);
    havn.pass(1).await;
    assert_eq!(havn.containers(FRA).len(), 3, "they are of use again");
    assert_eq!(serving(&havn), 6 - MOVE_AT_ONCE, "the first go already");
    let mut left = 3;
    for _ in 0..30 {
        havn.pass(1).await;
        let now = all_on(&fra);
        assert!(left - now <= MOVE_AT_ONCE, "a few at a time: {left}, {now}");
        assert!(serving(&havn) >= 3);
        left = now;
    }
    assert_eq!((all_on(&fra), all_on(&havn.own)), (0, 3));
    assert_eq!(havn.containers(FRA).len(), 0);
    let log = havn.log(FRA);
    let back = "Reported again. 3 containers it still ran serve again. A few at a time they stop, each once its app has all its replicas without it.";
    let said = log.iter().filter(|line| *line == back).count();
    assert_eq!(said, 1, "{log:?}");
    assert_eq!(havn.state(FRA), NodeState::Ready);
    assert!(havn.data().nodes.returned.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_server_that_is_back_keeps_serving_when_the_replacements_do_not_work() {
    let (havn, fra, number) = shop_on_fra("moving-back-fails", 2).await;
    let old = havn.containers(FRA);
    let ran = there(&fra, &old);
    // Nothing starts here: the image does not arrive.
    havn.own.hold_pulls(true);
    havn.disconnect(FRA, number, "gone");
    havn.pass(5).await;
    havn.run(give_up());
    havn.pass(30).await;
    assert_eq!(serving(&havn), 0);
    havn.connect(FRA, &fra);
    havn.pass(5).await;
    assert_eq!(serving(&havn), 2, "visitors are served again at once");
    // They get as long as in a deploy, counted from when they were asked for.
    havn.pass(60).await;
    assert_eq!((serving(&havn), there(&fra, &old)), (2, ran.clone()));
    havn.own.hold_pulls(false);
    havn.pass(3).await;
    for new in havn.containers("local") {
        havn.own.crash(&on(&havn.own, &new).unwrap(), 3).unwrap();
    }
    havn.pass(20).await;
    assert_eq!((serving(&havn), there(&fra, &old)), (2, ran));
    assert_eq!(all_on(&havn.own), 0, "what did not work is gone");
    let log = havn.log(FRA);
    for one in &old {
        let line = format!(
            "{} stays here: its replacement on local did not work",
            one.id
        );
        assert!(log.iter().any(|said| said.starts_with(&line)), "{log:?}");
    }
    assert!(havn.data().nodes.returned.is_empty());
}

#[tokio::test(start_paused = true)]
async fn what_runs_once_on_a_silent_server_is_not_waited_for_for_ever() {
    let (havn, fra, number) = shop_on_fra("moving-lost", 1).await;
    let local = || "local".to_owned();
    havn.run(Cmd::Close { node: local() });
    let release_command = |command: &str| config::Cmd::SetReleaseCommand {
        app: "shop".into(),
        command: command.into(),
    };
    havn.run(release_command("sleep 1000"));
    havn.deploy("ghcr.io/acme/shop:2.0");
    havn.run(work::Cmd::RunCommand {
        app: "shop".into(),
        command: "sleep 1000".into(),
    });
    havn.pass(5).await;
    havn.run(Cmd::Open { node: local() });
    havn.disconnect(FRA, number, "gone");
    havn.pass(30).await;
    assert!(havn.newest_deploy().state.is_active(), "it may be back");
    havn.pass(40).await;
    let deploy = havn.newest_deploy();
    let DeployState::Failed { reason } = &deploy.state else {
        panic!("{:?}", deploy.state);
    };
    for said in ["fra-2 stopped reporting", "may still run there"] {
        assert!(reason.contains(said), "{reason}");
    }

    // The next one is not held up by it.
    havn.run(release_command("echo moved"));
    havn.deploy("ghcr.io/acme/shop:3.0");
    havn.pass(40).await;
    assert_eq!(havn.data().app("shop").unwrap().live, Some(3));
    let log = havn.deploy_log();
    let warns = "The release command of an earlier deploy may still run on fra-2";
    assert!(log.iter().any(|line| line.starts_with(warns)), "{log:?}");

    // A command has its time. Giving up on the server ends the wait.
    let command = || havn.data().work.commands[0].clone();
    assert_eq!(command().state, RunState::Running);
    let said = havn.try_run(give_up()).unwrap().note.unwrap();
    assert_eq!(
        said,
        "1 run or command there counts as lost: how it ended is not known."
    );
    assert_eq!(command().state, RunState::lost_with(FRA));

    // What is left of them goes once the server is back.
    let once = |key: &str| fra.labelled(ONCE_LABEL, key).len();
    let keys = [
        format!("shop-release-{}", deploy.id),
        format!("shop-command-{}", command().id),
    ];
    assert_eq!(keys.each_ref().map(|key| once(key)), [1, 1]);
    havn.connect(FRA, &fra);
    havn.pass(20).await;
    assert_eq!(keys.each_ref().map(|key| once(key)), [0, 0]);
    assert_eq!(command().state, RunState::lost_with(FRA), "that stands");
}

#[tokio::test(start_paused = true)]
async fn a_command_on_a_silent_server_ends_with_its_time() {
    let (havn, _, number) = shop_on_fra("moving-overdue", 1).await;
    havn.run(Cmd::Close {
        node: "local".into(),
    });
    havn.run(work::Cmd::RunCommand {
        app: "shop".into(),
        command: "sleep 100000".into(),
    });
    havn.pass(2).await;
    havn.disconnect(FRA, number, "gone");
    havn.pass(1_000).await;
    let command = || havn.data().work.commands[0].clone();
    assert_eq!(command().state, RunState::Running);
    havn.clock.advance(3_600);
    havn.pass(2).await;
    assert_eq!(command().state, RunState::lost_with(FRA));
}

#[tokio::test(start_paused = true)]
async fn a_server_that_went_quiet_a_moment_ago_is_not_removed() {
    let (havn, fra, number) = shop_on_fra("moving-quiet", 2).await;
    havn.disconnect(FRA, number, "gone");
    havn.pass(5).await;
    let refused = havn.try_run(remove()).unwrap_err();
    assert_eq!(refused.why, Why::Conflict);
    let why = "fra-2 stopped reporting a moment ago";
    assert!(refused.message.starts_with(why), "{}", refused.message);
    let number = havn.connect(FRA, &fra);
    havn.pass(5).await;
    assert_eq!(
        (all_on(&fra), serving(&havn)),
        (2, 2),
        "nothing was cut off"
    );
    havn.disconnect(FRA, number, "gone");
    havn.pass(65).await;
    havn.run(remove());
    assert!(havn.data().node(FRA).is_none());
}

#[tokio::test(start_paused = true)]
async fn a_database_does_not_wait_for_the_server_it_was_removed_with() {
    let (havn, fra, _) = shop_on_fra("moving-open-ticket", 1).await;
    havn.database("pg-shop", FRA).await;
    fra.hang_exec("pg_dump");
    havn.run(databases::Cmd::Backup {
        name: "pg-shop".into(),
    });
    havn.pass(5).await;
    let database = || havn.data().databases.get("pg-shop").unwrap().clone();
    assert!(database().operation.is_some());
    // Its computer is dead, and the connection does not say so.
    fra.hang(true);
    havn.pass(80).await;
    assert!(!havn.is_reporting(FRA));
    havn.run(remove());
    let one = database();
    assert_eq!(one.operation, None);
    let said = one.finished.unwrap().text;
    assert!(said.contains("its server was removed"), "{said}");

    // Back under its name, it is looked after like any other.
    let again = MockRuntime::default();
    havn.admit(FRA);
    havn.connect(FRA, &again);
    havn.pass(5).await;
    assert_eq!(database().operation, None);
}

#[tokio::test(start_paused = true)]
async fn a_restore_that_cannot_be_undone_ends_with_the_server_it_was_removed_with() {
    let (havn, fra, _) = shop_on_fra("moving-half-restored", 1).await;
    havn.database("pg-shop", FRA).await;
    fra.respond_to_exec({
        let fra = fra.clone();
        move |call| {
            let command = call.spec.command.join(" ");
            let code = i64::from(command.contains("pg_restore"));
            if code != 0 {
                // Putting back what was there is never heard of again.
                fra.hang_exec("bash");
            }
            let is_measured = command.contains("wc -c");
            ExecReply {
                code,
                stdout: if is_measured { b"4\n" } else { &b"rows"[..] }.to_vec(),
                ..ExecReply::default()
            }
        }
    });
    let name = || "pg-shop".to_owned();
    havn.run(databases::Cmd::Backup { name: name() });
    havn.pass(30).await;
    let database = || havn.data().databases.get("pg-shop").unwrap().clone();
    havn.run(databases::Cmd::Restore {
        name: name(),
        to: database().backups[0].at,
        backup: None,
        over_live: true,
    });
    havn.pass(60).await;
    assert_eq!(database().operation.unwrap().step, 3);
    fra.hang(true);
    havn.pass(80).await;
    havn.run(remove());
    havn.pass(5).await;
    let one = database();
    assert_eq!(one.operation, None);
    let said = one.finished.unwrap().text;
    assert!(
        said.contains("failed too: its server was removed"),
        "{said}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_removed_server_is_emptied_first_and_let_go_after() {
    let (havn, fra, _) = shop_on_fra("moving-remove", 3).await;
    let local = Cmd::Remove {
        node: "local".into(),
    };
    assert_eq!(havn.try_run(local).unwrap_err().why, Why::Refused);
    havn.run(remove());
    assert_eq!(havn.state(FRA), NodeState::Draining);
    assert_eq!(havn.try_run(remove()).unwrap_err().why, Why::Conflict);
    for _ in 0..60 {
        havn.pass(1).await;
        assert!(serving(&havn) >= 3);
    }
    assert!(havn.data().node(FRA).is_none());
    assert_eq!((all_on(&fra), all_on(&havn.own)), (0, 3));
    let audit = havn.data().audit.clone();
    let by_havn = audit.iter().find(|entry| entry.via == Via::Havn);
    let by_havn = by_havn.unwrap();
    assert_eq!(
        (by_havn.action.as_str(), by_havn.detail.as_str()),
        ("remove_node", "Nothing was left on it.")
    );

    // Its name is free.
    havn.join(FRA).await;
    assert_eq!(havn.state(FRA), NodeState::Ready);
}

#[tokio::test(start_paused = true)]
async fn databases_and_volumes_of_a_removed_server_stay_there_and_are_found_again() {
    let (havn, fra, _) = shop_on_fra("moving-stays", 1).await;
    havn.database("pg-shop", FRA).await;
    let volume = config::Cmd::AddVolume {
        app: "shop".into(),
        process: "web".into(),
        mount: "/data".into(),
        size_gib: 1,
    };
    havn.run(volume);
    havn.pass(5).await;
    let volume = havn.data().config.of("shop").unwrap().volumes[0].clone();
    assert_eq!(volume.node, FRA);
    let database = |mock: &MockRuntime| mock.labelled(SERVICE_LABEL, "db:pg-shop").len();
    assert_eq!(database(&fra), 1);
    let volumes = fra.volumes();

    havn.run(remove());
    havn.pass(60).await;
    assert!(havn.data().node(FRA).is_none(), "{:?}", havn.log(FRA));
    assert_eq!((all_on(&fra), database(&fra)), (0, 0), "nothing runs there");
    assert_eq!(fra.volumes(), volumes);
    assert_eq!(serving(&havn), 0);
    let unplaced = havn.data().cluster.unplaced.clone();
    assert_eq!(unplaced.len(), 1, "and the page says why: {unplaced:?}");
    let back_up = databases::Cmd::Backup {
        name: "pg-shop".into(),
    };
    let refused = havn.try_run(back_up).unwrap_err().message;
    assert!(refused.contains("fra-2 was removed"), "{refused}");

    // A restart does not take them for what is on the server Havn runs on.
    let havn = havn.restart().await;
    havn.pass(30).await;
    let data = havn.data();
    assert_eq!(data.databases.get("pg-shop").unwrap().node, FRA);
    assert_eq!(data.config.of("shop").unwrap().volumes[0].node, FRA);
    assert_eq!(database(&havn.own), 0);

    havn.admit(FRA);
    havn.connect(FRA, &fra);
    havn.pass(40).await;
    assert_eq!((all_on(&fra), database(&fra)), (1, 1));
    assert_eq!(serving(&havn), 1);
}

#[tokio::test(start_paused = true)]
async fn a_database_that_went_with_its_server_can_be_taken_off_the_record() {
    let (havn, _, number) = shop_on_fra("moving-forget", 1).await;
    havn.database("pg-shop", FRA).await;
    havn.disconnect(FRA, number, "gone");
    havn.pass(5).await;
    let delete = || databases::Cmd::Delete {
        name: "pg-shop".into(),
        apps_may_break: true,
    };
    let refused = havn.try_run(delete()).unwrap_err().message;
    assert!(refused.contains("is not reporting"), "{refused}");
    havn.pass(60).await;
    havn.run(remove());
    let said = havn.try_run(delete()).unwrap().note.unwrap();
    assert_eq!(
        said,
        "Deleted pg-shop. It had no backups. Its data stays on the disks of fra-2, which was removed."
    );
    havn.pass(30).await;
    assert_eq!(serving(&havn), 1, "the shop runs without it, here");
}

#[tokio::test(start_paused = true)]
async fn a_silent_server_is_removed_at_once_and_clean_when_it_joins_again() {
    let (havn, fra, number) = shop_on_fra("moving-silent", 2).await;
    let local = || "local".to_owned();
    havn.run(Cmd::Close { node: local() });
    havn.run(work::Cmd::RunCommand {
        app: "shop".into(),
        command: "bin/long".into(),
    });
    havn.pass(1).await;
    havn.disconnect(FRA, number, "gone");
    havn.pass(65).await;
    havn.run(Cmd::Open { node: local() });
    let command = havn.data().work.commands[0].clone();
    assert_eq!(
        (command.node.as_str(), command.state),
        (FRA, RunState::Running)
    );

    havn.run(remove());
    assert!(havn.data().node(FRA).is_none());
    let command = havn.data().work.commands[0].clone();
    assert_eq!(command.state, RunState::lost_with(FRA));
    havn.pass(10).await;
    assert_eq!((all_on(&havn.own), serving(&havn)), (2, 2));

    // It is taken for the server it was, with what it still runs.
    havn.admit(FRA);
    havn.connect(FRA, &fra);
    havn.pass(10).await;
    assert_eq!(all_on(&fra), 0);
    assert_eq!(all_on(&havn.own), 2);
    assert_eq!(havn.state(FRA), NodeState::Ready, "nobody closed this one");
    havn.run(apps::Cmd::Scale {
        app: "shop".into(),
        process: "web".into(),
        replicas: 4,
    });
    havn.pass(10).await;
    assert_eq!((all_on(&fra), all_on(&havn.own)), (2, 2));
}

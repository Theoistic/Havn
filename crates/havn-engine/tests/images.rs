//! Images on several servers: those Havn built are carried to the servers that
//! need them, and those of a registry are pulled by each with the registry's
//! account.

#![allow(clippy::unwrap_used)]

mod support;

use havn_engine::Actor;
use havn_runtime_api::{ContainerRuntime, ImageRef, ImageUsage};
use havn_runtime_mock::MockRuntime;
use havn_ui_contract::data::cluster::ContainerState;
use havn_ui_contract::data::deploys::{self, DeployState};
use havn_ui_contract::data::nodes::Cmd;
use havn_ui_contract::data::system::{self, Rule};
use havn_ui_contract::data::work::{self, RunState};
use havn_ui_contract::data::{apps, config};

use serde_json::Value;
use support::admin;
use support::servers::Havn;

const FRA: &str = "fra-2";

/// The shop, built and live with two containers, one on each of two servers.
async fn built(test: &str) -> (Havn, MockRuntime, u64) {
    let havn = Havn::start(test).await;
    let (fra, number) = havn.join(FRA).await;
    havn.run(apps::Cmd::Create {
        name: "shop".into(),
    });
    havn.scale(2).await;
    havn.build();
    havn.pass(30).await;
    (havn, fra, number)
}

fn image(havn: &Havn) -> ImageRef {
    let data = havn.data();
    let app = data.app("shop").unwrap();
    let live = app.release(app.live.unwrap()).unwrap();
    ImageRef::parse(&live.image).unwrap()
}

async fn has(mock: &MockRuntime, image: &ImageRef) -> bool {
    mock.export_image(image).await.is_ok()
}

fn carried(log: &[String]) -> usize {
    let lines = log.iter().filter(|line| line.starts_with("Carrying"));
    lines.count()
}

#[tokio::test(start_paused = true)]
async fn a_built_image_is_carried_to_each_server_that_runs_it_once() {
    let havn = Havn::start("images-carried").await;
    let (fra, _) = havn.join(FRA).await;
    havn.run(apps::Cmd::Create {
        name: "shop".into(),
    });
    havn.scale(4).await;
    havn.build();
    havn.pass(30).await;
    assert_eq!(havn.states("local"), [ContainerState::Running]);
    assert_eq!(havn.states(FRA), [ContainerState::Running]);
    assert_eq!(havn.containers(FRA).len(), 2);
    let log = havn.deploy_log();
    assert_eq!(carried(&log), 1, "both containers wait for it: {log:#?}");
    let line = "Carrying the image from local to fra-2: Havn built it, so no registry has it.";
    assert!(log.contains(&line.to_owned()), "{log:#?}");
    let done = log.iter().find(|line| line.starts_with("Carried "));
    assert!(done.unwrap().contains(" to fra-2 in "), "{done:?}");
    let first = image(&havn);
    assert!(has(&fra, &first).await);

    // The next release is another image.
    havn.git
        .moves_to("9a8b7c6d5e4f3a2b1c0d9e8f7a6b5c4d3e2f1a0b");
    havn.build();
    havn.pass(30).await;
    assert_ne!(image(&havn), first);
    assert_eq!(carried(&havn.deploy_log()), 1);
    assert!(has(&fra, &image(&havn)).await);
}

#[tokio::test(start_paused = true)]
async fn a_server_that_lost_a_built_image_gets_it_again_from_any_that_has_it() {
    let (havn, fra, number) = built("images-lost").await;
    let image = image(&havn);
    let (builder, other) = if havn.deploy_log().iter().any(|l| l.contains("from local")) {
        (havn.own.clone(), fra.clone())
    } else {
        (fra.clone(), havn.own.clone())
    };
    // The one that built it has nothing of it left, containers included.
    for id in builder.labelled("havn.app", "shop") {
        builder.remove(&id, true).await.unwrap();
    }
    let usage = builder.disk_usage().await.unwrap();
    for one in usage.images {
        builder.remove_image(&one.id).await.unwrap();
    }
    assert!(!has(&builder, &image).await && has(&other, &image).await);
    havn.pass(20).await;
    assert!(has(&builder, &image).await, "carried back");
    assert_eq!(havn.states("local"), [ContainerState::Running]);
    assert_eq!(havn.states(FRA), [ContainerState::Running]);

    // A one-off container needs it as well, and nobody has it: that is said.
    havn.disconnect(FRA, number, "gone");
    let own = havn.own.disk_usage().await.unwrap().images;
    for id in havn.own.labelled("havn.app", "shop") {
        havn.own.remove(&id, true).await.unwrap();
    }
    for one in own {
        havn.own.remove_image(&one.id).await.unwrap();
    }
    havn.pass(3).await;
    havn.run(work::Cmd::RunCommand {
        app: "shop".into(),
        command: "bin/check".into(),
    });
    havn.pass(10).await;
    let command = havn.data().work.commands[0].clone();
    let RunState::Missed { why } = command.state else {
        panic!("{command:?}")
    };
    assert!(
        why.contains("no server that can be reached has it any more. Deploy shop again"),
        "{why}"
    );

    havn.connect(FRA, &fra);
    havn.pass(20).await;
    assert_eq!(havn.states("local"), [ContainerState::Running]);
}

/// The shop, which is being built on the other server while the `rules` are on:
/// its engine is asked to as soon as the test waits for something.
async fn builds_there(test: &str, rules: &[Rule]) -> (Havn, u64) {
    let havn = Havn::start(test).await;
    let (_, number) = havn.join(FRA).await;
    for &rule in rules {
        havn.run(system::Cmd::SetRule { rule, on: true });
    }
    havn.run(apps::Cmd::Create {
        name: "shop".into(),
    });
    havn.run(Cmd::Close {
        node: "local".into(),
    });
    havn.build();
    havn.pass(1).await;
    havn.run(Cmd::Open {
        node: "local".into(),
    });
    (havn, number)
}

#[tokio::test(start_paused = true)]
async fn a_build_that_a_lost_connection_cut_off_is_done_again() {
    let (havn, number) = builds_there("images-again", &[]).await;
    havn.disconnect(FRA, number, "it went away");
    havn.pass(40).await;
    let deploy = havn.newest_deploy();
    assert_eq!(deploy.state, DeployState::Succeeded, "{:?}", deploy.log);
    assert_eq!(
        deploy.source, "git https://github.com/acme/shop main 4f2c1a9",
        "the commit is named once"
    );
}

/// Nobody else has the image until the containers that need it are started,
/// which a second admin can hold up for long.
#[tokio::test(start_paused = true)]
async fn a_server_is_let_go_once_no_deploy_needs_the_image_it_builds() {
    let (havn, _) = builds_there("images-let-go", &[Rule::SecondAdmin]).await;
    havn.run(Cmd::Remove { node: FRA.into() });
    havn.pass(30).await;
    let deploy = havn.newest_deploy();
    assert_eq!(deploy.state, DeployState::WaitingForApproval);
    assert!(havn.data().node(FRA).is_some());

    let other = Actor {
        name: "Tóra".into(),
        ..admin()
    };
    let approve = deploys::Cmd::Approve { id: deploy.id };
    havn.engine.execute(&other, approve.into()).unwrap();
    havn.pass(60).await;
    let deploy = havn.newest_deploy();
    assert_eq!(deploy.state, DeployState::Succeeded, "{:?}", deploy.log);
    assert_eq!(havn.containers("local").len(), 1);
    assert!(havn.data().node(FRA).is_none());
}

#[tokio::test(start_paused = true)]
async fn a_release_command_and_a_move_bring_the_image_along() {
    let (havn, fra, _) = built("images-moves").await;
    havn.run(Cmd::Empty { node: FRA.into() });
    havn.pass(30).await;
    assert!(havn.containers(FRA).is_empty());
    havn.run(Cmd::Close {
        node: "local".into(),
    });
    havn.run(Cmd::Open { node: FRA.into() });
    // The builder is closed for containers, so what it builds runs elsewhere.
    havn.run(config::Cmd::SetReleaseCommand {
        app: "shop".into(),
        command: "bin/migrate".into(),
    });
    havn.git
        .moves_to("9a8b7c6d5e4f3a2b1c0d9e8f7a6b5c4d3e2f1a0b");
    havn.build();
    havn.pass(60).await;
    let data = havn.data();
    let newest = data.deploys.iter().max_by_key(|deploy| deploy.id).unwrap();
    assert_eq!(newest.state, DeployState::Succeeded, "{:#?}", newest.log);
    assert_eq!(havn.containers(FRA).len(), 2);
    assert!(has(&fra, &image(&havn)).await);
}

/// A third server needs the image. The one that built it has something else
/// under its name by now.
#[tokio::test(start_paused = true)]
async fn what_is_not_the_image_that_was_built_is_not_taken_in() {
    let (havn, fra, _) = built("images-swapped").await;
    let image = image(&havn);
    let is_here = havn.deploy_log().iter().any(|l| l.contains("from local"));
    let (builder, name, other) = if is_here {
        (havn.own.clone(), "local", fra.clone())
    } else {
        (fra.clone(), FRA, havn.own.clone())
    };
    builder.swap_image(&image);
    let (tor, _) = havn.join("tor-3").await;
    for node in ["local", FRA] {
        havn.run(Cmd::Close { node: node.into() });
    }
    havn.scale(3).await;
    havn.pass(10).await;
    assert_eq!(havn.containers("tor-3").len(), 1);
    assert_eq!(havn.states("tor-3"), [ContainerState::Running]);
    let id = |images: Vec<ImageUsage>| {
        let mut all = images.into_iter();
        let it = all.find(|one| one.tags.iter().any(|tag| tag == image.as_str()));
        it.unwrap().id
    };
    let mut ids = Vec::new();
    for mock in [&tor, &other, &builder] {
        ids.push(id(mock.disk_usage().await.unwrap().images));
    }
    assert_eq!(ids[0], ids[1], "from the one that still has it, not {name}");
    assert_ne!(ids[0], ids[2]);

    // Nobody has it any more: nothing runs instead of it.
    other.swap_image(&image);
    tor.swap_image(&image);
    let (_ams, _) = havn.join("ams-4").await;
    havn.run(Cmd::Close {
        node: "tor-3".into(),
    });
    havn.run(work::Cmd::RunCommand {
        app: "shop".into(),
        command: "bin/check".into(),
    });
    havn.pass(10).await;
    let command = havn.data().work.commands[0].clone();
    assert_eq!(command.node, "ams-4");
    let RunState::Missed { why } = command.state else {
        panic!("{command:?}")
    };
    for source in ["local", FRA, "tor-3"] {
        let refused = format!("{source}: ");
        assert!(why.contains(&refused), "{why}");
    }
    assert!(why.contains("not the image Havn knows as"), "{why}");
}

#[tokio::test(start_paused = true)]
async fn an_image_from_before_its_id_was_kept_is_known_by_what_is_here() {
    let havn = Havn::start("images-older").await;
    havn.run(apps::Cmd::Create {
        name: "shop".into(),
    });
    havn.scale(1).await;
    havn.build();
    havn.pass(30).await;
    let image = image(&havn);
    let havn = forgets_ids(havn).await;
    let (fra, _) = havn.join(FRA).await;
    havn.scale(2).await;
    havn.pass(10).await;
    assert_eq!(havn.states(FRA), [ContainerState::Running]);
    assert!(has(&fra, &image).await);

    // Another server cannot tell what it was, so nothing is taken from it.
    let havn = forgets_ids(havn).await;
    havn.connect(FRA, &fra);
    havn.pass(5).await;
    for id in havn.own.labelled("havn.app", "shop") {
        havn.own.remove(&id, true).await.unwrap();
    }
    for one in havn.own.disk_usage().await.unwrap().images {
        havn.own.remove_image(&one.id).await.unwrap();
    }
    havn.run(Cmd::Close { node: FRA.into() });
    havn.run(work::Cmd::RunCommand {
        app: "shop".into(),
        command: "bin/check".into(),
    });
    havn.pass(10).await;
    let command = havn.data().work.commands[0].clone();
    let RunState::Missed { why } = command.state else {
        panic!("{command:?}")
    };
    assert!(why.contains("takes it from no other server"), "{why}");
    assert!(!has(&havn.own, &image).await);
}

/// Havn started again with a state that has no ids of images.
async fn forgets_ids(havn: Havn) -> Havn {
    let forget = |state: &mut Value| {
        let builds = state["world"]["builds"].as_object_mut().unwrap();
        let built = builds.remove("built").unwrap();
        assert!(!built.as_object().unwrap().is_empty());
    };
    havn.restart_with(forget).await
}

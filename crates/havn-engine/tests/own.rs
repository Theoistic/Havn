//! Several installations of Havn on one container engine, and what an
//! earlier version left on it: each touches only what is its own.

#![allow(clippy::unwrap_used)]

mod support;

use havn_engine::SERVICE_LABEL;
use havn_runtime_api::{ContainerRuntime, ContainerSpec, ImageRef, labels};
use havn_types::ContainerId;
use havn_ui_contract::data::deploys::DeployState;
use havn_ui_contract::data::{Command, Outcome, apps, databases, deploys};
use support::{Sim, admin, fresh_dir};

fn ask(sim: &Sim, command: impl Into<Command>) -> Outcome {
    sim.engine.execute(&admin(), command.into())
}

/// Makes the app `name`, and says how its first deploy ended.
fn deploy(sim: &mut Sim, name: &str) -> DeployState {
    let app = name.to_owned();
    if sim.data().app(name).is_none() {
        ask(sim, apps::Cmd::Create { name: app.clone() }).unwrap();
    }
    let start = deploys::Cmd::Start {
        app,
        source: format!("image {name}:1"),
        anyway: false,
    };
    let id = ask(sim, start).unwrap().deploy.unwrap();
    sim.pass(20);
    sim.data().known_deploy(id).unwrap().state.clone()
}

/// The containers that run for the app `name`, whoever made them.
fn running(sim: &Sim, name: &str) -> Vec<ContainerId> {
    let runtime = &sim.mock;
    let there = runtime.labelled(labels::APP, name);
    there
        .into_iter()
        .filter(|id| {
            let info = sim.drive(runtime.inspect(id)).unwrap();
            info.state.is_running()
        })
        .collect()
}

fn installation(sim: &Sim, id: &ContainerId) -> String {
    let labels = sim.mock.spec(id).unwrap().labels;
    labels[labels::INSTALLATION].clone()
}

#[test]
fn two_on_one_engine_leave_each_other_s_containers_alone() {
    let mut first = Sim::start(&fresh_dir("own-first"));
    assert_eq!(deploy(&mut first, "shop"), DeployState::Succeeded);
    let shop = running(&first, "shop");
    assert_eq!(shop.len(), 1);

    let mut second = first.beside(&fresh_dir("own-second"));
    second.pass(5);
    assert_eq!(running(&first, "shop"), shop, "it is not a leftover");
    assert_eq!(deploy(&mut second, "blog"), DeployState::Succeeded);
    first.pass(5);
    let blog = running(&second, "blog");
    assert_eq!(blog.len(), 1);
    assert_ne!(
        installation(&first, &shop[0]),
        installation(&second, &blog[0])
    );

    // An app of the same name, there and gone.
    assert_eq!(deploy(&mut second, "shop"), DeployState::Succeeded);
    assert_eq!(running(&first, "shop").len(), 2);
    ask(&second, apps::Cmd::Delete { app: "shop".into() }).unwrap();
    second.pass(5);
    first.pass(5);
    assert_eq!(running(&first, "shop"), shop);

    // The first one starts again, and still knows its own.
    let mut first = first.restart(true);
    first.pass(5);
    assert_eq!(running(&first, "shop"), shop);
    assert_eq!(running(&second, "blog"), blog);
}

#[test]
fn a_database_of_another_installation_is_neither_used_nor_deleted() {
    let first = &mut Sim::start(&fresh_dir("own-database-first"));
    let second = &mut first.beside(&fresh_dir("own-database-second"));
    let name = || "shop-db".to_owned();
    let create = databases::Cmd::Create {
        name: name(),
        kind: databases::Kind::Postgres,
        version: databases::Kind::Postgres.versions()[0].into(),
        node: "local".into(),
        memory_mib: 256,
        disk_gib: 5,
        nightly: false,
        link: String::new(),
    };
    ask(first, create.clone()).unwrap();
    first.pass(5);
    let volumes = first.mock.volumes();
    assert_eq!(volumes.len(), 1);
    let container = first.mock.labelled(SERVICE_LABEL, "db:shop-db");
    assert_eq!(container.len(), 1);

    ask(second, create).unwrap();
    second.pass(5);
    let data = second.data();
    let finished = data.databases.get("shop-db").unwrap().finished.as_ref();
    let said = &finished.unwrap().text;
    assert!(said.contains("another installation of Havn"), "{said}");

    // Nor while no container holds on to the volume.
    first.drive(async {
        let runtime = &first.mock;
        runtime.remove(&container[0], true).await.unwrap();
    });
    let delete = databases::Cmd::Delete {
        name: name(),
        apps_may_break: true,
    };
    ask(second, delete).unwrap();
    second.pass(5);
    assert!(second.data().databases.get("shop-db").is_none());
    assert_eq!(first.mock.volumes(), volumes);
}

/// Containers that `sim` does not know, as `marks` tells whose they are.
fn unknown_container(sim: &Sim, name: &str, marks: &[(&str, &str)]) -> ContainerId {
    sim.drive(async {
        let image = ImageRef::parse("shop:1").unwrap();
        sim.mock.pull(&image, None).await.unwrap();
        let mut spec = ContainerSpec::new(name, image);
        let own = [("havn.container", name), (labels::APP, name)];
        let marks = own.iter().chain(marks);
        spec.labels = marks
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect();
        let id = sim.mock.create(&spec).await.unwrap();
        sim.mock.start(&id).await.unwrap();
        id
    })
}

#[test]
fn only_what_this_installation_made_is_removed_when_nothing_knows_it() {
    let mut sim = Sim::start(&fresh_dir("own-leftover"));
    assert_eq!(deploy(&mut sim, "shop"), DeployState::Succeeded);
    let ours = installation(&sim, &running(&sim, "shop")[0]);

    unknown_container(&sim, "forgotten", &[(labels::INSTALLATION, &ours)]);
    let other = unknown_container(&sim, "elsewhere", &[(labels::INSTALLATION, "another")]);
    // From before installations had ids.
    let old = unknown_container(&sim, "earlier", &[]);
    sim.pass(5);
    assert!(running(&sim, "forgotten").is_empty());
    assert_eq!(running(&sim, "elsewhere"), [other]);
    assert_eq!(running(&sim, "earlier"), [old]);
    assert_eq!(running(&sim, "shop").len(), 1);
}

//! Servers and containers against the real engine on the mock runtime:
//! the server's own figures, closing it, cleaning up its disk, a
//! container's figures over a longer stretch, and a command run inside a
//! container. Ported from `ui/demo/tests/nodes.rs`, for what one server
//! makes real; the rest is refused with the reason.

#![allow(clippy::unwrap_used)]

#[path = "nodes/cleaning.rs"]
mod cleaning;
mod support;

use std::sync::{Arc, Mutex};

use havn_engine::host::{HostDisk, HostLoad, HostProcess, HostSurvey, Sensor};
use havn_engine::{Actor, Host, HostProbe, Joining, SERVICE_LABEL, Through, Usage};
use havn_runtime_api::{ContainerRuntime, ContainerSpec, ImageRef, ListFilter, Mount, MountSource};
use havn_runtime_mock::ExecReply;
use havn_types::{ByteSize, ContainerId, Timestamp};
use havn_ui_contract::data::alerts::RuleKind;
use havn_ui_contract::data::cluster::{ContainerState, NodeState, Os};
use havn_ui_contract::data::nodes::{Cmd, Junk, Range};
use havn_ui_contract::data::system::{self, Rule};
use havn_ui_contract::data::{Command, Outcome, Why, apps, databases};
use havn_ui_core::Route;
use havn_ui_core::route::{AdminTab, AppTab, AttentionTab};
use havn_ui_demo::Harness;
use support::{FakeGit, Sim, admin, fresh_dir};

const V1: &str = "ghcr.io/acme/shop:1.0";
const V2: &str = "ghcr.io/acme/shop:2.0";

/// A host that says what the test wants: eight cores 16 GiB like the mock
/// runtime, one disk, two programs and one sensor.
#[derive(Clone)]
struct TestHost(Arc<Mutex<(HostLoad, HostSurvey)>>);

impl TestHost {
    fn new() -> Self {
        let load = HostLoad {
            cores: vec![0.5, 0.25, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            memory_total: ByteSize::gib(16),
            memory_used: ByteSize::gib(3),
        };
        let survey = HostSurvey {
            system: "Ubuntu 24.04.1 LTS".to_owned(),
            kernel: "6.8.0-45-generic".to_owned(),
            windows: false,
            processor: Some("AMD EPYC 7313P".to_owned()),
            booted: Some(Timestamp::from_millis(1_797_000_000_000)),
            disks: vec![HostDisk {
                mount: "/".to_owned(),
                what: "/dev/nvme0n1p2, ext4".to_owned(),
                size: ByteSize::gib(100),
                used: ByteSize::gib(40),
            }],
            main_disk: Some(0),
            processes: vec![
                HostProcess {
                    pid: 1_204,
                    name: "dockerd".to_owned(),
                    user: "root".to_owned(),
                    command: "/usr/bin/dockerd -H fd://".to_owned(),
                    cpu: 0.2,
                    memory: ByteSize::mib(410),
                    since: Timestamp::from_millis(1_797_000_000_000),
                },
                HostProcess {
                    pid: 48_211,
                    name: "rsync".to_owned(),
                    user: "root".to_owned(),
                    command: "/usr/bin/rsync -a /srv/ backup@nas:/srv/".to_owned(),
                    cpu: 0.05,
                    memory: ByteSize::mib(180),
                    since: Timestamp::from_millis(1_797_600_000_000),
                },
            ],
            sensors: vec![Sensor {
                label: "Package id 0".to_owned(),
                celsius: 52.0,
                critical: 100.0,
            }],
        };
        Self(Arc::new(Mutex::new((load, survey))))
    }

    fn disk_used(&self, gib: u64) {
        self.0.lock().unwrap().1.disks[0].used = ByteSize::gib(gib);
    }
}

impl HostProbe for TestHost {
    fn load(&self) -> Option<HostLoad> {
        Some(self.0.lock().unwrap().0.clone())
    }

    fn survey(&self) -> Option<HostSurvey> {
        Some(self.0.lock().unwrap().1.clone())
    }
}

fn fresh(test: &str) -> Harness<Sim> {
    let mut h = Sim::start_on(&fresh_dir(test), Host::new(TestHost::new())).harness(Route::Apps);
    h.wait(1);
    h
}

fn create(h: &mut Harness<Sim>, name: &str) {
    h.open(Route::Apps)
        .press("New app")
        .type_into("Name", name)
        .press("Create app")
        .wait(1);
}

fn deploy(h: &mut Harness<Sim>, app: &str, image: &str) {
    h.open(Route::App(app.into(), AppTab::Deploy))
        .press("Change")
        .type_into("Image", image)
        .press("Save")
        .wait(1)
        .press("Deploy now")
        .wait(1);
}

fn shop_live(test: &str) -> Harness<Sim> {
    let mut h = fresh(test);
    create(&mut h, "shop");
    deploy(&mut h, "shop", V1);
    h.wait(10);
    assert_eq!(
        h.world.data().app("shop").unwrap().live,
        Some(1),
        "{}",
        h.text()
    );
    h
}

fn run(h: &mut Harness<Sim>, command: Cmd) -> Outcome {
    h.world.engine.execute(&admin(), Command::Nodes(command))
}

fn refused(h: &mut Harness<Sim>, command: Cmd) -> (Why, String) {
    let refusal = run(h, command).unwrap_err();
    (refusal.why, refusal.message)
}

fn sound(h: &Harness<Sim>) {
    let problems = h.problems();
    assert!(
        problems.is_empty(),
        "{}",
        problems
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// Calls the mock runtime directly, as something other than Havn would.
fn on_runtime<T>(h: &Harness<Sim>, call: impl AsyncFnOnce(&dyn ContainerRuntime) -> T) -> T {
    let tokio = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    tokio.block_on(call(&h.world.mock))
}

fn runtime_id(h: &Harness<Sim>, container: &str) -> ContainerId {
    let all = on_runtime(h, async |runtime| {
        runtime
            .list(&ListFilter {
                include_stopped: true,
                ..ListFilter::default()
            })
            .await
            .unwrap()
    });
    all.into_iter()
        .find(|info| info.labels.get("havn.container").map(String::as_str) == Some(container))
        .unwrap()
        .id
}

/// A stopped container that is not Havn's, mounting `volume` if given.
fn foreign_container(h: &Harness<Sim>, name: &str, volume: Option<&str>) {
    stopped_container(h, name, volume, &[]);
}

/// A stopped container Havn made for container `id` of its snapshot.
fn havn_container(h: &Harness<Sim>, name: &str, id: &str) {
    stopped_container(h, name, None, &[("havn.container", id)]);
}

fn stopped_container(h: &Harness<Sim>, name: &str, volume: Option<&str>, labels: &[(&str, &str)]) {
    on_runtime(h, async |runtime| {
        let image = ImageRef::parse("docker.io/library/redis:7").unwrap();
        runtime.pull(&image, None).await.unwrap();
        let mut spec = ContainerSpec::new(name, image);
        spec.labels = labels
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect();
        if let Some(volume) = volume {
            spec.mounts.push(Mount {
                source: MountSource::Volume(volume.to_owned()),
                target: "/data".to_owned(),
                read_only: false,
            });
        }
        let id = runtime.create(&spec).await.unwrap();
        runtime.start(&id).await.unwrap();
        runtime.stop(&id, std::time::Duration::ZERO).await.unwrap();
    });
}

fn leftover_items(h: &Harness<Sim>, kind: Junk) -> Vec<String> {
    let data = h.world.data();
    let detail = data.nodes.detail("local").unwrap();
    detail
        .leftovers
        .iter()
        .find(|leftover| leftover.kind == kind)
        .map(|leftover| {
            leftover
                .items
                .iter()
                .map(|(what, _)| what.clone())
                .collect()
        })
        .unwrap_or_default()
}

fn history_lines(h: &Harness<Sim>) -> Vec<String> {
    let data = h.world.data();
    data.nodes
        .detail("local")
        .unwrap()
        .log
        .iter()
        .map(|happened| happened.text.clone())
        .collect()
}

// ---- the server itself ----

#[test]
fn the_server_shows_what_its_own_system_says() {
    let mut h = fresh("host-figures");
    let data = h.world.data();
    let node = &data.cluster.nodes[0];
    assert_eq!(
        node.os,
        Os::Linux {
            distro: "Ubuntu 24.04.1 LTS".into(),
            kernel: "6.8.0-45-generic".into()
        }
    );
    assert_eq!(node.disk, ByteSize::gib(100));
    assert_eq!(node.disk_used, ByteSize::gib(40));
    assert_eq!(node.cpu.last(), Some(0.75), "host and containers together");
    assert_eq!(
        node.host_memory,
        ByteSize::gib(3),
        "nothing runs in containers yet"
    );

    let detail = data.nodes.detail("local").unwrap();
    assert_eq!(detail.cores.len(), 8);
    assert_eq!(detail.processes.len(), 2);
    assert_eq!(detail.temperatures[0].limit, 100.0);
    assert!(detail.services.is_empty(), "never made up");
    assert!(detail.updates.is_none(), "never made up");
    let says = |what: &str| detail.hardware.iter().any(|(line, _)| line == what);
    assert!(says("Processor") && says("System") && says("System services"));
    assert!(history_lines(&h).contains(&"Havn started.".to_owned()));

    h.open(Route::Node("local".into()));
    assert!(h.sees("Ubuntu 24.04.1 LTS"), "{}", h.text());
    assert!(h.sees("rsync"), "{}", h.text());
    assert!(h.sees("40 GiB of 100 GiB"), "{}", h.text());
    sound(&h);
}

#[test]
fn a_database_takes_its_memory_once() {
    let mut h = shop_live("database-memory");
    let create = databases::Cmd::Create {
        name: "cache".into(),
        kind: databases::Kind::Redis,
        version: databases::Kind::Redis.versions()[0].into(),
        node: "local".into(),
        memory_mib: 1024,
        disk_gib: 5,
        nightly: false,
        link: String::new(),
    };
    let created = Command::Databases(create);
    h.world.engine.execute(&admin(), created).unwrap();
    h.wait(15);
    let free = |h: &Harness<Sim>| {
        let data = h.world.data();
        let node = &data.cluster.nodes[0];
        ByteSize(data.cluster.free_memory(node, &data.databases))
    };
    let before = ByteSize::mib(12 * 1024 - 512);
    assert_eq!(free(&h), before, "3 GiB are in use, 1 and a half promised");

    // It holds 512 of its 1024 MiB: the host counts them as in use too.
    let containers = h.world.mock.labelled(SERVICE_LABEL, "db:cache");
    let usage = Usage {
        cores: None,
        memory: Some(ByteSize::mib(512).bytes() as f64),
    };
    h.world
        .engine
        .record_usage("local", containers[0].clone(), usage);
    h.wait(1);
    let data = h.world.data();
    assert_eq!(data.databases.list[0].memory_used, ByteSize::mib(512));
    assert_eq!(data.cluster.nodes[0].host_memory, ByteSize::mib(2560));
    assert_eq!(free(&h), ByteSize::gib(12));

    // The pages show who holds it, and still all that is in use.
    h.open(Route::Node("local".into()));
    let split = "containers hold 512 MiB, the server itself and its services 2.5 GiB";
    assert!(h.sees(split), "{}", h.text());
    assert!(h.sees("3 GiB of 16 GiB"), "{}", h.text());
    h.open(Route::Fleet);
    assert!(h.sees("3 GiB of 16 GiB"), "{}", h.text());
    sound(&h);
}

#[test]
fn a_host_that_cannot_be_read_shows_nothing_made_up() {
    let mut h = Sim::start(&fresh_dir("host-unreadable")).harness(Route::Node("local".into()));
    h.wait(2);
    let data = h.world.data();
    let node = &data.cluster.nodes[0];
    assert_eq!(node.disk, ByteSize(0));
    let detail = data.nodes.detail("local").unwrap();
    assert!(detail.processes.is_empty() && detail.temperatures.is_empty());
    assert!(detail.disks.is_empty() && detail.hardware.is_empty());
    sound(&h);
}

#[test]
fn the_fill_rate_is_said_once_a_day_of_the_disk_is_known_and_kept() {
    let host = TestHost::new();
    let mut sim = Sim::start_on(&fresh_dir("fill-rate"), Host::new(host.clone()));
    let per_day = |sim: &Sim| sim.data().nodes.detail("local").unwrap().fills_per_day;
    host.disk_used(65);
    for _ in 0..23 {
        sim.jump(3_600);
    }
    assert_eq!(per_day(&sim), ByteSize(0), "too early to say");
    sim.jump(3_600);
    sim.jump(3_600);
    // 25 GiB in 25 hours.
    assert_eq!(per_day(&sim), ByteSize::gib(24));

    // A restart does not forget it, and the page and the alert say the same.
    let sim = sim.restart(true);
    assert_eq!(per_day(&sim), ByteSize::gib(24));
    let alerts = sim.data().alerts.alerts;
    let alert = alerts.iter().find(|a| a.rule == RuleKind::DiskFilling);
    let title = "local: the disk is full in about 1 days";
    assert_eq!(alert.unwrap().title, title);
    let h = sim.harness(Route::Node("local".into()));
    assert!(h.sees("The disk is full in about 1 days."), "{}", h.text());
}

// ---- closing and opening ----

#[test]
fn a_server_closed_with_an_earlier_havn_stays_closed() {
    // Once Havn kept which servers are closed in the snapshot, and then
    // whether the one there was is.
    let earlier: [fn(&mut serde_json::Value); 2] = [
        |world| world["data"]["nodes"]["closed"] = serde_json::json!(["old-name"]),
        |world| world["closed"] = true.into(),
    ];
    for keep in earlier {
        let mut h = shop_live("close-old-state");
        h.open(Route::Node("local".into()))
            .press("Stop placing containers here")
            .wait(1);
        let Harness { world, .. } = h;
        let world = world.restart_with(|world| {
            let kept = world.as_object_mut().unwrap().remove("servers").unwrap();
            assert_eq!(kept["closed"], serde_json::json!(["local"]));
            keep(world);
        });
        let mut h = world.harness(Route::Node("local".into()));
        h.wait(1);
        assert_eq!(h.world.data().cluster.nodes[0].state, NodeState::Cordoned);
        h.press("Place containers here again").wait(1);
        assert_eq!(h.world.data().cluster.nodes[0].state, NodeState::Ready);
    }
}

#[test]
fn a_closed_server_takes_nothing_new_and_stays_closed_after_a_restart() {
    let mut h = shop_live("close");
    h.open(Route::Node("local".into()))
        .press("Stop placing containers here")
        .wait(1);
    assert_eq!(h.world.data().cluster.nodes[0].state, NodeState::Cordoned);
    assert!(h.sees("takes no new containers"), "{}", h.text());
    assert_eq!(
        refused(
            &mut h,
            Cmd::Close {
                node: "local".into()
            }
        ),
        (Why::Conflict, "local already takes nothing new.".into())
    );

    // What runs keeps running; a new replica has nowhere to go.
    let more = |h: &mut Harness<Sim>| {
        h.world.engine.execute(
            &admin(),
            Command::Apps(apps::Cmd::Scale {
                app: "shop".into(),
                process: "web".into(),
                replicas: 2,
            }),
        )
    };
    let refusal = more(&mut h).unwrap_err();
    assert_eq!(refusal.why, Why::NoRoom);
    assert!(
        refusal.message.contains("takes no new containers"),
        "{}",
        refusal.message
    );
    assert_eq!(h.world.data().cluster.of_app("shop").count(), 1);

    let Harness { world, .. } = h;
    let mut h = world.restart(true).harness(Route::Node("local".into()));
    h.wait(1);
    assert_eq!(h.world.data().cluster.nodes[0].state, NodeState::Cordoned);

    h.press("Place containers here again").wait(1);
    assert_eq!(h.world.data().cluster.nodes[0].state, NodeState::Ready);
    more(&mut h).unwrap();
    h.wait(2);
    assert_eq!(h.world.data().cluster.of_app("shop").count(), 2);
    assert_eq!(
        refused(
            &mut h,
            Cmd::Open {
                node: "local".into()
            }
        ),
        (Why::Conflict, "local is not closed.".into())
    );
    let lines = history_lines(&h);
    assert!(
        lines
            .iter()
            .any(|line| line == "Closed for new containers by admin.")
    );
    assert!(
        lines
            .iter()
            .any(|line| line == "Opened for new containers by admin.")
    );
    sound(&h);
}

// ---- the disk ----

#[test]
fn cleaning_up_removes_exactly_the_unused_images_it_showed() {
    let mut h = shop_live("clean-images");
    deploy(&mut h, "shop", V2);
    h.wait(12);
    assert_eq!(h.world.data().app("shop").unwrap().live, Some(2));
    h.wait(60);
    assert_eq!(
        leftover_items(&h, Junk::Images),
        vec![V1.to_owned()],
        "the live image stays"
    );

    h.open(Route::Node("local".into()))
        .press_in("Unused images", "See and remove");
    assert!(h.sees(V1), "{}", h.text());
    h.press("Remove them").wait(1);
    assert!(leftover_items(&h, Junk::Images).is_empty());
    let images = on_runtime(&h, async |runtime| {
        runtime.disk_usage().await.unwrap().images
    });
    let tags: Vec<String> = images.into_iter().flat_map(|image| image.tags).collect();
    assert_eq!(tags, vec![V2.to_owned()]);
    assert!(
        history_lines(&h)[0].starts_with("admin removed "),
        "{:?}",
        history_lines(&h)
    );
    assert_eq!(
        refused(
            &mut h,
            Cmd::CleanUp {
                node: "local".into(),
                kind: Junk::Images
            }
        ),
        (
            Why::Conflict,
            "There are no unused images on local to remove. Someone may have cleaned up already."
                .into()
        )
    );
    sound(&h);
}

#[test]
fn the_newest_images_built_here_stay_while_their_app_is_there() {
    let git = FakeGit::at("4f2c1a9e0b7d4c3a2f1e0d9c8b7a6f5e4d3c2b1a");
    let remote = git.clone();
    let mut h = Sim::start_with(&fresh_dir("clean-built"), |config| {
        config.git = Some(remote);
    })
    .harness(Route::Apps);
    create(&mut h, "shop");
    h.open(Route::App("shop".into(), AppTab::Deploy))
        .press("Change")
        .press("Git repository")
        .type_into("Repository", "https://github.com/acme/shop")
        .press("Deploy when the branch changes")
        .press("Save")
        .wait(1)
        .press("Deploy now")
        .wait(12);
    git.moves_to("9a8b7c6d5e4f3a2b1c0d9e8f7a6b5c4d3e2f1a0b");
    h.open(Route::App("shop".into(), AppTab::Deploy))
        .press("Deploy now")
        .wait(75);
    assert_eq!(h.world.data().app("shop").unwrap().live, Some(2));
    assert!(
        leftover_items(&h, Junk::Images).is_empty(),
        "no registry has v1, so rolling back to it needs its image"
    );

    let data = h.world.data();
    let releases = data.app("shop").unwrap().releases.iter().rev();
    let built: Vec<String> = releases.map(|release| release.image.clone()).collect();
    let delete = apps::Cmd::Delete { app: "shop".into() };
    h.world
        .engine
        .execute(&admin(), Command::Apps(delete))
        .unwrap();
    h.wait(75);
    assert_eq!(
        leftover_items(&h, Junk::Images),
        built,
        "no release names them any more"
    );
    h.open(Route::Node("local".into()))
        .press_in("Unused images", "See and remove");
    assert!(
        h.sees("of the images built here the newest 5 of each app"),
        "{}",
        h.text()
    );
    sound(&h);
}

#[test]
fn the_image_scanner_stays_while_a_rule_needs_it_and_has_a_name() {
    let mut h = fresh("clean-scanner");
    let rule = |on| {
        let rule = Rule::SecretScan;
        Command::System(system::Cmd::SetRule { rule, on })
    };
    h.world.engine.execute(&admin(), rule(true)).unwrap();
    create(&mut h, "shop");
    deploy(&mut h, "shop", V1);
    h.wait(75);
    let scanned = h.world.data().app("shop").unwrap().live_release().cloned();
    assert!(scanned.unwrap().scan.is_some());
    assert!(
        leftover_items(&h, Junk::Images).is_empty(),
        "the next scan would have to fetch it again"
    );
    h.world.engine.execute(&admin(), rule(false)).unwrap();
    h.wait(75);
    assert_eq!(
        leftover_items(&h, Junk::Images),
        ["Havn's image scanner".to_owned()]
    );
    sound(&h);
}

#[test]
fn a_stopped_apps_image_stays_when_its_release_names_it_by_digest() {
    let mut h = fresh("clean-digest");
    create(&mut h, "shop");
    let pinned = format!("ghcr.io/acme/shop@sha256:{}", "ab".repeat(32));
    deploy(&mut h, "shop", &pinned);
    h.wait(10);
    assert_eq!(h.world.data().app("shop").unwrap().live, Some(1));
    let stop = apps::Cmd::Stop { app: "shop".into() };
    h.world
        .engine
        .execute(&admin(), Command::Apps(stop))
        .unwrap();
    h.wait(65);
    assert_eq!(h.world.runtime_containers(), 0);
    assert!(
        leftover_items(&h, Junk::Images).is_empty(),
        "starting the app again needs it"
    );
}

#[test]
fn only_containers_havn_made_and_forgot_are_leftovers() {
    let mut h = shop_live("clean-stopped");
    // A person's own container on the same engine is never Havn's to remove.
    foreign_container(&h, "old-redis", None);
    // One Havn made for a container it no longer has is.
    havn_container(&h, "havn-shop-web-r0-0", "shop-web-r0-0");
    // Its own stopped container is its to restart.
    h.world.crash("shop-web-r1-0", 1);
    h.wait(61);
    assert_eq!(
        leftover_items(&h, Junk::Stopped),
        vec!["havn-shop-web-r0-0".to_owned()]
    );
    run(
        &mut h,
        Cmd::CleanUp {
            node: "local".into(),
            kind: Junk::Stopped,
        },
    )
    .unwrap();
    h.wait(1);
    assert!(leftover_items(&h, Junk::Stopped).is_empty());
    assert_eq!(
        h.world.runtime_containers(),
        2,
        "Havn's own and the person's are left"
    );
    assert!(
        leftover_items(&h, Junk::BuildCache).is_empty(),
        "the mock builds nothing"
    );
}

#[test]
fn an_unused_volume_is_deleted_only_by_its_name() {
    let mut h = fresh("volume");
    foreign_container(&h, "db", Some("pg-archive"));
    h.wait(61);
    let data = h.world.data();
    assert!(
        data.nodes.detail("local").unwrap().volumes.is_empty(),
        "it is mounted"
    );

    on_runtime(&h, async |runtime| {
        let all = runtime
            .list(&ListFilter {
                include_stopped: true,
                ..ListFilter::default()
            })
            .await
            .unwrap();
        runtime.remove(&all[0].id, true).await.unwrap();
    });
    h.wait(61);
    let volumes: Vec<String> = h
        .world
        .data()
        .nodes
        .detail("local")
        .unwrap()
        .volumes
        .iter()
        .map(|v| v.name.clone())
        .collect();
    assert_eq!(volumes, vec!["pg-archive".to_owned()]);

    assert_eq!(
        refused(
            &mut h,
            Cmd::DeleteVolume {
                node: "local".into(),
                volume: "pg-other".into()
            }
        ),
        (
            Why::Missing,
            "There is no unused volume called pg-other on local. It may be deleted already, or in use again.".into()
        )
    );
    h.open(Route::Node("local".into()))
        .press_in("pg-archive", "Delete")
        .type_into("Type pg-archive to confirm", "pg-archive")
        .press("Delete the volume")
        .wait(1);
    assert!(
        h.world
            .data()
            .nodes
            .detail("local")
            .unwrap()
            .volumes
            .is_empty()
    );
    let left = on_runtime(&h, async |runtime| {
        runtime.disk_usage().await.unwrap().volumes
    });
    assert!(left.is_empty(), "{left:?}");
    assert!(history_lines(&h)[0].starts_with("admin deleted the volume pg-archive"));
    assert_eq!(h.world.data().audit[0].action, "delete_volume");
    sound(&h);
}

// ---- a command inside a container ----

#[test]
fn a_command_runs_inside_a_running_container_and_is_kept_with_who_ran_it() {
    let mut h = shop_live("run");
    h.open(Route::Container("shop-web-r1-0".into()))
        .press("Terminal")
        .type_into("Command", "echo hello from inside")
        .press("Run")
        .wait(1);
    let data = h.world.data();
    let ran = &data.nodes.ran[0];
    assert_eq!(ran.container, "shop-web-r1-0");
    assert_eq!(ran.output, "hello from inside");
    assert_eq!((ran.exit, ran.by.as_str()), (0, "admin"));
    assert!(h.sees("$ echo hello from inside"), "{}", h.text());
    assert_eq!(data.audit[0].action, "run_in_container");

    h.type_into("Command", "exit 3").press("Run").wait(1);
    assert_eq!(h.world.data().nodes.ran[0].exit, 3, "the exit code is kept");
    sound(&h);
}

#[test]
fn nothing_runs_in_a_container_that_is_gone_stopped_or_given_nonsense() {
    let mut h = shop_live("run-refused");
    let command = |container: &str, command: &str| Cmd::Run {
        container: container.into(),
        command: command.into(),
    };
    assert_eq!(
        refused(&mut h, command("shop-web-r9-0", "ls")),
        (
            Why::Missing,
            "shop-web-r9-0 no longer exists, so nothing can be run in it.".into()
        )
    );
    assert_eq!(
        refused(&mut h, command("shop-web-r1-0", "   ")),
        (Why::Invalid, "There is no command to run.".into())
    );
    assert_eq!(
        refused(&mut h, command("shop-web-r1-0", &"x".repeat(501))),
        (
            Why::Invalid,
            "That command is longer than 500 characters. Put it in a script in the image.".into()
        )
    );
    h.world.crash("shop-web-r1-0", 1);
    h.wait(1);
    assert_eq!(
        refused(&mut h, command("shop-web-r1-0", "ls")),
        (
            Why::Refused,
            "shop-web-r1-0 is exited, so nothing can be run in it right now.".into()
        )
    );
}

#[test]
fn what_a_command_printed_is_shown_and_never_on_the_disk() {
    let mut h = shop_live("run-output");
    h.world.mock.respond_to_exec(|_| ExecReply {
        stdout: b"API_KEY=s3cr3t-value".to_vec(),
        ..ExecReply::default()
    });
    let env = Cmd::Run {
        container: "shop-web-r1-0".into(),
        command: "env".into(),
    };
    run(&mut h, env).unwrap();
    h.wait(6);
    let ran = h.world.engine.view(&admin()).1.nodes.ran;
    assert_eq!(ran[0].output, "API_KEY=s3cr3t-value");

    let state = h.world.dir.join("state.json");
    let saved = std::fs::read_to_string(&state).unwrap();
    assert!(!saved.contains("s3cr3t-value"));
    // Nor the command lines of the server's programs, which may hold one too.
    assert!(
        h.world.data().nodes.details[0].processes[0]
            .what
            .contains("dockerd -H")
    );
    assert!(!saved.contains("dockerd -H"));
    let token = Actor {
        through: Through::Bootstrap,
        ..admin()
    };
    let seen = h.world.engine.view(&token).1.nodes;
    let program = &seen.details[0].processes[0];
    assert_eq!((&*program.name, &*program.what), ("dockerd", ""));
    assert!(seen.ran.is_empty());

    // What an older version left in the file goes at the next start.
    let older = saved.replacen(
        r#""ran":[]"#,
        r#""ran":[{"container":"shop-web-r1-0","command":"env","output":"API_KEY=older-value","exit":0,"at":0,"by":"admin"}]"#,
        1,
    );
    assert_ne!(older, saved);
    std::fs::write(&state, older).unwrap();
    let Harness { world, .. } = h;
    let sim = world.restart(true);
    assert!(sim.data().nodes.ran.is_empty());
    let saved = std::fs::read_to_string(&state).unwrap();
    assert!(!saved.contains("older-value"));
}

// ---- figures over a longer stretch ----

/// Feeds the container figures for `seconds`, a second at a time.
fn measure(h: &mut Harness<Sim>, container: &str, seconds: u64) {
    let id = runtime_id(h, container);
    for second in 0..seconds {
        h.world.engine.record_usage(
            "local",
            id.clone(),
            Usage {
                cores: Some(0.25 + (second % 2) as f64 * 0.5),
                memory: Some(100.0 * 1_048_576.0),
            },
        );
        h.wait(1);
    }
}

fn load(h: &mut Harness<Sim>, range: Range, end: Timestamp) -> Outcome {
    run(
        h,
        Cmd::LoadSeries {
            container: "shop-web-r1-0".into(),
            range,
            end,
        },
    )
}

#[test]
fn a_longer_stretch_shows_what_was_measured_and_says_why_the_rest_is_empty() {
    let mut h = shop_live("series");
    measure(&mut h, "shop-web-r1-0", 180);
    let now = h.world.data().now;
    load(&mut h, Range::Hour, now).unwrap();
    let series = h.world.data().nodes.series.unwrap();
    assert_eq!(series.cpu.len(), Range::POINTS);
    let last = series.cpu[Range::POINTS - 2].unwrap();
    assert!(
        (last - 0.5).abs() < 0.01,
        "an average of the minute: {last}"
    );
    assert_eq!(series.memory[Range::POINTS - 2], Some(100.0 * 1_048_576.0));
    assert_eq!(series.cpu[0], None, "nothing ran an hour ago");
    assert!(
        series
            .notes
            .iter()
            .any(|note| note.contains("this container started then")),
        "{:?}",
        series.notes
    );
    let marks: Vec<&str> = series.marks.iter().map(|(_, what)| what.as_str()).collect();
    assert!(marks.contains(&"Started with v1"), "{marks:?}");
    assert!(marks.contains(&"Deploy 1 of v1"), "{marks:?}");

    // The page draws it, with its notes.
    h.open(Route::Container("shop-web-r1-0".into()))
        .press("1 h")
        .wait(1);
    assert!(h.sees("this container started then"), "{}", h.text());
    sound(&h);
}

#[test]
fn each_viewer_keeps_the_figures_they_asked_for() {
    let mut h = shop_live("series-viewers");
    let now = h.world.data().now;
    load(&mut h, Range::Hour, now).unwrap();
    let marin = Actor {
        name: "Marin J.".into(),
        ..admin()
    };
    let theirs = Cmd::LoadSeries {
        container: "shop-web-r1-0".into(),
        range: Range::Day,
        end: now,
    };
    h.world
        .engine
        .execute(&marin, Command::Nodes(theirs))
        .unwrap();
    let shown = |actor: &Actor| {
        let series = h.world.engine.view(actor).1.nodes.series;
        series.map(|series| series.range)
    };
    assert_eq!(shown(&admin()), Some(Range::Hour));
    assert_eq!(shown(&marin), Some(Range::Day));
    assert!(h.world.engine.snapshot().1.nodes.series.is_none());
}

#[test]
fn a_restart_is_still_shown_once_the_container_runs_again() {
    let mut h = shop_live("restarted");
    let container = |h: &Harness<Sim>| h.world.data().container("shop-web-r1-0").unwrap().clone();
    let started = container(&h).started;
    h.wait(60);
    h.world.crash("shop-web-r1-0", 137);
    h.wait(180);
    let now = container(&h);
    assert_eq!((now.state, now.restarts), (ContainerState::Running, 1));
    assert_eq!(now.started, started, "a restart does not move the start");

    let end = h.world.data().now;
    load(&mut h, Range::Hour, end).unwrap();
    let marks = h.world.data().nodes.series.unwrap().marks;
    let at = |what: &str| {
        marks
            .iter()
            .find(|(_, mark)| mark == what)
            .map(|(at, _)| *at)
    };
    let (start, restart) = (at("Started with v1"), at("Restarted, exit 137"));
    assert!(restart > start && start.is_some(), "{marks:?}");
    h.open(Route::Container("shop-web-r1-0".into()));
    assert!(h.sees("Restarted, for the 1st time."), "{}", h.text());
    sound(&h);
}

#[test]
fn figures_survive_a_restart_of_havn() {
    let mut h = shop_live("series-restart");
    measure(&mut h, "shop-web-r1-0", 120);
    let Harness { world, .. } = h;
    let mut h = world.restart(true).harness(Route::Fleet);
    h.wait(1);
    let now = h.world.data().now;
    load(&mut h, Range::Hour, now).unwrap();
    let series = h.world.data().nodes.series.unwrap();
    assert!(series.cpu.iter().flatten().count() >= 2, "{:?}", series.cpu);
}

#[test]
fn a_stretch_in_the_future_or_older_than_kept_is_refused() {
    let mut h = shop_live("series-refused");
    let now = h.world.data().now.as_millis();
    assert_eq!(
        load(&mut h, Range::Day, Timestamp::from_millis(now + 120_000))
            .unwrap_err()
            .message,
        "That time has not come yet, so there are no figures for it."
    );
    let long_ago = now - (Range::KEPT_SECS as i64 + 86_400) * 1_000;
    assert_eq!(
        load(&mut h, Range::Day, Timestamp::from_millis(long_ago))
            .unwrap_err()
            .message,
        "Figures are kept for 13 months. That is further back."
    );
    let gone = run(
        &mut h,
        Cmd::LoadSeries {
            container: "shop-web-r7-0".into(),
            range: Range::Hour,
            end: Timestamp::from_millis(now),
        },
    )
    .unwrap_err();
    assert_eq!(gone.why, Why::Missing);
    assert!(load(&mut h, Range::Year, Timestamp::from_millis(now)).is_ok());
    assert!(
        h.world
            .data()
            .audit
            .iter()
            .all(|entry| entry.action != "load_series"),
        "reading is not audited"
    );
}

// ---- what this version does not do ----

#[test]
fn the_pages_leave_out_what_a_server_never_fills() {
    let mut h = shop_live("left-out");
    let without = |h: &Harness<Sim>, words: &[&str]| {
        for words in words {
            assert!(!h.sees(words), "{words}: {}", h.text());
        }
        sound(h);
    };
    h.open(Route::Node("local".into()));
    without(&h, &["No services reported"]);
    h.open(Route::Admin(AdminTab::Nodes));
    assert!(h.sees("nowhere to move anything"), "{}", h.text());
    // No other server gets to this Havn, which has no https address.
    h.press("Make a join token").wait(1);
    assert!(h.sees("No other server can join yet"), "{}", h.text());
    without(&h, &["install.sh", "No app would run on it"]);
    h.press("Windows").wait(1);
    assert!(h.sees("No app would run on it"), "{}", h.text());
    h.open(Route::Attention(AttentionTab::Settings));
    assert!(h.sees("Restart loop"), "{}", h.text());
    without(&h, &["Agent behind", "Planned work", "planned work"]);
    h.open(Route::Analytics);
    assert!(h.sees("Usual p95"), "{}", h.text());
    without(&h, &["Slow", "slowly", "What each release did"]);
}

// ---- what needs more than one server ----

#[test]
fn what_needs_another_server_or_a_privileged_agent_is_refused_with_the_reason() {
    let mut h = shop_live("refused");
    let node = || "local".to_owned();
    assert_eq!(
        refused(&mut h, Cmd::Reboot { node: node(), empty_first: false }),
        (
            Why::Refused,
            "Havn cannot reboot local itself yet. Reboot it from its console; Havn notices when it is back.".into()
        )
    );
    assert_eq!(
        refused(&mut h, Cmd::Empty { node: node() }),
        (
            Why::NoRoom,
            "There is no other server to move its containers to.".into()
        )
    );
    assert_eq!(
        refused(&mut h, Cmd::Remove { node: node() }),
        (
            Why::Refused,
            "local runs Havn itself, so it cannot be removed. To move Havn, restore a backup of it on another server with `havn restore`."
                .into()
        )
    );
    assert_eq!(
        refused(&mut h, Cmd::GiveUpOn { node: node() }),
        (
            Why::Conflict,
            "local is reporting again, so there is nothing to give up on.".into()
        )
    );
    assert_eq!(
        refused(
            &mut h,
            Cmd::StartService {
                node: node(),
                service: "sshd".into()
            }
        ),
        (
            Why::Refused,
            "Havn does not start operating-system services yet. Start sshd on local itself.".into()
        )
    );
    assert_eq!(
        refused(
            &mut h,
            Cmd::Close {
                node: "tor-9".into()
            }
        ),
        (
            Why::Missing,
            "There is no server called tor-9. It may have been removed.".into()
        )
    );
    let data = h.world.data();
    assert!(data.nodes.join.is_none());
    assert_eq!(data.cluster.nodes.len(), 1);
    assert_eq!(
        data.cluster
            .of_app("shop")
            .filter(|c| c.state == ContainerState::Running)
            .count(),
        1
    );
    assert_eq!(
        data.audit[0].action, "close_node",
        "refusals are audited too"
    );
}

#[test]
fn a_server_that_has_yet_to_connect_is_shown_without_made_up_figures() {
    let mut h = shop_live("yet-to-connect");
    let command = run(&mut h, Cmd::NewJoinToken).unwrap().value.unwrap();
    let joining = Joining {
        token: command.rsplit(' ').next().unwrap().to_owned(),
        name: "fra-2".to_owned(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        windows: false,
    };
    h.world.engine.join(joining, "192.0.2.7").unwrap();
    h.wait(2);
    for path in ["/nodes", "/nodes/fra-2", "/overview", "/system"] {
        h.open(Route::parse(path));
        let text = h.text();
        assert!(
            !text.contains("NaN") && !text.contains("inf%"),
            "{path}: {text}"
        );
    }
    h.open(Route::Node("fra-2".into()));
    assert!(h.sees("Joined."), "{}", h.text());

    let agent = havn_ui_contract::data::system::Cmd::UpdateAgent {
        node: "fra-2".into(),
    };
    let refusal = h.world.engine.execute(&admin(), agent.into()).unwrap_err();
    assert!(refusal.message.contains("installer"), "{}", refusal.message);
}

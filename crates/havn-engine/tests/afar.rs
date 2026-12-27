//! What Havn does with the data and the images of a server that joined, where
//! nothing of it is on the disk of Havn's own: databases, backups of volumes,
//! scans of images.

#![allow(clippy::unwrap_used)]

#[path = "afar/databases.rs"]
mod of_databases;
mod support;

use std::sync::{Arc, Mutex};

use havn_engine::SERVICE_LABEL;
use havn_runtime_api::{ContainerRuntime as _, ContainerSpec, ImageRef, Mount, MountSource};
use havn_runtime_mock::{ExecReply, MockRuntime};
use havn_types::ContainerId;
use havn_ui_contract::data::databases::{self, Backup, Finished};
use havn_ui_contract::data::deploys::{self, Deploy, DeployState, StepKind};
use havn_ui_contract::data::nodes::{Cmd, Junk};
use havn_ui_contract::data::system::{self, Rule};
use havn_ui_contract::data::volumes::{self, Backups};
use havn_ui_contract::data::{apps, config, nodes};

use support::servers::{Havn, there};

const CLEAN: &str = r#"{"SchemaVersion": 2,
    "Metadata": {"OS": {"Family": "alpine", "Name": "3.20.1"}},
    "Results": [{"Target": "/tmp/image.tar (alpine 3.20.1)", "Class": "os-pkgs"}]
}"#;

fn close(havn: &Havn, node: &str) {
    havn.run(Cmd::Close { node: node.into() });
}

/// How often `mock` ran the scanner, which finds nothing.
fn scans(mock: &MockRuntime) -> Arc<Mutex<usize>> {
    let count = Arc::new(Mutex::new(0));
    let ran = count.clone();
    mock.respond_to_exec(move |call| {
        let is_scan = call.spec.command.iter().any(|word| word == "trivy");
        *ran.lock().unwrap() += usize::from(is_scan);
        ExecReply {
            stdout: CLEAN.as_bytes().to_vec(),
            ..ExecReply::default()
        }
    });
    count
}

/// What a deploy that failed says.
fn failure(deploy: &Deploy) -> &str {
    match &deploy.state {
        DeployState::Failed { reason } => reason,
        other => panic!("it is {other:?}"),
    }
}

/// The new server has no folder of Havn's to write to. What the old one hands
/// over is carried to Havn's own server and from there into the new one: all
/// it holds, and in a file of its own what no dump has.
#[tokio::test(start_paused = true)]
async fn an_upgrade_into_new_files_goes_by_way_of_havns_own_server() {
    let (postgres, redis) = (databases::Kind::Postgres, databases::Kind::Redis);
    upgrade_into_new_files(postgres, "17.12", "18.7", "settings").await;
    upgrade_into_new_files(redis, "7.4.12", "8.12.2", "users").await;
}

async fn upgrade_into_new_files(kind: databases::Kind, from: &str, to: &str, second: &str) {
    let of_all = |name: &str| format!("/havn-backups/upgrade/{name}.partial");
    let files = [
        (of_all("all"), b"all the rows".to_vec()),
        (of_all(second), b"what is set".to_vec()),
    ];
    let havn = Havn::start(&format!("afar-upgrade-{second}")).await;
    let (fra, _) = havn.join("fra-2").await;
    let written = files.clone();
    fra.respond_to_exec(move |call| {
        let command = &call.spec.command;
        let mentions = |what: &str| command.iter().any(|word| word.contains(what));
        let file = written
            .iter()
            .find(|(path, _)| command.last() == Some(path));
        let file = file.map_or(Vec::new(), |(_, content)| content.clone());
        ExecReply {
            stdout: match command[0].as_str() {
                "cat" => file,
                "du" => b"40960\t/data\n".to_vec(),
                _ if mentions("wc -c") => format!("{}\n", file.len()).into_bytes(),
                "psql" => b"7\n".to_vec(),
                _ if mentions("INFO keyspace") => b"7\n".to_vec(),
                _ => Vec::new(),
            },
            ..ExecReply::default()
        }
    });
    havn.shop(1).await;
    havn.run(databases::Cmd::Create {
        name: "db-shop".into(),
        kind,
        version: from.into(),
        node: "fra-2".into(),
        memory_mib: 512,
        disk_gib: 5,
        nightly: false,
        link: "shop".into(),
    });
    havn.pass(30).await;
    let before = fra.volumes();

    havn.run(databases::Cmd::Upgrade {
        name: "db-shop".into(),
        to: to.into(),
    });
    havn.pass(240).await;
    let data = havn.data();
    let database = data.databases.get("db-shop").unwrap();
    assert_eq!(database.operation, None, "{:?}", database.finished);
    let finished = database.finished.clone().unwrap();
    assert!(finished.ok, "{finished:?}");
    assert_eq!(database.version, to);

    let typed = fra.typed();
    for (path, content) in &files {
        let mut taken_in = typed.iter().filter(|(command, _)| command.contains(path));
        assert!(taken_in.any(|(_, given)| given == content), "{typed:?}");
    }
    let volumes = fra.volumes();
    let new = volumes.iter().filter(|name| !before.contains(name)).count();
    assert_eq!(new, 1, "the new files: {volumes:?}");
    assert!(before.iter().all(|name| volumes.contains(name)));
    assert!(havn.own.volumes().is_empty(), "nothing is made here");
    let upgrade = havn.dir.join("backups/db-shop/upgrade");
    assert!(!upgrade.exists(), "what was handed over is not left here");

    // It is on the new files, also once that server left and is back.
    havn.run(Cmd::Remove {
        node: "fra-2".into(),
    });
    havn.pass(90).await;
    assert!(havn.data().node("fra-2").is_none());
    havn.admit("fra-2");
    havn.connect("fra-2", &fra);
    havn.pass(60).await;
    let database = havn.data().databases.get("db-shop").unwrap().clone();
    assert!(!database.lost && database.trouble().is_none());
    assert_eq!(fra.labelled(SERVICE_LABEL, "db:db-shop").len(), 1);

    // Nothing of a deleted one stays there.
    havn.run(databases::Cmd::Delete {
        name: "db-shop".into(),
        apps_may_break: true,
    });
    havn.pass(60).await;
    assert!(fra.volumes().is_empty(), "{:?}", fra.volumes());
}

fn held(havn: &Havn, volume: &str) -> Backups {
    havn.data().volumes.get(volume).unwrap().clone()
}

/// The shop on fra-2 with a volume, which has the file `notes` on it. Answers
/// the volume's name.
async fn shop_with_a_volume(havn: &Havn, fra: &MockRuntime) -> String {
    close(havn, "local");
    havn.shop(1).await;
    havn.run(config::Cmd::AddVolume {
        app: "shop".into(),
        process: "web".into(),
        mount: "/data".into(),
        size_gib: 1,
    });
    restart_shop(havn);
    havn.pass(30).await;
    let volume = havn.data().config.of("shop").unwrap().volumes[0].clone();
    assert_eq!((volume.node.as_str(), volume.made), ("fra-2", true));
    write(fra, &volume.name, b"first");
    volume.name
}

fn restart_shop(havn: &Havn) {
    havn.run(apps::Cmd::Restart {
        app: "shop".into(),
        process: "web".into(),
    });
}

async fn back_up(havn: &Havn, volume: &str) -> Backup {
    havn.run(volumes::Cmd::BackUp {
        volume: volume.into(),
    });
    havn.pass(30).await;
    let held = held(havn, volume);
    let finished = held.finished.unwrap();
    assert!(finished.ok, "{finished:?}");
    held.backups[0].clone()
}

fn begin_restore(havn: &Havn, volume: &str, backup: u32) {
    havn.run(volumes::Cmd::RestoreOver {
        volume: volume.into(),
        backup,
        over: volume.into(),
    });
}

/// How a restore of `backup` over `volume` ends.
async fn restore(havn: &Havn, volume: &str, backup: u32) -> Finished {
    begin_restore(havn, volume, backup);
    havn.pass(60).await;
    held(havn, volume).finished.unwrap()
}

/// `volume` as a container engine calls it.
fn in_engine(volume: &str) -> String {
    format!("havn-vol-{volume}")
}

fn write(mock: &MockRuntime, volume: &str, notes: &[u8]) {
    let volume = in_engine(volume);
    mock.write_to_volume(&volume, "notes", notes).unwrap();
}

fn notes(mock: &MockRuntime, volume: &str) -> Option<Vec<u8>> {
    let files = mock.files_on_volume(&in_engine(volume));
    files.get("notes").cloned()
}

async fn remove(havn: &Havn) {
    havn.run(Cmd::Remove {
        node: "fra-2".into(),
    });
    havn.pass(90).await;
    assert!(havn.data().node("fra-2").is_none());
}

/// A server with what is on `mock` joins as fra-2, which was removed.
async fn join_again(havn: &Havn, mock: &MockRuntime) {
    havn.admit("fra-2");
    havn.connect("fra-2", mock);
    havn.pass(30).await;
}

/// Another computer takes the name of fra-2, so what was on its volumes is
/// lost.
async fn replace(havn: &Havn) -> MockRuntime {
    remove(havn).await;
    let empty = MockRuntime::default();
    join_again(havn, &empty).await;
    empty
}

/// The container `volume` was copied through stays on `mock`, as when the
/// connection breaks meanwhile.
async fn leave_helper(mock: &MockRuntime, volume: &str, labels: &[&str]) {
    let image = ImageRef::parse("ghcr.io/acme/shop:1.0").unwrap();
    mock.pull(&image, None).await.unwrap();
    let mut left = ContainerSpec::new("havn-copy", image);
    let volume = in_engine(volume);
    let labels = labels.iter().map(|label| (*label).to_owned());
    left.labels = labels.map(|label| (label, volume.clone())).collect();
    left.mounts.push(Mount {
        source: MountSource::Volume(volume),
        target: "/havn-volume".to_owned(),
        read_only: false,
    });
    mock.create(&left).await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_volume_is_backed_up_here_and_restored_there() {
    let havn = Havn::start("afar-volume").await;
    let (fra, number) = havn.join("fra-2").await;
    let volume = shop_with_a_volume(&havn, &fra).await;
    let backup = back_up(&havn, &volume).await;
    assert!(backup.size.bytes() > 0);
    assert!(havn.own.volumes().is_empty(), "nothing is made here");

    write(&fra, &volume, b"ruined");
    let finished = restore(&havn, &volume, backup.id).await;
    assert!(finished.ok, "{finished:?}");
    assert_eq!(notes(&fra, &volume).unwrap(), b"first");
    assert_eq!(havn.containers("fra-2").len(), 1, "the app runs again");

    // While its server is away nothing is copied, and it is said why.
    havn.disconnect("fra-2", number, "it went away");
    havn.pass(200).await;
    let refused = havn.try_run(volumes::Cmd::BackUp {
        volume: volume.clone(),
    });
    let Err(refusal) = refused else {
        havn.pass(400).await;
        let finished = held(&havn, &volume).finished.unwrap();
        assert!(!finished.ok, "{finished:?}");
        panic!("it was begun, and then said: {finished:?}");
    };
    assert!(refusal.message.contains("fra-2"), "{}", refusal.message);
}

/// Given up, it would leave the app stopped for a server that restarted.
#[tokio::test(start_paused = true)]
async fn a_restore_that_touched_the_volume_waits_for_its_server() {
    let havn = Havn::start("afar-volume-waits").await;
    let (fra, number) = havn.join("fra-2").await;
    let volume = shop_with_a_volume(&havn, &fra).await;
    let backup = back_up(&havn, &volume).await;
    write(&fra, &volume, b"second");

    fra.refuse_copies(1);
    begin_restore(&havn, &volume, backup.id);
    while notes(&fra, &volume).is_some() {
        havn.pass(1).await;
    }
    havn.disconnect("fra-2", number, "it restarts");
    havn.pass(900).await;
    let waits = held(&havn, &volume);
    assert_eq!(waits.broken, None, "{:?}", waits.finished);
    assert!(waits.operation.is_some());

    havn.connect("fra-2", &fra);
    havn.pass(90).await;
    let finished = held(&havn, &volume).finished.unwrap();
    assert!(finished.text.contains("was put back"), "{finished:?}");
    assert_eq!(notes(&fra, &volume).unwrap(), b"second");
    assert_eq!(havn.containers("fra-2").len(), 1);
}

#[tokio::test(start_paused = true)]
async fn no_new_volume_is_begun_on_a_server_that_is_away() {
    let havn = Havn::start("afar-volume-new").await;
    let (fra, number) = havn.join("fra-2").await;
    let volume = shop_with_a_volume(&havn, &fra).await;
    let backup = back_up(&havn, &volume).await;
    let refusal = || {
        let restore = havn.try_run(volumes::Cmd::RestoreAsNew {
            volume: volume.clone(),
            backup: backup.id,
            app: "shop".into(),
            process: "web".into(),
            mount: "/old".into(),
        });
        restore.unwrap_err().message
    };
    havn.disconnect("fra-2", number, "it went away");
    havn.pass(90).await;
    let why = refusal();
    assert!(why.contains("fra-2, which is not reporting"), "{why}");
    remove(&havn).await;
    let why = refusal();
    assert!(why.contains("fra-2, which was removed"), "{why}");
}

#[tokio::test(start_paused = true)]
async fn a_new_volume_goes_with_the_server_it_was_being_filled_on() {
    let havn = Havn::start("afar-volume-gone").await;
    let (fra, number) = havn.join("fra-2").await;
    let volume = shop_with_a_volume(&havn, &fra).await;
    let backup = back_up(&havn, &volume).await;
    havn.run(config::Cmd::RemoveVolume {
        app: "shop".into(),
        name: volume.clone(),
    });
    restart_shop(&havn);
    havn.pass(60).await;
    assert!(fra.volumes().is_empty(), "{:?}", fra.volumes());

    havn.run(volumes::Cmd::RestoreAsNew {
        volume: volume.clone(),
        backup: backup.id,
        app: "shop".into(),
        process: "web".into(),
        mount: "/data".into(),
    });
    havn.disconnect("fra-2", number, "it went away");
    havn.pass(90).await;
    remove(&havn).await;
    havn.pass(400).await;
    let finished = held(&havn, &volume).finished.unwrap();
    assert!(!finished.ok, "{finished:?}");
    let deleted = havn.data().config.deleted_volumes;
    assert!(deleted.is_empty(), "{deleted:?}");
}

/// Nobody asks its server to delete anything, so that is not claimed. What
/// the volume was copied through does not keep it there for good either.
#[tokio::test(start_paused = true)]
async fn what_a_removed_server_keeps_of_a_deleted_volume_can_be_cleaned_up() {
    let havn = Havn::start("afar-volume-left").await;
    let (fra, number) = havn.join("fra-2").await;
    let volume = shop_with_a_volume(&havn, &fra).await;
    havn.disconnect("fra-2", number, "it went away");
    havn.pass(90).await;
    remove(&havn).await;
    let deleted = havn.try_run(config::Cmd::RemoveVolume {
        app: "shop".into(),
        name: volume.clone(),
    });
    let note = deleted.unwrap().note.unwrap();
    assert!(
        note.contains("Its data stays on the disks of fra-2, which was removed."),
        "{note}"
    );
    assert!(havn.data().config.deleted_volumes.is_empty());
    assert_eq!(fra.volumes(), [in_engine(&volume)]);

    leave_helper(&fra, &volume, &["havn.copies-volume"]).await;
    join_again(&havn, &fra).await;
    havn.pass(60).await;
    let detail = || havn.data().nodes.detail("fra-2").unwrap().clone();
    let leftovers = detail().leftovers;
    let stopped = leftovers.iter().find(|left| left.kind == Junk::Stopped);
    let items = &stopped.unwrap().items;
    assert!(
        items.iter().any(|(name, _)| name == "havn-copy"),
        "{items:?}"
    );
    havn.run(Cmd::CleanUp {
        node: "fra-2".into(),
        kind: Junk::Stopped,
    });
    // The container that is back has it open.
    restart_shop(&havn);
    havn.pass(90).await;
    let unused = detail().volumes;
    let is_it = |unused: &str| unused == in_engine(&volume);
    assert!(unused.iter().any(|one| is_it(&one.name)), "{unused:?}");
}

/// Another computer took the name of the server, so what was on the volume is
/// gone. The backup is not.
#[tokio::test(start_paused = true)]
async fn a_lost_volume_comes_back_from_its_backup() {
    let havn = Havn::start("afar-volume-lost").await;
    let (fra, _) = havn.join("fra-2").await;
    let volume = shop_with_a_volume(&havn, &fra).await;
    let backup = back_up(&havn, &volume).await;
    write(&fra, &volume, b"second");
    back_up(&havn, &volume).await;
    let empty = replace(&havn).await;

    assert!(held(&havn, &volume).volume.lost);
    assert!(empty.volumes().is_empty(), "nothing is made in its place");
    let refused = havn.try_run(volumes::Cmd::BackUp {
        volume: volume.clone(),
    });
    let why = refused.unwrap_err().message;
    assert!(why.contains("does not have it any more"), "{why}");

    let finished = restore(&havn, &volume, backup.id).await;
    assert!(finished.ok, "{finished:?}");
    // What the app wrote after the newest backup is in none.
    let claims = finished.text.contains("What was on it before");
    assert!(!claims, "{finished:?}");
    let of_app = havn.data().config.of("shop").unwrap().volumes[0].clone();
    assert!(of_app.made && !of_app.lost);
    assert_eq!(notes(&empty, &volume).unwrap(), b"first");
    assert_eq!(havn.containers("fra-2").len(), 1);
    let kept = held(&havn, &volume).backups;
    assert_eq!(kept.len(), 2, "there was nothing to back up before that");
}

/// The app starts neither on a part of the files nor on a backup that nobody
/// chose.
#[tokio::test(start_paused = true)]
async fn a_restore_over_a_lost_volume_that_breaks_off_leaves_it_lost() {
    let havn = Havn::start("afar-volume-half").await;
    let (fra, _) = havn.join("fra-2").await;
    let volume = shop_with_a_volume(&havn, &fra).await;
    let backup = back_up(&havn, &volume).await;
    back_up(&havn, &volume).await;
    let empty = replace(&havn).await;

    empty.refuse_copies(1);
    let finished = restore(&havn, &volume, backup.id).await;
    assert!(!finished.ok && finished.text.contains("Nothing was changed."));
    assert!(held(&havn, &volume).volume.lost);
    assert!(empty.volumes().is_empty(), "{:?}", empty.volumes());

    // Its connection broke before the half of it could be removed.
    let labels = ["havn.copies-volume", "havn.fills-volume"];
    leave_helper(&empty, &volume, &labels).await;
    write(&empty, &volume, b"fir");
    remove(&havn).await;
    join_again(&havn, &empty).await;
    assert!(held(&havn, &volume).volume.lost, "{:?}", havn.log("fra-2"));
    assert!(havn.containers("fra-2").is_empty());

    let finished = restore(&havn, &volume, backup.id).await;
    assert!(finished.ok, "{finished:?}");
    assert_eq!(notes(&empty, &volume).unwrap(), b"first");
}

/// The container `mock` makes as its `nth`.
fn container(nth: u32) -> ContainerId {
    ContainerId::new(format!("mock-{nth:08x}"))
}

/// A container engine makes the volume of a container if it is not there. An
/// empty one, and what is left of an earlier restore, would pass for whole
/// once the server joins again.
#[tokio::test(start_paused = true)]
async fn a_restore_that_does_not_get_to_a_lost_volume_leaves_nothing_of_it() {
    let havn = Havn::start("afar-volume-none").await;
    let (fra, _) = havn.join("fra-2").await;
    let volume = shop_with_a_volume(&havn, &fra).await;
    let backup = back_up(&havn, &volume).await;
    let empty = replace(&havn).await;

    // The first it makes only shows whether the image is fine.
    empty.refuse_removal(&container(1), true);
    let finished = restore(&havn, &volume, backup.id).await;
    assert!(!finished.ok, "{finished:?}");
    assert!(empty.volumes().is_empty(), "{:?}", empty.volumes());

    empty.refuse_removal(&container(1), false);
    let labels = ["havn.copies-volume", "havn.fills-volume"];
    leave_helper(&empty, &volume, &labels).await;
    write(&empty, &volume, b"fir");
    empty.refuse_removal(&container(3), true);
    let finished = restore(&havn, &volume, backup.id).await;
    assert!(!finished.ok, "{finished:?}");
    assert!(empty.volumes().is_empty(), "{:?}", empty.volumes());
}

/// What a volume is filled through says that it is not whole. The app writes
/// to it only once that is gone: else all it wrote would be lost when the
/// server joins again.
#[tokio::test(start_paused = true)]
async fn a_restored_volume_does_not_pass_for_half_filled() {
    let havn = Havn::start("afar-volume-whole").await;
    let (fra, _) = havn.join("fra-2").await;
    let volume = shop_with_a_volume(&havn, &fra).await;
    let backup = back_up(&havn, &volume).await;
    let empty = replace(&havn).await;

    empty.refuse_removal(&container(2), true);
    let finished = restore(&havn, &volume, backup.id).await;
    assert!(!finished.ok, "{finished:?}");
    assert!(held(&havn, &volume).volume.lost);

    empty.refuse_removal(&container(2), false);
    let finished = restore(&havn, &volume, backup.id).await;
    assert!(finished.ok, "{finished:?}");
    write(&empty, &volume, b"later");
    remove(&havn).await;
    join_again(&havn, &empty).await;
    assert!(!held(&havn, &volume).volume.lost, "{:?}", havn.log("fra-2"));
    assert_eq!(notes(&empty, &volume).unwrap(), b"later");
}

/// The image the app runs from went with the server, and no deploy gets to
/// its end while the volume is lost.
#[tokio::test(start_paused = true)]
async fn a_lost_volume_of_an_app_havn_built_comes_back_after_a_build() {
    let havn = Havn::start("afar-volume-built").await;
    let (fra, _) = havn.join("fra-2").await;
    let volume = shop_with_a_volume(&havn, &fra).await;
    havn.build();
    havn.pass(60).await;
    assert_eq!(havn.newest_deploy().state, DeployState::Succeeded);
    let backup = back_up(&havn, &volume).await;
    let empty = replace(&havn).await;

    let finished = restore(&havn, &volume, backup.id).await;
    assert!(!finished.ok && finished.text.contains("Deploy shop again"));
    havn.build();
    havn.pass(60).await;
    let deploy = havn.newest_deploy();
    let why = failure(&deploy);
    assert!(why.contains("does not have its volume"), "{why}");

    let finished = restore(&havn, &volume, backup.id).await;
    assert!(finished.ok, "{finished:?}");
    assert_eq!(notes(&empty, &volume).unwrap(), b"first");
    havn.build();
    havn.pass(60).await;
    assert_eq!(havn.newest_deploy().state, DeployState::Succeeded);
}

async fn with_a_rule(test: &str) -> (Havn, MockRuntime, u64) {
    let havn = Havn::start(test).await;
    let (fra, number) = havn.join("fra-2").await;
    havn.run(system::Cmd::SetRule {
        rule: Rule::SecretScan,
        on: true,
    });
    havn.run(apps::Cmd::Create {
        name: "shop".into(),
    });
    (havn, fra, number)
}

/// Has the image of the shop built on fra-2, until it is to be scanned there.
async fn built_there(havn: &Havn) {
    close(havn, "local");
    havn.build();
    for _ in 0..10 {
        havn.pass(1).await;
        let deploy = havn.newest_deploy();
        if deploy
            .current()
            .is_some_and(|step| step.kind == StepKind::Scan)
        {
            return;
        }
    }
    panic!("{:?}", havn.newest_deploy());
}

#[tokio::test(start_paused = true)]
async fn an_image_is_scanned_where_it_is_needed_next() {
    let (havn, fra, _) = with_a_rule("afar-scan").await;
    let (here, away) = (scans(&havn.own), scans(&fra));
    close(&havn, "local");
    havn.deploy("ghcr.io/acme/shop:1.0");
    havn.pass(30).await;
    assert_eq!(havn.newest_deploy().state, DeployState::Succeeded);
    assert_eq!((*here.lock().unwrap(), *away.lock().unwrap()), (0, 1));

    // One that Havn builds is scanned on the server that built it, and that
    // it carries on to another does not make it another image.
    havn.build();
    havn.pass(60).await;
    assert_eq!(havn.newest_deploy().state, DeployState::Succeeded);
    assert_eq!((*here.lock().unwrap(), *away.lock().unwrap()), (0, 2));
    let running = havn.containers("fra-2");
    assert_eq!(there(&fra, &running).len(), running.len());
}

#[tokio::test(start_paused = true)]
async fn a_scan_does_not_wait_for_a_server_that_is_no_more() {
    let (havn, fra, number) = with_a_rule("afar-scan-gone").await;
    let here = scans(&havn.own);
    fra.hang_exec("/bin/sh");
    close(&havn, "local");
    havn.deploy("ghcr.io/acme/shop:1.0");
    havn.pass(20).await;
    assert!(havn.newest_deploy().state.is_active());

    havn.disconnect("fra-2", number, "it went away");
    havn.pass(20).await;
    havn.run(Cmd::Remove {
        node: "fra-2".into(),
    });
    havn.run(Cmd::Open {
        node: "local".into(),
    });
    havn.pass(3).await;
    let deploy = havn.newest_deploy();
    let why = failure(&deploy);
    assert!(
        why.contains("fra-2 was removed before that was done"),
        "{why}"
    );

    havn.deploy("ghcr.io/acme/shop:1.0");
    havn.pass(30).await;
    assert_eq!(havn.newest_deploy().state, DeployState::Succeeded);
    assert_eq!(*here.lock().unwrap(), 1);
}

/// The connection to fra-2 is lost, and with it the scanner's image, for which
/// the scan there waited.
fn cut_off(havn: &Havn, fra: &MockRuntime, number: u64) {
    havn.disconnect("fra-2", number, "it went away");
    fra.refuse_pulls(true);
    fra.hold_pulls(false);
}

/// It is back, and a scan there waits for that image again.
fn connect_again(havn: &Havn, fra: &MockRuntime) -> u64 {
    fra.hold_pulls(true);
    fra.refuse_pulls(false);
    havn.connect("fra-2", fra)
}

/// What a lost connection cuts off says nothing about the image, whether Havn
/// sees the server go or its agent is back between two looks.
#[tokio::test(start_paused = true)]
async fn a_scan_that_a_lost_connection_cut_off_is_done_again() {
    let (havn, fra, number) = with_a_rule("afar-scan-again").await;
    let away = scans(&fra);
    fra.hold_pulls(true);
    built_there(&havn).await;
    havn.pass(5).await;
    cut_off(&havn, &fra, number);
    havn.pass(5).await;
    let log = havn.deploy_log();
    assert!(havn.newest_deploy().state.is_active(), "{log:?}");
    assert!(log.last().unwrap().contains("fra-2"), "{log:?}");

    let number = connect_again(&havn, &fra);
    havn.pass(5).await;
    cut_off(&havn, &fra, number);
    havn.connect("fra-2", &fra);
    havn.pass(1).await;
    fra.refuse_pulls(false);
    havn.pass(30).await;
    let log = havn.deploy_log();
    assert_eq!(
        havn.newest_deploy().state,
        DeployState::Succeeded,
        "{log:?}"
    );
    assert_eq!(*away.lock().unwrap(), 1);
}

/// It may be the scan that brings the server down.
#[tokio::test(start_paused = true)]
async fn a_scan_that_is_cut_off_again_and_again_is_given_up() {
    let (havn, fra, number) = with_a_rule("afar-scan-endless").await;
    fra.hold_pulls(true);
    built_there(&havn).await;
    havn.pass(5).await;
    havn.clock.advance(20 * 60);
    cut_off(&havn, &fra, number);
    havn.pass(5).await;
    connect_again(&havn, &fra);
    havn.pass(5).await;
    assert!(havn.newest_deploy().state.is_active());
    havn.clock.advance(10 * 60);
    havn.pass(2).await;
    let deploy = havn.newest_deploy();
    let why = failure(&deploy);
    assert!(why.contains("it was not done within 30 minutes"), "{why}");
}

/// Deploys another app than the shop, on Havn's own server.
fn deploy_blog(havn: &Havn) {
    havn.run(Cmd::Open {
        node: "local".into(),
    });
    havn.run(apps::Cmd::Create {
        name: "blog".into(),
    });
    havn.run(deploys::Cmd::Start {
        app: "blog".into(),
        source: "image ghcr.io/acme/blog:1.0".into(),
        anyway: false,
    });
}

#[tokio::test(start_paused = true)]
async fn a_container_engine_that_hangs_holds_up_only_its_own_scan() {
    let (havn, fra, _) = with_a_rule("afar-scan-hangs").await;
    scans(&havn.own);
    fra.hang_exec("/bin/sh");
    close(&havn, "local");
    havn.deploy("ghcr.io/acme/shop:1.0");
    havn.pass(20).await;

    // Its agent stays connected.
    fra.go_silent(true);
    deploy_blog(&havn);
    havn.pass(40).await;
    assert!(havn.newest_deploy().state.is_active(), "it may be back");
    havn.pass(60).await;
    let deploy = havn.newest_deploy();
    let why = failure(&deploy);
    assert!(
        why.contains("fra-2 stopped reporting before that was done"),
        "{why}"
    );
    let data = havn.data();
    let blog = data.deploys.iter().find(|deploy| deploy.app == "blog");
    assert_eq!(blog.unwrap().state, DeployState::Succeeded);
}

#[tokio::test(start_paused = true)]
async fn a_deploy_waits_a_minute_for_the_server_that_has_its_image() {
    let (havn, _, _) = with_a_rule("afar-scan-silent").await;
    built_there(&havn).await;
    // Its agent does not find Havn again.
    let havn = havn.restart().await;
    scans(&havn.own);
    havn.pass(30).await;
    let log = havn.deploy_log();
    assert!(havn.newest_deploy().state.is_active(), "{log:?}");
    assert!(log.last().unwrap().contains("fra-2"), "{log:?}");
    havn.pass(60).await;
    let deploy = havn.newest_deploy();
    let why = failure(&deploy);
    assert!(
        why.contains("fra-2 stopped reporting before the image"),
        "{why}"
    );

    havn.run(Cmd::Open {
        node: "local".into(),
    });
    havn.deploy("ghcr.io/acme/shop:1.0");
    havn.pass(30).await;
    assert_eq!(havn.newest_deploy().state, DeployState::Succeeded);
}

#[tokio::test(start_paused = true)]
async fn a_deploy_waits_a_minute_for_the_only_server_that_may_have_room() {
    let havn = Havn::start("afar-room-silent").await;
    let (fra, number) = havn.join("fra-2").await;
    havn.run(apps::Cmd::Create {
        name: "shop".into(),
    });
    close(&havn, "local");
    let waits = "Waiting for room: fra-2 does not answer at the moment.";

    havn.disconnect("fra-2", number, "it went away");
    havn.pass(15).await;
    havn.deploy("ghcr.io/acme/shop:1.0");
    havn.pass(15).await;
    assert_eq!(havn.deploy_log().last().unwrap(), waits);
    let number = havn.connect("fra-2", &fra);
    havn.pass(30).await;
    assert_eq!(havn.newest_deploy().state, DeployState::Succeeded);

    havn.disconnect("fra-2", number, "it went away");
    havn.pass(15).await;
    havn.deploy("ghcr.io/acme/shop:2.0");
    havn.pass(15).await;
    assert_eq!(havn.deploy_log().last().unwrap(), waits);
    havn.pass(60).await;
    let deploy = havn.newest_deploy();
    let why = failure(&deploy);
    assert!(why.starts_with("No server has room for web"), "{why}");
}

/// It fails after that minute, whatever is being scanned elsewhere, and says
/// nothing after why.
#[tokio::test(start_paused = true)]
async fn a_deploy_whose_image_is_gone_does_not_wait_for_the_scan_of_another() {
    let (havn, _, _) = with_a_rule("afar-scan-in-line").await;
    built_there(&havn).await;
    let havn = havn.restart().await;
    havn.own.hang_exec("/bin/sh");
    deploy_blog(&havn);
    havn.pass(90).await;
    let deploy = havn.newest_deploy();
    let why = failure(&deploy);
    assert!(
        why.contains("fra-2 stopped reporting before the image"),
        "{why}"
    );
    assert_eq!(havn.deploy_log().last().unwrap(), why);
}

#[tokio::test(start_paused = true)]
async fn a_server_is_not_let_go_between_the_scan_of_an_image_and_its_use() {
    let (havn, fra, _) = with_a_rule("afar-scan-leaves").await;
    let away = scans(&fra);
    built_there(&havn).await;
    havn.run(Cmd::Open {
        node: "local".into(),
    });
    havn.run(Cmd::Remove {
        node: "fra-2".into(),
    });
    havn.pass(60).await;
    let log = havn.deploy_log();
    assert_eq!(
        havn.newest_deploy().state,
        DeployState::Succeeded,
        "{log:?}"
    );
    assert_eq!(*away.lock().unwrap(), 1);
    assert_eq!(havn.containers("local").len(), 1);
    assert!(havn.data().node("fra-2").is_none());
}

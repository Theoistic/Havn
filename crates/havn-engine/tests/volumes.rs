//! Backups of apps' volumes, against the real engine on the mock runtime,
//! which keeps what is on a volume and hands it out as a tar, as an engine
//! does.

#![allow(clippy::unwrap_used)]

mod support;

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use havn_engine::host::{HostLoad, HostSurvey};
use havn_engine::{Actor, Config, Contents, Host, HostProbe, Through, backup};
use havn_runtime_api::{ContainerRuntime, ContainerSpec, ImageRef, ListFilter, Mount, MountSource};
use havn_types::{ByteSize, ContainerId, Timestamp};
use havn_ui_contract::data::admin::{self, Scope, TokenKind};
use havn_ui_contract::data::alerts::{BackupsOf, Status};
use havn_ui_contract::data::audit::Via;
use havn_ui_contract::data::config::Health;
use havn_ui_contract::data::databases::{self, Backup, BackupKind, BackupState};
use havn_ui_contract::data::deploys::{self, DeployState};
use havn_ui_contract::data::target::Login;
use havn_ui_contract::data::volumes::{Backups, Cmd};
use havn_ui_contract::data::{Command, Outcome, Why, apps, config, system};
use havn_ui_core::Route;
use havn_ui_demo::Harness;
use support::{FakeRemote, Sim, admin, fresh_dir};

const DAY: u64 = 86_400;
const NAS: &str = "sftp://nas.example.com/havn";

fn ask(h: &Harness<Sim>, command: impl Into<Command>) -> Outcome {
    h.world.engine.execute(&admin(), command.into())
}

fn deploy(h: &Harness<Sim>, app: &str, image: &str) -> Outcome {
    let start = deploys::Cmd::Start {
        app: app.into(),
        source: format!("image {image}"),
        anyway: false,
    };
    ask(h, start)
}

/// Adds the app `name`, live, whose web has a volume at /data. Returns the
/// volume's name.
fn add_app(h: &mut Harness<Sim>, name: &str) -> String {
    ask(h, apps::Cmd::Create { name: name.into() }).unwrap();
    deploy(h, name, &format!("{name}:1")).unwrap();
    h.wait(13);
    let volume = add_volume(h, name, "/data");
    restart(h, name);
    assert!(h.world.data().is_mounted(&volume));
    volume
}

/// Gives the web of `app` a volume, which it sees from its next restart.
fn add_volume(h: &Harness<Sim>, app: &str, mount: &str) -> String {
    let add = config::Cmd::AddVolume {
        app: app.into(),
        process: "web".into(),
        mount: mount.into(),
        size_gib: 1,
    };
    ask(h, add).unwrap();
    let volumes = h.world.data().config.get(app).volumes;
    volumes.last().unwrap().name.clone()
}

fn restart(h: &mut Harness<Sim>, app: &str) {
    let restart = apps::Cmd::Restart {
        app: app.into(),
        process: "web".into(),
    };
    ask(h, restart).unwrap();
    h.wait(5);
}

#[test]
fn a_volume_is_there_once_a_container_was_made_with_it() {
    let mut h = Sim::start(&fresh_dir("volumes-made")).harness(Route::Apps);
    ask(
        &h,
        apps::Cmd::Create {
            name: "shop".into(),
        },
    )
    .unwrap();
    deploy(&h, "shop", "shop:1").unwrap();
    h.wait(13);
    let volume = add_volume(&h, "shop", "/data");
    let is_made = |h: &Harness<Sim>| {
        let config = h.world.data().config;
        config
            .volumes()
            .any(|held| held.name == volume && held.made)
    };
    h.world.mock.refuse_pulls(true);
    deploy(&h, "shop", "shop:2").unwrap();
    let mut planned = false;
    for _ in 0..13 {
        h.wait(1);
        planned |= h.world.data().is_mounted(&volume);
        assert!(!is_made(&h), "no container with it could be made");
    }
    assert!(planned, "one was to have it");

    restart(&mut h, "shop");
    assert!(is_made(&h));
}

fn set_pause(h: &Harness<Sim>, volume: &str) {
    let volume = volume.to_owned();
    ask(h, Cmd::SetPause { volume, on: true }).unwrap();
}

fn begin_backup(h: &Harness<Sim>, volume: &str) -> Outcome {
    let volume = volume.to_owned();
    ask(h, Cmd::BackUp { volume })
}

/// While this is there, Havn cannot save its state.
fn block_saves(h: &Harness<Sim>) -> PathBuf {
    let partial = h.world.dir.join("state.json.partial");
    std::fs::create_dir(&partial).unwrap();
    partial
}

/// The app shop with something on its volume.
fn ready(test: &str) -> (Harness<Sim>, String) {
    ready_on(test, |_| {})
}

/// The same, with Havn started with what `edit` sets.
fn ready_on(test: &str, edit: impl FnOnce(&mut Config)) -> (Harness<Sim>, String) {
    let mut h = Sim::start_with(&fresh_dir(test), edit).harness(Route::Apps);
    let volume = add_app(&mut h, "shop");
    write(&h, &volume, "notes.txt", "one");
    write(&h, &volume, "photos/cat.jpg", "a cat");
    (h, volume)
}

/// The same, with backups copied to another server.
fn ready_elsewhere(test: &str) -> (Harness<Sim>, String, Arc<FakeRemote>) {
    let remote = FakeRemote::new(test);
    let given = remote.clone();
    let sim = Sim::start_with(&fresh_dir(test), |config| config.remote = Some(given));
    let mut h = sim.harness(Route::Apps);
    let volume = add_app(&mut h, "shop");
    write(&h, &volume, "notes.txt", "one");
    copy_to(&h, NAS);
    (h, volume, remote)
}

/// Havn's own archive is brought back on another server, which has nothing.
fn moved(h: Harness<Sim>, test: &str) -> Harness<Sim> {
    let sim = h.world.moved(test);
    assert!(!sim.dir.join(backup::VOLUMES_DIR).exists());
    sim.harness(Route::Apps)
}

fn copy_to(h: &Harness<Sim>, url: &str) {
    let login = Login {
        user: "havn".into(),
        secret: "secret".into(),
        ..Login::default()
    };
    let set = databases::Cmd::SetTarget {
        url: url.into(),
        login: Some(login),
    };
    ask(h, set).unwrap();
}

/// What `volume` is called in the container engine.
fn in_engine(volume: &str) -> String {
    format!("havn-vol-{volume}")
}

fn write(h: &Harness<Sim>, volume: &str, path: &str, contents: &str) {
    let mock = &h.world.mock;
    let name = in_engine(volume);
    mock.write_to_volume(&name, path, contents.as_bytes())
        .unwrap();
}

/// The files on `volume`: `notes.txt: one`.
fn on(h: &Harness<Sim>, volume: &str) -> Vec<String> {
    let files = h.world.mock.files_on_volume(&in_engine(volume));
    let files = files.into_iter();
    files
        .map(|(path, contents)| format!("{path}: {}", String::from_utf8(contents).unwrap()))
        .collect()
}

fn held(h: &Harness<Sim>, volume: &str) -> Backups {
    h.world.data().volumes.get(volume).unwrap().clone()
}

/// How the last operation on `volume` ended, once it has.
fn ended(h: &mut Harness<Sim>, volume: &str) -> (bool, String) {
    for _ in 0..700 {
        if held(h, volume).operation.is_none() {
            let finished = held(h, volume).finished.unwrap();
            return (finished.ok, finished.text);
        }
        h.world.pass(1);
    }
    panic!("{:?}", held(h, volume));
}

/// Waits until the operation on `volume` is in `step`.
fn until(h: &mut Harness<Sim>, volume: &str, step: usize) {
    for _ in 0..60 {
        let operation = held(h, volume).operation.unwrap();
        if operation.step == step {
            return;
        }
        h.world.pass(1);
    }
    panic!("{:?}", held(h, volume));
}

fn back_up(h: &mut Harness<Sim>, volume: &str) -> Backup {
    begin_backup(h, volume).unwrap();
    let (ok, text) = ended(h, volume);
    assert!(ok, "{text}");
    held(h, volume).backups[0].clone()
}

fn restore_over(volume: &str, backup: u32, over: &str) -> Cmd {
    Cmd::RestoreOver {
        volume: volume.into(),
        backup,
        over: over.into(),
    }
}

fn restore_as_new(volume: &str, backup: u32, mount: &str) -> Cmd {
    Cmd::RestoreAsNew {
        volume: volume.into(),
        backup,
        app: "shop".into(),
        process: "web".into(),
        mount: mount.into(),
    }
}

/// The file of backup `id` on this server.
fn file(h: &Harness<Sim>, volume: &str, id: u32) -> PathBuf {
    let folder = h.world.dir.join(backup::VOLUMES_DIR).join(volume);
    folder.join(format!("{id}.tar.gz"))
}

fn runs(h: &Harness<Sim>, app: &str) -> bool {
    let data = h.world.data();
    let running = data.cluster.of_app(app).count() > 0;
    running && !data.app(app).unwrap().stopped
}

/// Nothing of what the volumes were copied through is left.
fn assert_tidy(h: &Harness<Sim>) {
    let shown = h.world.data().cluster.containers.len();
    assert_eq!(h.world.runtime_containers(), shown);
    assert!(!h.world.dir.join(backup::PASSING_DIR).exists());
}

/// How the alert about backups of volumes stands, and what it says.
fn alert(h: &Harness<Sim>) -> Option<(Status, String)> {
    let alerts = h.world.data().alerts.alerts;
    let about = alerts
        .into_iter()
        .find(|alert| alert.backups_of() == Some(BackupsOf::Volumes));
    about.map(|alert| (alert.status, alert.text))
}

fn on_runtime<T>(call: impl Future<Output = T>) -> T {
    let mut tokio = tokio::runtime::Builder::new_current_thread();
    tokio.build().unwrap().block_on(call)
}

// ---- backups ----

#[test]
fn a_backup_is_all_that_is_on_the_volume_and_the_app_runs_on() {
    let (mut h, volume) = ready("volumes-backup");
    let before = held(&h, &volume);
    assert!(before.nightly && !before.pause && before.backups.is_empty());

    let deploys = h.world.data().deploys.len();
    let taken = back_up(&mut h, &volume);
    assert_eq!(
        (taken.kind, &taken.state),
        (BackupKind::Manual, &BackupState::Done)
    );
    let size = std::fs::metadata(file(&h, &volume, taken.id))
        .unwrap()
        .len();
    assert_eq!(taken.size.bytes(), size);
    assert!(runs(&h, "shop"));
    assert_eq!(h.world.data().deploys.len(), deploys);
    assert_tidy(&h);
    let said = held(&h, &volume).finished.unwrap().text;
    assert_eq!(said, format!("Backup {} is done.", taken.id));

    // It is a plain archive of the files.
    let download = |h: &Harness<Sim>| {
        let volume = volume.clone();
        let backup = taken.id;
        ask(h, Cmd::Download { volume, backup })
    };
    let offered = download(&h).unwrap().file.unwrap();
    assert_eq!(offered.name, format!("{volume}-{}.tar.gz", taken.id));
    let offer = h.world.fetch(&admin(), &offered).unwrap();
    let Contents::File(path) = offer.contents else {
        panic!("a backup is sent from the disk")
    };
    let packed = std::fs::File::open(path).unwrap();
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(packed));
    let names = tar.entries().unwrap().map(|entry| {
        let path = entry.unwrap().path().unwrap().into_owned();
        path.to_string_lossy().replace('\\', "/")
    });
    assert_eq!(
        names.collect::<Vec<_>>(),
        [
            "havn-volume/",
            "havn-volume/notes.txt",
            "havn-volume/photos/cat.jpg"
        ]
    );
}

#[test]
fn an_app_can_be_stopped_while_its_volume_is_copied() {
    let (mut h, volume) = ready("volumes-pause");
    let pause = Cmd::SetPause {
        volume: volume.clone(),
        on: true,
    };
    ask(&h, pause).unwrap();
    let back_up = Cmd::BackUp {
        volume: volume.clone(),
    };
    ask(&h, back_up.clone()).unwrap();
    h.world.pass(1);
    assert!(h.world.data().app("shop").unwrap().stopped);

    // Nobody starts it meanwhile, by hand or by a deploy.
    let start = apps::Cmd::Start { app: "shop".into() };
    let refused = ask(&h, start).unwrap_err();
    assert_eq!(refused.why, Why::Conflict);
    assert_eq!(
        refused.message,
        format!(
            "shop is stopped while its volume {volume} is being backed up. Wait for that to finish."
        )
    );
    deploy(&h, "shop", "shop:2").unwrap();
    assert_eq!(h.world.data().deploys[0].state, DeployState::Queued);

    let (ok, text) = ended(&mut h, &volume);
    assert!(ok, "{text}");
    assert!(
        text.ends_with(" shop was stopped meanwhile and runs again."),
        "{text}"
    );
    // While the deploy that waited runs, another such backup has to wait.
    h.world.pass(1);
    let refused = ask(&h, back_up.clone()).unwrap_err();
    assert!(
        refused.message.starts_with("A deploy of shop is running."),
        "{refused:?}"
    );
    h.world.pass(20);
    assert_eq!(h.world.data().app("shop").unwrap().live, Some(2));

    // One that was stopped before stays so, and nothing is said of it.
    let start = apps::Cmd::Start { app: "shop".into() };
    ask(&h, apps::Cmd::Stop { app: "shop".into() }).unwrap();
    h.world.pass(3);
    ask(&h, back_up).unwrap();
    let refused = ask(&h, start.clone()).unwrap_err();
    assert!(refused.message.contains("being backed up"), "{refused:?}");
    let (ok, text) = ended(&mut h, &volume);
    assert!(ok && !text.contains("stopped"), "{text}");
    assert!(h.world.data().app("shop").unwrap().stopped);
    ask(&h, start).unwrap();
}

#[test]
fn volumes_that_stop_the_same_app_take_turns() {
    let (mut h, volume) = ready("volumes-turns");
    let other = add_volume(&h, "shop", "/more");
    restart(&mut h, "shop");
    set_pause(&h, &volume);
    set_pause(&h, &other);
    begin_backup(&h, &volume).unwrap();
    h.world.pass(1);
    assert!(h.world.data().app("shop").unwrap().stopped);
    // Its app stands still already, but only until the first copy is made.
    let refused = begin_backup(&h, &other).unwrap_err();
    assert_eq!(refused.why, Why::Conflict);
    let waits = format!("its volume {volume} is being backed up. Wait for that to finish.");
    assert!(refused.message.ends_with(&waits), "{refused:?}");
    assert!(ended(&mut h, &volume).0);
    h.world.pass(5);

    // At night the second begins by itself once the first is done.
    h.world.jump(DAY);
    for _ in 0..40 {
        h.world.pass(1);
        let under_way = [&volume, &other].map(|name| held(&h, name).operation.is_some());
        assert_ne!(under_way, [true, true]);
    }
    assert_eq!(nightly(&h, &volume), [BackupState::Done]);
    assert_eq!(nightly(&h, &other), [BackupState::Done]);
    assert!(runs(&h, "shop"));
}

/// The containers there are, none of which goes when it is told to.
fn stuck_containers(h: &Harness<Sim>) -> Vec<ContainerId> {
    let containers = on_runtime(h.world.mock.list(&ListFilter::default())).unwrap();
    let ids: Vec<_> = containers.into_iter().map(|found| found.id).collect();
    for id in &ids {
        h.world.mock.refuse_removal(id, true);
    }
    ids
}

#[test]
fn an_app_gets_all_the_time_it_has_to_stop() {
    let (mut h, volume) = ready("volumes-grace");
    let set = config::Cmd::SetHealth {
        app: "shop".into(),
        health: Health {
            grace: 300,
            ..h.world.data().config.get("shop").health
        },
    };
    ask(&h, set).unwrap();
    set_pause(&h, &volume);
    let stuck = stuck_containers(&h);
    begin_backup(&h, &volume).unwrap();
    h.world.pass(290);
    assert!(h.world.data().app("shop").unwrap().stopped);
    assert_eq!(held(&h, &volume).operation.unwrap().step, 0);
    for id in &stuck {
        h.world.mock.refuse_removal(id, false);
    }
    let (ok, text) = ended(&mut h, &volume);
    assert!(ok, "{text}");

    // Not for ever, though.
    h.world.pass(5);
    stuck_containers(&h);
    begin_backup(&h, &volume).unwrap();
    let (ok, text) = ended(&mut h, &volume);
    assert!(!ok);
    assert!(
        text.contains("shop did not stop within 10 minutes"),
        "{text}"
    );
}

#[test]
fn a_copy_that_stops_coming_holds_up_neither_the_app_nor_the_other_volumes() {
    let (mut h, volume) = ready("volumes-stalls");
    let first = add_app(&mut h, "booking");
    set_pause(&h, &first);
    h.world.mock.stall_next_copy();
    h.world.jump(DAY);
    for _ in 0..12 {
        h.world.outwait();
    }
    let why = "the container engine sent nothing more of the files for 5 minutes";
    assert_eq!(nightly(&h, &first), [BackupState::Failed(why.to_owned())]);
    assert!(runs(&h, "booking"));
    assert_eq!(nightly(&h, &volume), [BackupState::Done]);
    assert_tidy(&h);
}

#[test]
fn a_volume_the_engine_has_lost_is_not_backed_up_as_an_empty_one() {
    let (mut h, volume) = ready("volumes-lost");
    let good = back_up(&mut h, &volume);
    let whole = on(&h, &volume);
    ask(&h, apps::Cmd::Stop { app: "shop".into() }).unwrap();
    h.world.pass(3);
    on_runtime(h.world.mock.remove_volume(&in_engine(&volume))).unwrap();
    h.world.jump(DAY);
    h.world.pass(5);
    assert!(
        matches!(&nightly(&h, &volume)[..], [BackupState::Failed(why)] if why.contains("has no volume")),
        "{:?}",
        held(&h, &volume)
    );
    assert_eq!(held(&h, &volume).newest().unwrap().id, good.id);
    assert!(h.world.mock.volumes().is_empty(), "none was made");
    assert_eq!(alert(&h).unwrap().0, Status::Open);

    // Restored over, it is there again.
    ask(&h, restore_over(&volume, good.id, &volume)).unwrap();
    let (ok, text) = ended(&mut h, &volume);
    assert!(ok, "{text}");
    assert_eq!(on(&h, &volume), whole);
}

#[test]
fn a_volume_that_was_never_open_has_nothing_to_back_up() {
    let (mut h, volume) = ready("volumes-unopened");
    let new = add_volume(&h, "shop", "/more");
    h.world.pass(1);
    let refused = begin_backup(&h, &new).unwrap_err();
    assert_eq!(refused.why, Why::Refused);
    assert!(
        refused
            .message
            .contains("no running container has had it open yet"),
        "{refused:?}"
    );
    h.world.jump(DAY);
    h.world.pass(5);
    assert_eq!(nightly(&h, &volume), [BackupState::Done]);
    assert!(held(&h, &new).backups.is_empty(), "nor is one missed");
    restart(&mut h, "shop");
    back_up(&mut h, &new);
}

/// A host whose data directory is on a disk with so much room.
struct Disk(ByteSize);

impl HostProbe for Disk {
    fn load(&self) -> Option<HostLoad> {
        None
    }

    fn survey(&self) -> Option<HostSurvey> {
        None
    }

    fn room_at(&self, folder: &Path) -> Option<ByteSize> {
        folder.is_dir().then_some(self.0)
    }
}

#[test]
fn a_backup_that_may_not_fit_beside_havns_own_files_is_not_made() {
    let (mut h, volume) = ready_on("volumes-no-room", |config| {
        config.host = Host::new(Disk(ByteSize(4_096)));
    });
    // By then the engine has said how much is on it.
    h.world.pass(70);
    let room = "the disk of Havn's data directory, where backups are made, has 4 KiB free";
    let refused = begin_backup(&h, &volume).unwrap_err();
    assert!(refused.message.contains(room), "{refused:?}");
    h.world.jump(DAY);
    h.world.pass(5);
    assert!(
        matches!(&nightly(&h, &volume)[..], [BackupState::Missed(why)] if why.contains(room)),
        "{:?}",
        held(&h, &volume)
    );
}

#[test]
fn a_copy_that_ends_early_is_no_backup() {
    let (mut h, volume) = ready("volumes-cut-off");
    let good = back_up(&mut h, &volume);
    // The engine finds a file shorter than it was, and says nothing.
    h.world.mock.cut_copies(Some(2_048));
    ask(
        &h,
        Cmd::BackUp {
            volume: volume.clone(),
        },
    )
    .unwrap();
    let (ok, text) = ended(&mut h, &volume);
    assert!(!ok);
    assert_eq!(
        text,
        "The backup failed: the files changed while they were read, and the copy ended early. Try again, or have the app stopped while it is copied. Nothing on the volume was changed."
    );
    let backups = held(&h, &volume).backups;
    assert!(matches!(backups[0].state, BackupState::Failed(_)));
    assert!(!file(&h, &volume, backups[0].id).exists());
    assert_tidy(&h);
    h.world.pass(2);
    let (status, text) = alert(&h).unwrap();
    assert_eq!(status, Status::Open);
    assert!(text.contains(&volume), "{text}");

    // What did not finish can be neither restored nor downloaded.
    let refused = ask(&h, restore_over(&volume, backups[0].id, &volume)).unwrap_err();
    assert_eq!(
        refused.message,
        format!(
            "Backup {} did not finish, so there is nothing in it.",
            backups[0].id
        )
    );
    assert_ne!(backups[0].id, good.id);

    h.world.mock.cut_copies(None);
    back_up(&mut h, &volume);
    h.world.pass(2);
    assert_ne!(alert(&h).unwrap().0, Status::Open);
}

#[test]
fn an_engine_that_does_not_answer_is_asked_again_for_a_while() {
    let (mut h, volume) = ready("volumes-silent");
    let back_up = Cmd::BackUp {
        volume: volume.clone(),
    };
    ask(&h, back_up.clone()).unwrap();
    h.world.mock.go_silent(true);
    h.world.pass(60);
    assert!(held(&h, &volume).operation.is_some());
    h.world.mock.go_silent(false);
    let (ok, text) = ended(&mut h, &volume);
    assert!(ok, "{text}");
    assert_eq!(held(&h, &volume).backups.len(), 1, "it is one backup");

    ask(&h, back_up).unwrap();
    h.world.mock.go_silent(true);
    h.world.pass(400);
    let (ok, text) = ended(&mut h, &volume);
    assert!(!ok);
    assert!(
        text.contains("the container engine did not answer"),
        "{text}"
    );
}

#[test]
fn a_backup_that_a_restart_of_havn_cut_off_is_taken_again() {
    let (h, volume) = ready("volumes-restart");
    ask(
        &h,
        Cmd::BackUp {
            volume: volume.clone(),
        },
    )
    .unwrap();
    // What it was read through is left behind.
    let mut left = ContainerSpec::new("havn-copy", ImageRef::parse("shop:1").unwrap());
    let name = in_engine(&volume);
    left.labels
        .insert("havn.copies-volume".to_owned(), name.clone());
    left.mounts.push(Mount {
        source: MountSource::Volume(name),
        target: "/havn-volume".to_owned(),
        read_only: true,
    });
    on_runtime(h.world.mock.create(&left)).unwrap();
    let mut h = h.world.restart(true).harness(Route::Apps);
    let (ok, text) = ended(&mut h, &volume);
    assert!(ok, "{text}");
    assert_eq!(held(&h, &volume).backups[0].state, BackupState::Done);
    assert_tidy(&h);
}

// ---- restores ----

#[test]
fn a_restore_replaces_all_that_is_on_the_volume() {
    let (mut h, volume) = ready("volumes-over");
    let taken = back_up(&mut h, &volume);
    let at_backup = on(&h, &volume);
    write(&h, &volume, "notes.txt", "two");
    write(&h, &volume, "later.txt", "new");

    ask(&h, restore_over(&volume, taken.id, &volume)).unwrap();
    until(&mut h, &volume, 1);
    assert!(h.world.data().app("shop").unwrap().stopped);
    let (ok, text) = ended(&mut h, &volume);
    assert!(ok, "{text}");
    assert_eq!(on(&h, &volume), at_backup, "later.txt is gone");
    let backups = held(&h, &volume).backups;
    assert_eq!(backups[0].kind, BackupKind::Safety);
    assert!(
        text.contains(&format!(
            "What was on it before is in backup {}. shop was stopped meanwhile and runs again.",
            backups[0].id
        )),
        "{text}"
    );
    h.world.pass(5);
    assert!(runs(&h, "shop"));
    assert_tidy(&h);

    // And back again.
    ask(&h, restore_over(&volume, backups[0].id, &volume)).unwrap();
    assert!(ended(&mut h, &volume).0);
    assert_eq!(
        on(&h, &volume),
        ["later.txt: new", "notes.txt: two", "photos/cat.jpg: a cat"]
    );
}

#[test]
fn a_restore_that_breaks_off_puts_back_what_was_there() {
    let (mut h, volume) = ready("volumes-put-back");
    let taken = back_up(&mut h, &volume);
    write(&h, &volume, "notes.txt", "two");
    let before = on(&h, &volume);

    h.world.mock.refuse_copies(1);
    ask(&h, restore_over(&volume, taken.id, &volume)).unwrap();
    let (ok, text) = ended(&mut h, &volume);
    assert!(!ok);
    let safety = held(&h, &volume).backups[0].id;
    assert!(
        text.starts_with("The restore broke off: ") && text.contains("no space left on device"),
        "{text}"
    );
    assert!(
        text.ends_with(&format!(
            "{volume} was put back from backup {safety}, so it holds what it held before. shop was stopped meanwhile and runs again."
        )),
        "{text}"
    );
    assert_eq!(on(&h, &volume), before);
    assert_tidy(&h);
}

#[test]
fn an_app_never_starts_on_half_a_volume() {
    let (mut h, volume) = ready("volumes-broken");
    let taken = back_up(&mut h, &volume);
    let whole = on(&h, &volume);
    h.world.mock.refuse_copies(2);
    ask(&h, restore_over(&volume, taken.id, &volume)).unwrap();
    h.world.pass(1);
    // This one waits for the restore, and has nothing to start on after it.
    let waits = deploy(&h, "shop", "shop:2").unwrap().deploy.unwrap();
    let (ok, text) = ended(&mut h, &volume);
    assert!(!ok);
    let safety = held(&h, &volume).backups[0].id;
    assert!(
        text.contains(&format!("putting back backup {safety} failed too: "))
            && text.contains("so shop does not start"),
        "{text}"
    );
    assert_eq!(held(&h, &volume).broken, Some(safety));
    let state = h.world.data().deploy("shop", waits).unwrap().state.clone();
    assert!(
        matches!(&state, DeployState::Failed { reason } if reason.contains("is not whole")),
        "{state:?}"
    );

    // Neither by hand nor by a deploy, also after a restart of Havn.
    let mut h = h.world.restart(true).harness(Route::Apps);
    h.world.pass(5);
    let start = apps::Cmd::Start { app: "shop".into() };
    for refused in [
        ask(&h, start.clone()).unwrap_err(),
        deploy(&h, "shop", "shop:3").unwrap_err(),
    ] {
        assert!(
            refused.message.contains("is not whole")
                && refused.message.contains(&format!("Backup {safety} holds")),
            "{refused:?}"
        );
    }
    assert!(!runs(&h, "shop"));
    // What is on it now is worth no backup, and that one stays.
    let volume_name = volume.clone();
    let refused = ask(
        &h,
        Cmd::BackUp {
            volume: volume_name,
        },
    )
    .unwrap_err();
    assert_eq!(refused.why, Why::Refused);

    ask(&h, restore_over(&volume, safety, &volume)).unwrap();
    let (ok, text) = ended(&mut h, &volume);
    assert!(ok, "{text}");
    assert!(
        text.ends_with("shop did not run before, and is not started."),
        "{text}"
    );
    assert_eq!(on(&h, &volume), whole);
    assert_eq!(held(&h, &volume).broken, None);
    ask(&h, start).unwrap();
    h.world.pass(5);
    assert!(runs(&h, "shop"));
}

#[test]
fn a_restore_changes_nothing_while_somebody_has_the_volume_open() {
    let (mut h, volume) = ready("volumes-open");
    let taken = back_up(&mut h, &volume);
    write(&h, &volume, "notes.txt", "two");
    let before = on(&h, &volume);
    let mut spec = ContainerSpec::new("look", ImageRef::parse("shop:1").unwrap());
    spec.mounts.push(Mount {
        source: MountSource::Volume(in_engine(&volume)),
        target: "/look".to_owned(),
        read_only: true,
    });
    on_runtime(h.world.mock.create(&spec)).unwrap();

    ask(&h, restore_over(&volume, taken.id, &volume)).unwrap();
    let (ok, text) = ended(&mut h, &volume);
    assert!(!ok);
    assert_eq!(
        text,
        "The files could not be put in place: another container has it open. Nothing was changed. shop was stopped meanwhile and runs again."
    );
    assert_eq!(on(&h, &volume), before);
}

#[test]
fn a_restart_of_havn_never_leaves_half_a_restore() {
    let (mut h, volume) = ready("volumes-over-restart");
    let taken = back_up(&mut h, &volume);
    let at_backup = on(&h, &volume);
    write(&h, &volume, "notes.txt", "two");
    let before = on(&h, &volume);

    // It is killed right after the volume was emptied.
    ask(&h, restore_over(&volume, taken.id, &volume)).unwrap();
    until(&mut h, &volume, 3);
    h.world.engine.save().unwrap();
    on_runtime(h.world.mock.remove_volume(&in_engine(&volume))).unwrap();
    let mut h = h.world.restart(true).harness(Route::Apps);
    h.world.pass(1);
    let (ok, text) = ended(&mut h, &volume);
    assert!(ok, "{text}");
    assert_eq!(on(&h, &volume), at_backup);

    // It is killed while it puts back what was there.
    write(&h, &volume, "notes.txt", "two");
    h.world.mock.refuse_copies(1);
    ask(&h, restore_over(&volume, taken.id, &volume)).unwrap();
    until(&mut h, &volume, 3);
    h.world.pass(1);
    assert_eq!(on(&h, &volume), Vec::<String>::new(), "half a restore");
    let mut h = h.world.restart(true).harness(Route::Apps);
    let (ok, text) = ended(&mut h, &volume);
    assert!(!ok && text.contains("was put back from backup"));
    assert_eq!(on(&h, &volume), before);
    h.world.pass(5);
    assert!(runs(&h, "shop"));
}

#[test]
fn a_volume_is_not_touched_before_havn_could_write_that_down() {
    let (mut h, volume) = ready("volumes-unsaved");
    let taken = back_up(&mut h, &volume);
    write(&h, &volume, "notes.txt", "two");
    let before = on(&h, &volume);
    ask(&h, restore_over(&volume, taken.id, &volume)).unwrap();
    until(&mut h, &volume, 1);
    let blocked = block_saves(&h);
    h.world.pass(20);
    assert_eq!(held(&h, &volume).operation.unwrap().step, 3);
    assert_eq!(on(&h, &volume), before);
    assert!(!runs(&h, "shop"));

    // Havn is killed, and has forgotten the safety backup.
    std::fs::remove_dir(blocked).unwrap();
    let mut h = h.world.restart(true).harness(Route::Apps);
    let (ok, text) = ended(&mut h, &volume);
    assert!(ok, "{text}");
    assert_eq!(on(&h, &volume)[0], "notes.txt: one");
    let safety = held(&h, &volume).backups[0].clone();
    assert_eq!(safety.kind, BackupKind::Safety);
    ask(&h, restore_over(&volume, safety.id, &volume)).unwrap();
    assert!(ended(&mut h, &volume).0);
    assert_eq!(on(&h, &volume), before);
}

#[test]
fn the_app_runs_again_only_once_the_end_of_the_restore_is_written_down() {
    let (mut h, volume) = ready("volumes-unsaved-end");
    let taken = back_up(&mut h, &volume);
    let at_backup = on(&h, &volume);
    write(&h, &volume, "notes.txt", "two");
    ask(&h, restore_over(&volume, taken.id, &volume)).unwrap();
    until(&mut h, &volume, 3);
    h.world.pass(1);
    assert_eq!(on(&h, &volume), at_backup);
    let blocked = block_saves(&h);
    h.world.pass(10);
    assert_eq!(held(&h, &volume).operation.unwrap().step, 4);
    assert!(!runs(&h, "shop"));
    std::fs::remove_dir(blocked).unwrap();
    let (ok, text) = ended(&mut h, &volume);
    assert!(ok, "{text}");
    h.world.pass(5);
    assert!(runs(&h, "shop"));

    // What the app writes from then on stays, also if Havn is killed.
    write(&h, &volume, "notes.txt", "three");
    let mut h = h.world.restart(true).harness(Route::Apps);
    h.world.pass(10);
    assert_eq!(on(&h, &volume)[0], "notes.txt: three");
}

#[test]
fn a_backup_that_is_damaged_is_noticed_before_the_app_is_stopped() {
    let (mut h, volume) = ready("volumes-damaged");
    let taken = back_up(&mut h, &volume);
    let path = file(&h, &volume, taken.id);
    let whole = std::fs::read(&path).unwrap();
    std::fs::write(&path, &whole[..whole.len() / 2]).unwrap();
    let before = on(&h, &volume);
    ask(&h, restore_over(&volume, taken.id, &volume)).unwrap();
    let (ok, text) = ended(&mut h, &volume);
    assert!(!ok);
    assert!(
        text.starts_with("The restore did not begin: the backup is damaged: ")
            && text.ends_with("Nothing was changed."),
        "{text}"
    );
    assert_eq!(on(&h, &volume), before);
    assert_eq!(held(&h, &volume).backups.len(), 1, "no safety backup");
}

#[test]
fn a_backup_can_become_a_new_volume_of_the_app() {
    let (mut h, volume) = ready("volumes-as-new");
    let taken = back_up(&mut h, &volume);
    let asked = ask(&h, restore_as_new(&volume, taken.id, "/old-data")).unwrap();
    let data = h.world.data();
    let new = data.volumes.list.last().unwrap().name().to_owned();
    assert_ne!(new, volume);
    assert_eq!(
        asked.note.unwrap(),
        format!(
            "Restoring backup {} into {new}. shop has it once all files are on it.",
            taken.id
        )
    );
    // It is no volume of the app before all is on it.
    assert_eq!(data.config.get("shop").volumes.len(), 1);
    let twice = ask(&h, restore_as_new(&volume, taken.id, "/old-data")).unwrap_err();
    assert_eq!(twice.why, Why::Conflict);

    let (ok, text) = ended(&mut h, &new);
    assert!(ok, "{text}");
    assert!(
        text.ends_with("web sees it at /old-data from its next restart."),
        "{text}"
    );
    assert_eq!(on(&h, &new), on(&h, &volume));
    let volumes = h.world.data().config.get("shop").volumes;
    assert_eq!((volumes.len(), volumes[1].mount.as_str()), (2, "/old-data"));
    assert!(held(&h, &new).nightly);

    // Half of one is none.
    h.world.mock.refuse_copies(1);
    ask(&h, restore_as_new(&volume, taken.id, "/older-data")).unwrap();
    h.world.pass(6);
    assert_eq!(h.world.data().config.get("shop").volumes.len(), 2);
    assert_eq!(h.world.data().volumes.list.len(), 2);
    let said = held(&h, &volume).finished.unwrap();
    assert!(
        !said.ok && said.text.contains("The half-made one is removed."),
        "{said:?}"
    );
    assert_eq!(h.world.mock.volumes().len(), 2);

    // Nor one whose process went meanwhile.
    ask(&h, restore_as_new(&volume, taken.id, "/data")).unwrap_err();
    assert_tidy(&h);
}

#[test]
fn a_volume_is_made_from_a_backup_also_when_the_server_is_renamed_meanwhile() {
    let (mut h, volume) = ready("volumes-renamed");
    let taken = back_up(&mut h, &volume);
    ask(&h, restore_as_new(&volume, taken.id, "/old-data")).unwrap();
    let renamed = h
        .world
        .restart_as(true, |config| config.node_name = "ams-1".into());
    let mut h = renamed.harness(Route::Apps);
    h.world.pass(20);
    let config = h.world.data().config;
    let on: Vec<String> = (config.volumes())
        .map(|volume| volume.node.clone())
        .collect();
    assert_eq!(on, ["ams-1", "ams-1"]);
}

// ---- nights, and what is kept ----

fn nightly(h: &Harness<Sim>, volume: &str) -> Vec<BackupState> {
    let backups = held(h, volume).backups.into_iter();
    let nightly = backups.filter(|backup| backup.kind == BackupKind::Nightly);
    nightly.map(|backup| backup.state).collect()
}

#[test]
fn every_volume_is_backed_up_at_night_one_after_the_other() {
    let (mut h, volume) = ready("volumes-nightly");
    let other = add_app(&mut h, "booking");
    let off = Cmd::SetNightly {
        volume: other.clone(),
        on: false,
    };
    ask(&h, off).unwrap();
    h.world.jump(DAY);
    h.world.pass(5);
    assert_eq!(nightly(&h, &volume), [BackupState::Done]);
    assert!(nightly(&h, &other).is_empty());

    // One that has to stop its app waits for the deploy of it, and is
    // missed if that takes until the next night.
    let on = |volume: &str| Cmd::SetNightly {
        volume: volume.into(),
        on: true,
    };
    ask(&h, on(&other)).unwrap();
    let pause = Cmd::SetPause {
        volume: volume.clone(),
        on: true,
    };
    ask(&h, pause).unwrap();
    h.world.mock.hold_pulls(true);
    h.world.jump(DAY - 60);
    let waits = deploys::Cmd::Start {
        app: "shop".into(),
        source: "image shop:2".into(),
        anyway: false,
    };
    ask(&h, waits).unwrap();
    h.world.mock.hold_pulls(false);
    h.world.jump(60);
    h.world.pass(3);
    assert_eq!(
        nightly(&h, &other),
        [BackupState::Done],
        "the other did not wait"
    );
    h.world.pass(30);
    assert_eq!(nightly(&h, &volume).len(), 2);
    assert!(runs(&h, "shop"));

    // Two weeks on, the old ones are gone, here and in the list.
    for _ in 0..16 {
        h.world.jump(DAY);
        h.world.pass(8);
    }
    let kept = held(&h, &volume).backups;
    assert!((14..=15).contains(&kept.len()), "{}", kept.len());
    let folder = h.world.dir.join(backup::VOLUMES_DIR).join(&volume);
    assert_eq!(std::fs::read_dir(folder).unwrap().count(), kept.len());
    assert_tidy(&h);
}

#[test]
fn the_backups_of_a_deleted_volume_outlive_it_and_fit_another_apps() {
    let (mut h, volume) = ready("volumes-deleted");
    let whole = on(&h, &volume);
    let other = add_app(&mut h, "booking");
    let taken = back_up(&mut h, &volume);
    let delete = apps::Cmd::Delete { app: "shop".into() };
    ask(&h, delete).unwrap();
    h.world.pass(6);
    assert_eq!(h.world.mock.volumes(), [in_engine(&other)]);
    let kept = held(&h, &volume);
    let gone = kept.deleted.unwrap();
    assert_eq!(
        gone.until.as_millis() - gone.at.as_millis(),
        30 * DAY as i64 * 1_000
    );
    // It is not there to be backed up or restored over.
    let refused = ask(
        &h,
        Cmd::BackUp {
            volume: volume.clone(),
        },
    )
    .unwrap_err();
    assert_eq!(refused.why, Why::Missing);
    ask(&h, restore_over(&volume, taken.id, &volume)).unwrap_err();

    ask(&h, restore_over(&volume, taken.id, &other)).unwrap();
    let (ok, text) = ended(&mut h, &other);
    assert!(ok, "{text}");
    assert!(
        text.contains(&format!("holds backup {} of {volume}", taken.id)),
        "{text}"
    );
    assert_eq!(on(&h, &other), whole);

    for _ in 0..28 {
        h.world.jump(DAY);
        h.world.pass(3);
    }
    assert!(file(&h, &volume, taken.id).exists());
    for _ in 0..3 {
        h.world.jump(DAY);
        h.world.pass(3);
    }
    assert!(h.world.data().volumes.get(&volume).is_none());
    assert!(!file(&h, &volume, taken.id).exists());
}

#[test]
fn what_is_left_of_a_deleted_volume_stays_while_it_is_restored() {
    let (mut h, volume) = ready("volumes-last-day");
    let whole = on(&h, &volume);
    let other = add_app(&mut h, "booking");
    let taken = back_up(&mut h, &volume);
    ask(&h, apps::Cmd::Delete { app: "shop".into() }).unwrap();
    h.world.pass(6);
    for _ in 0..29 {
        h.world.jump(DAY);
        h.world.pass(3);
    }
    let restore = Cmd::RestoreAsNew {
        volume: volume.clone(),
        backup: taken.id,
        app: "booking".into(),
        process: "web".into(),
        mount: "/shop".into(),
    };
    ask(&h, restore).unwrap();
    h.world.mock.go_silent(true);
    h.world.pass(2);
    h.world.jump(DAY);
    h.world.pass(3);
    assert!(held(&h, &volume).deleted.unwrap().until <= h.world.data().now);
    h.world.mock.go_silent(false);
    let new = h
        .world
        .data()
        .volumes
        .list
        .last()
        .unwrap()
        .name()
        .to_owned();
    assert!(new != volume && new != other);
    let (ok, text) = ended(&mut h, &new);
    assert!(ok, "{text}");
    assert_eq!(on(&h, &new), whole);

    h.world.jump(DAY);
    h.world.pass(3);
    assert!(h.world.data().volumes.get(&volume).is_none());
    assert!(!file(&h, &volume, taken.id).exists());
}

#[test]
fn an_app_can_be_deleted_while_its_volume_is_worked_on() {
    let (mut h, volume) = ready("volumes-app-gone");
    let taken = back_up(&mut h, &volume);
    ask(&h, restore_over(&volume, taken.id, &volume)).unwrap();
    until(&mut h, &volume, 1);
    let refused = config::Cmd::RemoveVolume {
        app: "shop".into(),
        name: volume.clone(),
    };
    let refused = ask(&h, refused).unwrap_err();
    assert_eq!(refused.why, Why::Conflict);
    ask(&h, apps::Cmd::Delete { app: "shop".into() }).unwrap();
    let (ok, text) = ended(&mut h, &volume);
    assert!(!ok && text.contains("shop was deleted meanwhile"), "{text}");
    h.world.pass(5);
    assert!(h.world.mock.volumes().is_empty());
    assert!(held(&h, &volume).deleted.is_some());
    assert_tidy(&h);
}

// ---- elsewhere ----

fn there(remote: &FakeRemote, volume: &str) -> Vec<String> {
    remote.names(&format!("volumes/{volume}"))
}

#[test]
fn backups_go_to_the_target_and_only_the_newest_stays_here() {
    let (mut h, volume, remote) = ready_elsewhere("volumes-elsewhere");
    let first = back_up(&mut h, &volume);
    h.world.pass(2);
    assert_eq!(there(&remote, &volume), [format!("{}.tar.gz", first.id)]);
    assert!(file(&h, &volume, first.id).exists());
    write(&h, &volume, "notes.txt", "two");
    let second = back_up(&mut h, &volume);
    h.world.pass(3);
    assert_eq!(there(&remote, &volume).len(), 2);
    assert!(!file(&h, &volume, first.id).exists());
    assert!(file(&h, &volume, second.id).exists());

    // It is fetched back to be restored, and goes again after that.
    ask(&h, restore_over(&volume, first.id, &volume)).unwrap();
    let (ok, text) = ended(&mut h, &volume);
    assert!(ok, "{text}");
    assert_eq!(on(&h, &volume), ["notes.txt: one"]);
    h.world.pass(3);
    assert!(!file(&h, &volume, first.id).exists());

    // And to be downloaded.
    let download = Cmd::Download {
        volume: volume.clone(),
        backup: first.id,
    };
    let note = ask(&h, download.clone()).unwrap().note.unwrap();
    assert!(
        note.ends_with("Press Download again in a moment."),
        "{note}"
    );
    h.world.pass(1);
    assert!(ask(&h, download.clone()).unwrap().file.is_some());
    // It stays for as long as the address it was given is good.
    let third = back_up(&mut h, &volume);
    h.world.pass(100);
    assert!(!file(&h, &volume, second.id).exists());
    assert!(file(&h, &volume, first.id).exists());
    h.world.pass(30);
    assert!(!file(&h, &volume, first.id).exists());
    assert!(file(&h, &volume, third.id).exists());
    // Nor does it stay when nobody comes for it.
    ask(&h, download).unwrap();
    h.world.pass(500);
    assert!(file(&h, &volume, first.id).exists());
    h.world.pass(110);
    assert!(!file(&h, &volume, first.id).exists());

    // A target that does not answer changes nothing, and stops no app.
    remote.fails_with("it did not answer");
    ask(&h, restore_over(&volume, first.id, &volume)).unwrap();
    let (ok, text) = ended(&mut h, &volume);
    assert!(!ok);
    assert!(
        text.contains("could not be fetched: it did not answer. Nothing was changed."),
        "{text}"
    );
    assert!(runs(&h, "shop"));
    remote.works_again();

    // The old ones go there as they do here.
    for _ in 0..16 {
        h.world.jump(DAY);
        h.world.pass(6);
    }
    let kept = held(&h, &volume).backups;
    assert_eq!(there(&remote, &volume).len(), kept.len());
    let here = file(&h, &volume, 0).parent().unwrap().to_owned();
    assert_eq!(std::fs::read_dir(here).unwrap().count(), 1);
}

#[test]
fn another_target_gets_what_is_here_and_the_rest_leaves_the_list() {
    let (mut h, volume, remote) = ready_elsewhere("volumes-other-target");
    for _ in 0..3 {
        back_up(&mut h, &volume);
        h.world.pass(3);
    }
    let newest = held(&h, &volume).backups[0].id;
    copy_to(&h, "s3://havn-backups/volumes");
    let left = held(&h, &volume).backups;
    assert_eq!(
        left.iter().map(|backup| backup.id).collect::<Vec<_>>(),
        [newest]
    );
    h.world.pass(3);
    let data = h.world.data();
    assert!(data.databases.is_copied(&held(&h, &volume).backups[0]));
    assert_eq!(there(&remote, &volume).len(), 3, "what is there stays");
}

/// Havn's own archive holds the records, and the files come from the target.
#[test]
fn a_new_server_gets_its_volumes_back_from_the_target() {
    let (mut h, volume, _) = ready_elsewhere("volumes-new-server");
    let taken = back_up(&mut h, &volume);
    h.world.pass(3);
    let mut h = moved(h, "volumes-new-server");
    h.world.pass(6);
    assert!(runs(&h, "shop") && on(&h, &volume).is_empty());
    ask(&h, restore_over(&volume, taken.id, &volume)).unwrap();
    let (ok, text) = ended(&mut h, &volume);
    assert!(ok, "{text}");
    assert_eq!(on(&h, &volume), ["notes.txt: one"]);
}

#[test]
fn a_new_server_lists_no_backup_that_is_nowhere() {
    let (mut h, volume) = ready("volumes-nowhere");
    back_up(&mut h, &volume);
    back_up(&mut h, &volume);
    let mut h = h.world.restart(true).harness(Route::Apps);
    assert_eq!(held(&h, &volume).backups.len(), 2, "here they are");

    h.world.pass(1);
    let mut h = moved(h, "volumes-nowhere");
    let now = held(&h, &volume);
    assert!(now.newest().is_none() && now.backups.is_empty());
    let said = now.finished.unwrap();
    assert!(
        !said.ok && said.text.starts_with("2 backups are gone: "),
        "{said:?}"
    );
    // There is nothing on it to be backed up either, before its app runs.
    h.world.pass(6);
    assert!(runs(&h, "shop"));
    back_up(&mut h, &volume);
}

#[test]
fn a_new_server_that_leaves_the_target_leaves_all_that_is_there() {
    let (mut h, volume, remote) = ready_elsewhere("volumes-try-out");
    back_up(&mut h, &volume);
    back_up(&mut h, &volume);
    h.world.pass(3);
    let h = moved(h, "volumes-try-out");
    let listed = held(&h, &volume);
    assert_eq!(listed.backups.len(), 2);
    assert_eq!(listed.only_there().count(), 2, "also the newest");
    assert!(listed.finished.is_none_or(|said| said.ok));
    ask(&h, databases::Cmd::DropTarget).unwrap();
    assert!(held(&h, &volume).backups.is_empty());
    assert_eq!(there(&remote, &volume).len(), 2);
}

#[test]
fn a_restored_havn_sends_no_backup_of_a_volume_until_it_takes_over() {
    let (mut h, volume, remote) = ready_elsewhere("volumes-restored");
    let first = back_up(&mut h, &volume);
    h.world.pass(3);
    let mut h = moved(h, "volumes-restored");
    h.world.pass(6);
    // The old Havn goes on with its next one, under the next number.
    let next = format!("volumes/{volume}/{}.tar.gz", first.id + 1);
    let next = remote.leave(&next, "of the old Havn", h.world.data().now);
    h.world.jump(2 * DAY);
    h.world.pass(30);
    assert_eq!(held(&h, &volume).backups.len(), 1);

    let by_hand = back_up(&mut h, &volume);
    h.world.pass(5);
    assert_eq!(there(&remote, &volume).len(), 2);
    ask(&h, system::Cmd::TakeOver).unwrap();
    h.world.pass(5);
    let sent = format!("{}.tar.gz", by_hand.id);
    assert!(there(&remote, &volume).contains(&sent));
    assert_eq!(std::fs::read_to_string(&next).unwrap(), "of the old Havn");
    let found = held(&h, &volume).backup(first.id + 1).unwrap().clone();
    assert_eq!(found.kind, BackupKind::Found);
}

#[test]
fn a_restored_havn_finds_what_the_old_one_was_in_the_middle_of() {
    let (mut h, volume, remote) = ready_elsewhere("volumes-in-the-middle");
    let first = back_up(&mut h, &volume);
    h.world.pass(2);
    // The second is not sent yet when the archive is made, and the third is
    // being taken.
    remote.fails_with("it did not answer");
    let second = back_up(&mut h, &volume);
    begin_backup(&h, &volume).unwrap();
    h.world.mock.go_silent(true);
    h.world.pass(3);
    let third = held(&h, &volume).backups[0].id;
    let mut h = moved(h, "volumes-in-the-middle");

    // It neither goes on with that one, of a volume with nothing on it, nor
    // takes one for gone while it cannot look.
    let now = held(&h, &volume);
    assert_eq!(now.operation, None);
    let why = "Havn was restored from a backup meanwhile";
    assert_eq!(now.backups[0].state, BackupState::Failed(why.to_owned()));
    let ids: Vec<u32> = now.backups.iter().map(|backup| backup.id).collect();
    assert_eq!(ids, [third, second.id, first.id]);

    // The old one finished the third, and never got to send the second.
    let name = format!("volumes/{volume}/{third}.tar.gz");
    let file = remote.leave(&name, "of the old Havn", now.backups[0].at);
    remote.works_again();
    h.world.pass(700);
    let now = held(&h, &volume);
    let ids: Vec<u32> = now.only_there().map(|backup| backup.id).collect();
    assert_eq!(ids, [third, first.id]);
    let said = now.finished.unwrap().text;
    assert!(said.starts_with("1 backup is gone: "), "{said}");

    ask(&h, system::Cmd::TakeOver).unwrap();
    back_up(&mut h, &volume);
    h.world.pass(5);
    assert_eq!(there(&remote, &volume).len(), 3);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "of the old Havn");
}

// ---- who may, and earlier states ----

#[test]
fn an_agent_is_held_to_what_a_person_allows() {
    let (mut h, volume) = ready("volumes-agent");
    let taken = back_up(&mut h, &volume);
    let make = admin::Cmd::CreateToken {
        name: "assistant".into(),
        kind: TokenKind::Agent,
        scope: Scope::Full,
        days: None,
    };
    ask(&h, make).unwrap();
    let agent = Actor {
        name: "assistant".into(),
        via: Via::Agent,
        address: String::new(),
        through: Through::Token,
    };
    let ask_as = |command: Cmd| h.world.ask_as(&agent, command.into(), None);
    let refused = ask_as(Cmd::Download {
        volume: volume.clone(),
        backup: taken.id,
    })
    .unwrap_err();
    assert!(
        refused
            .message
            .contains("a copy of all that is on a volume"),
        "{refused:?}"
    );
    let held = ask_as(restore_over(&volume, taken.id, &volume)).unwrap();
    assert!(held.held.is_some());
    let requests = h.world.data().admin.requests;
    assert_eq!(requests[0].wants, "restore over the volume");
    let target = format!("{volume}, back to backup {}", taken.id);
    assert_eq!(requests[0].target, target);
    ask_as(Cmd::BackUp { volume }).unwrap();
}

#[test]
fn a_state_from_before_there_were_backups_of_volumes_is_taken_up() {
    let (h, volume) = ready("volumes-earlier");
    let sim = h.world.restart_with(|world| {
        world.as_object_mut().unwrap().remove("volumes").unwrap();
        let data = world["data"].as_object_mut().unwrap();
        data.remove("volumes").unwrap();
    });
    let mut h = sim.harness(Route::Apps);
    h.world.pass(1);
    assert!(held(&h, &volume).nightly);
    assert!(matches!(
        h.world.data().volumes.list[..],
        [Backups {
            operation: None,
            ..
        }]
    ));
    back_up(&mut h, &volume);
}

#[test]
fn a_clock_that_was_ahead_leaves_no_backup_in_the_future() {
    let (mut h, volume) = ready("volumes-clock");
    h.world.jump(40 * DAY);
    h.world.pass(5);
    h.world.set_back(39 * DAY as i64);
    let now: Timestamp = h.world.data().now;
    assert!(held(&h, &volume).backups.iter().all(|b| b.at <= now));
    let taken = nightly(&h, &volume).len();
    h.world.jump(DAY);
    h.world.pass(5);
    assert_eq!(nightly(&h, &volume).len(), taken + 1);
}

//! Databases on a server that goes away while something is done on them, and
//! what stays of them there.

use std::sync::atomic::{AtomicBool, Ordering};

use havn_runtime_api::MountSource;
use havn_types::{ByteSize, ContainerId};
use havn_ui_contract::data::databases::{BackupKind, BackupState, Cmd, Database, Kind, Work};

use super::*;

const FRA: &str = "fra-2";
const NEWEST: &str = "18.7";

fn database(havn: &Havn, name: &str) -> Database {
    havn.data().databases.get(name).unwrap().clone()
}

/// Makes a database called `name` on `server`, linked to the app `link` unless
/// that is empty.
async fn make(havn: &Havn, name: &str, kind: Kind, version: &str, server: &str, link: &str) {
    havn.run(Cmd::Create {
        name: name.into(),
        kind,
        version: version.into(),
        node: server.into(),
        memory_mib: 512,
        disk_gib: 5,
        nightly: false,
        link: link.into(),
    });
    havn.pass(30).await;
    let made = database(havn, name);
    assert_eq!(made.operation, None);
    assert!(made.finished.unwrap().ok);
}

fn resize(havn: &Havn, name: &str) {
    havn.run(Cmd::Resize {
        name: name.into(),
        memory_mib: 1024,
        disk_gib: 5,
    });
}

/// Upgrades pg-shop to `to`, as far as its step number `step`.
async fn upgrade_until(havn: &Havn, to: &str, step: usize) {
    havn.run(Cmd::Upgrade {
        name: "pg-shop".into(),
        to: to.into(),
    });
    while database(havn, "pg-shop").operation.unwrap().step < step {
        havn.pass(1).await;
    }
}

/// The connection `number` of fra-2 ends, and once it is silent for long
/// enough it is removed.
async fn lose(havn: &Havn, number: u64) {
    havn.disconnect(FRA, number, "it went away");
    havn.pass(90).await;
    havn.run(nodes::Cmd::Remove { node: FRA.into() });
    havn.pass(5).await;
}

/// A server joins under that name, whose containers `mock` runs.
async fn join_again(havn: &Havn, mock: &MockRuntime) {
    havn.admit(FRA);
    havn.connect(FRA, mock);
    havn.pass(120).await;
}

/// The container of the database `name`, and the volume its data is on.
fn runs(mock: &MockRuntime, name: &str) -> (ContainerId, String) {
    let ids = mock.labelled(SERVICE_LABEL, &format!("db:{name}"));
    let [id] = ids.as_slice() else {
        panic!("{name} runs in {ids:?}");
    };
    let mounts = mock.spec(id).unwrap().mounts.into_iter();
    let mut volumes = mounts.filter_map(|mount| match mount.source {
        MountSource::Volume(volume) => Some(volume),
        MountSource::HostPath(_) => None,
    });
    (id.clone(), volumes.next().unwrap())
}

#[tokio::test(start_paused = true)]
async fn a_silent_server_holds_up_no_nightly_backup_of_another() {
    let havn = Havn::start("afar-nightly").await;
    let (_, number) = havn.join(FRA).await;
    havn.join("ams-1").await;
    for (name, server) in [("pg-shop", FRA), ("pg-notes", "ams-1")] {
        make(&havn, name, Kind::Postgres, NEWEST, server, "").await;
        havn.run(Cmd::SetNightly {
            name: name.into(),
            on: true,
        });
    }
    resize(&havn, "pg-shop");
    havn.disconnect(FRA, number, "it went away");
    havn.pass(90).await;
    assert!(database(&havn, "pg-shop").operation.is_some());

    havn.clock.advance(12 * 3_600);
    havn.pass(30).await;
    let of_the_night = |name: &str| {
        let mut backups = database(&havn, name).backups.into_iter();
        let nightly = backups.find(|backup| backup.kind == BackupKind::Nightly);
        nightly.map(|backup| backup.state)
    };
    assert_eq!(of_the_night("pg-notes"), Some(BackupState::Done));
    let missed = BackupState::Missed("fra-2 was not reporting".to_owned());
    assert_eq!(of_the_night("pg-shop"), Some(missed));
}

/// Another computer took the name of the server while it was away.
#[tokio::test(start_paused = true)]
async fn work_on_a_lost_database_ends_and_makes_nothing_in_its_place() {
    let (upgrade, restart) = ("afar-lost-upgrade", "afar-lost-restart");
    for test in [upgrade, restart] {
        let havn = Havn::start(test).await;
        let (_, number) = havn.join(FRA).await;
        havn.shop(1).await;
        make(&havn, "pg-shop", Kind::Postgres, "17.12", FRA, "shop").await;
        let is_stopped = |havn: &Havn| havn.data().app("shop").unwrap().stopped;
        if test == upgrade {
            upgrade_until(&havn, NEWEST, 3).await;
        } else {
            resize(&havn, "pg-shop");
        }
        assert_eq!(is_stopped(&havn), test == upgrade);
        lose(&havn, number).await;
        assert!(database(&havn, "pg-shop").operation.is_some());

        let empty = MockRuntime::default();
        join_again(&havn, &empty).await;
        let lost = database(&havn, "pg-shop");
        assert!(lost.lost);
        assert_eq!(lost.operation, None, "{test}");
        let finished = lost.finished.unwrap();
        assert!(!finished.ok, "{}", finished.text);
        assert!(
            finished.text.contains("has none of the data of pg-shop"),
            "{}",
            finished.text
        );
        assert!(!is_stopped(&havn), "{test}");
        assert!(empty.volumes().is_empty(), "{:?}", empty.volumes());
        let made = empty.labelled(SERVICE_LABEL, "db:pg-shop");
        assert!(made.is_empty(), "{test}");
    }
}

/// Havn restarted while the backup was being taken, and its server never came
/// back to say what became of it.
#[tokio::test(start_paused = true)]
async fn a_backup_that_ends_with_its_database_has_failed() {
    let havn = Havn::start("afar-lost-backup").await;
    let (fra, _) = havn.join(FRA).await;
    make(&havn, "pg-shop", Kind::Postgres, NEWEST, FRA, "").await;
    fra.hang_exec("pg_dump");
    havn.run(Cmd::Backup {
        name: "pg-shop".into(),
    });
    havn.pass(5).await;
    let state = |havn: &Havn| database(havn, "pg-shop").backups[0].state.clone();
    assert_eq!(state(&havn), BackupState::Running);

    let havn = havn.restart().await;
    havn.pass(90).await;
    havn.run(nodes::Cmd::Remove { node: FRA.into() });
    havn.pass(5).await;
    join_again(&havn, &MockRuntime::default()).await;
    assert!(database(&havn, "pg-shop").lost);
    let why = "Havn restarted while it was being taken".to_owned();
    assert_eq!(state(&havn), BackupState::Failed(why));
}

/// Nobody saw whether it started while its server was away.
#[tokio::test(start_paused = true)]
async fn a_database_gets_its_full_time_to_start_once_its_server_is_back() {
    let havn = Havn::start("afar-full-time").await;
    let (fra, number) = havn.join(FRA).await;
    make(&havn, "pg-shop", Kind::Postgres, NEWEST, FRA, "").await;
    let has_started = Arc::new(AtomicBool::new(false));
    let answers = Arc::clone(&has_started);
    fra.respond_to_exec(move |_| ExecReply {
        code: if answers.load(Ordering::Relaxed) {
            0
        } else {
            2
        },
        ..ExecReply::default()
    });
    resize(&havn, "pg-shop");
    havn.pass(10).await;
    havn.disconnect(FRA, number, "it went away");
    havn.pass(400).await;
    havn.connect(FRA, &fra);
    havn.pass(20).await;
    has_started.store(true, Ordering::Relaxed);
    havn.pass(10).await;
    let resized = database(&havn, "pg-shop");
    let finished = resized.finished.unwrap();
    assert!(finished.ok, "{}", finished.text);
    assert_eq!(resized.memory, ByteSize::gib(1));
}

#[tokio::test(start_paused = true)]
async fn a_new_database_has_nothing_of_a_deleted_one_of_its_name() {
    let havn = Havn::start("afar-same-name").await;
    let (fra, number) = havn.join(FRA).await;
    make(&havn, "pg-shop", Kind::Postgres, NEWEST, FRA, "").await;
    let (old, its_volume) = runs(&fra, "pg-shop");
    fra.write_to_volume(&its_volume, "PG_VERSION", b"18")
        .unwrap();
    lose(&havn, number).await;
    havn.run(Cmd::Delete {
        name: "pg-shop".into(),
        apps_may_break: true,
    });
    join_again(&havn, &fra).await;
    assert_eq!(runs(&fra, "pg-shop").0, old, "nobody could stop it");

    make(&havn, "pg-shop", Kind::Postgres, NEWEST, FRA, "").await;
    let (new, volume) = runs(&fra, "pg-shop");
    assert_ne!(new, old);
    assert_ne!(volume, its_volume);
    assert!(fra.files_on_volume(&volume).is_empty());
    // The files of the old one are for a person to remove.
    assert!(fra.volumes().contains(&its_volume));
}

#[tokio::test(start_paused = true)]
async fn an_old_password_ends_once_a_removed_server_is_back() {
    let havn = Havn::start("afar-old-password").await;
    let (fra, number) = havn.join(FRA).await;
    make(&havn, "cache", Kind::Redis, "8.12.2", FRA, "").await;
    havn.run(Cmd::RotatePassword {
        name: "cache".into(),
    });
    havn.pass(30).await;
    assert!(database(&havn, "cache").old_password_until.is_some());
    lose(&havn, number).await;
    havn.clock.advance(700);
    join_again(&havn, &fra).await;
    assert_eq!(database(&havn, "cache").old_password_until, None);
}

/// Its server is removed during a command whose failure does not stop the
/// upgrade, so what comes next is asked of a server that is not there.
#[tokio::test(start_paused = true)]
async fn an_upgrade_goes_on_once_a_removed_server_is_back() {
    let havn = Havn::start("afar-goes-on").await;
    let (fra, _) = havn.join(FRA).await;
    havn.shop(1).await;
    make(&havn, "pg-shop", Kind::Postgres, "17.12", FRA, "shop").await;
    // As an earlier Havn made it, which offered another version.
    fra.remove(&runs(&fra, "pg-shop").0, true).await.unwrap();
    let havn = havn
        .restart_with(|state| {
            state["world"]["data"]["databases"]["list"][0]["version"] = "17.2".into();
        })
        .await;
    let number = havn.connect(FRA, &fra);
    havn.pass(30).await;

    upgrade_until(&havn, "17.12", 3).await;
    // That is what builds the indexes again.
    fra.hang_exec("bash");
    havn.pass(10).await;
    lose(&havn, number).await;
    let waits = database(&havn, "pg-shop");
    assert!(matches!(waits.work(), Some(Work::Upgrading { .. })));
    join_again(&havn, &fra).await;
    let database = database(&havn, "pg-shop");
    assert_eq!(database.operation, None);
    assert_eq!(database.version, "17.12", "{:?}", database.finished);
    assert!(!havn.data().app("shop").unwrap().stopped);
}

#[tokio::test(start_paused = true)]
async fn what_waits_for_a_server_can_be_restored_beside_it() {
    let havn = Havn::start("afar-restore-beside").await;
    let (_, number) = havn.join(FRA).await;
    make(&havn, "pg-shop", Kind::Postgres, NEWEST, FRA, "").await;
    havn.run(Cmd::Backup {
        name: "pg-shop".into(),
    });
    havn.pass(20).await;
    let backup = database(&havn, "pg-shop").newest_backup().unwrap().at;
    resize(&havn, "pg-shop");
    let restore = || Cmd::Restore {
        name: "pg-shop".into(),
        to: backup,
        backup: None,
        over_live: false,
    };
    havn.disconnect(FRA, number, "it went away");
    havn.pass(90).await;
    assert!(database(&havn, "pg-shop").operation.is_some());
    havn.run(restore());
    havn.run(nodes::Cmd::Remove { node: FRA.into() });
    havn.pass(60).await;
    havn.run(restore());
    havn.pass(60).await;
    for copy in ["pg-shop-restored", "pg-shop-restored-2"] {
        let copy = database(&havn, copy);
        assert_eq!((copy.node.as_str(), &copy.operation), ("local", &None));
        assert!(copy.finished.unwrap().ok);
    }
}

#[tokio::test(start_paused = true)]
async fn a_backup_clears_away_what_one_that_was_cut_off_left_there() {
    let havn = Havn::start("afar-cut-off").await;
    let (fra, _) = havn.join(FRA).await;
    make(&havn, "pg-shop", Kind::Postgres, NEWEST, FRA, "").await;
    let ran = Arc::new(Mutex::new(Vec::new()));
    let written = Arc::clone(&ran);
    fra.respond_to_exec(move |call| {
        let command = call.spec.command.clone();
        let dump_is_empty = command.iter().any(|word| word.starts_with("wc -c"));
        written.lock().unwrap().push(command);
        ExecReply {
            stdout: if dump_is_empty {
                b"0\n".to_vec()
            } else {
                Vec::new()
            },
            ..ExecReply::default()
        }
    });
    havn.run(Cmd::Backup {
        name: "pg-shop".into(),
    });
    havn.pass(20).await;
    let finished = database(&havn, "pg-shop").finished.unwrap();
    assert!(finished.ok, "{}", finished.text);
    let ran = ran.lock().unwrap();
    let mut before = ran.iter().take_while(|command| command[0] != "pg_dump");
    let clears = |command: &&Vec<String>| {
        let script = command.get(2);
        script.is_some_and(|script| script.contains("-mmin") && script.contains("-delete"))
    };
    let cleared = before.find(clears).unwrap();
    // One that still runs may be from twelve hours ago.
    assert_eq!(cleared.last().unwrap(), "720");
}

/// PostgreSQL forgets the old password the moment it has the new one. Here it
/// restarts then, and cannot be asked again at once.
#[tokio::test(start_paused = true)]
async fn a_password_whose_change_was_not_answered_is_set_again() {
    let havn = Havn::start("afar-password").await;
    let (fra, _) = havn.join(FRA).await;
    make(&havn, "pg-shop", Kind::Postgres, NEWEST, FRA, "").await;
    let set = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&set);
    fra.respond_to_exec(move |call| {
        let statement = call.spec.command.last().unwrap();
        let mut seen = seen.lock().unwrap();
        if let Some((_, password)) = statement.split_once(" PASSWORD ") {
            seen.push(password.replace('\'', ""));
        }
        ExecReply {
            code: if (2..5).contains(&seen.len()) { 2 } else { 0 },
            ..ExecReply::default()
        }
    });
    fra.lose_answer("ALTER ROLE");
    havn.run(Cmd::RotatePassword {
        name: "pg-shop".into(),
    });
    havn.pass(30).await;
    havn.run(Cmd::RevealPassword {
        name: "pg-shop".into(),
    });
    let database = database(&havn, "pg-shop");
    let finished = database.finished.unwrap();
    assert!(finished.ok, "{}", finished.text);
    let set = set.lock().unwrap();
    assert_eq!(set.len(), 5);
    assert!(
        set.iter()
            .all(|set| Some(set) == database.password.as_ref())
    );
}

#[tokio::test(start_paused = true)]
async fn nobody_is_told_that_an_old_password_works_when_it_may_not() {
    let havn = Havn::start("afar-password-in-doubt").await;
    let (fra, _) = havn.join(FRA).await;
    make(&havn, "pg-shop", Kind::Postgres, NEWEST, FRA, "").await;
    fra.respond_to_exec(|_| ExecReply {
        code: 2,
        stderr: b"the database system is starting up".to_vec(),
        ..ExecReply::default()
    });
    fra.lose_answer("ALTER ROLE");
    havn.run(Cmd::RotatePassword {
        name: "pg-shop".into(),
    });
    havn.pass(310).await;
    let finished = database(&havn, "pg-shop").finished.unwrap();
    assert!(!finished.ok);
    assert_eq!(
        finished.text,
        "The password could not be changed: the database system is starting up (exit code 2). If the old one no longer works, change it again."
    );
}

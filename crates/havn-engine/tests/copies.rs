//! Copies of databases' backups on another server, against the real engine:
//! sent there, kept as long as here, and fetched back when this server no
//! longer has them.
//!
//! The mock runs no PostgreSQL: a responder writes the dump file that
//! `pg_dump` would, and notes what `pg_restore` was given.

#![allow(clippy::unwrap_used)]

mod support;

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use havn_engine::{Contents, backup};
use havn_runtime_api::MountSource;
use havn_runtime_mock::{ExecCall, ExecReply};
use havn_ui_contract::data::alerts::{BackupsOf, Status};
use havn_ui_contract::data::databases::{Backup, BackupKind, BackupState, Cmd, Database, Kind};
use havn_ui_contract::data::target::Login;
use havn_ui_contract::data::{Command, Outcome, Why, apps, deploys, system};
use havn_ui_core::Route;
use havn_ui_core::route::AdminTab;
use havn_ui_demo::Harness;
use support::{FakeRemote, HOST_KEY, Sim, admin, fresh_dir};

const NAS: &str = "sftp://nas.example.com/databases";
const S3: &str = "s3://havn-backups/databases";
const SECRET: &str = "wJalrXUtnFEMI";
const DAY: u64 = 86_400;
const DUMP: &str = "PGDMP what the shop holds";

/// The dumps loaded, each with the container that loaded it.
type Loaded = Arc<Mutex<Vec<(String, String)>>>;

fn respond(loaded: &Loaded, call: &ExecCall) -> ExecReply {
    let mounted = call.mounts.iter().find_map(|mount| match &mount.source {
        MountSource::HostPath(path) if mount.target == "/havn-backups" => Some(PathBuf::from(path)),
        _ => None,
    });
    let command = &call.spec.command;
    let file = || {
        let words = command.iter();
        let mut name = words.filter_map(|word| word.split_once("/havn-backups/"));
        mounted.unwrap().join(name.next_back().unwrap().1)
    };
    let sql = command.last().map(String::as_str).unwrap_or_default();
    let said = match command[0].as_str() {
        "pg_dump" => {
            std::fs::write(file(), DUMP).unwrap();
            ""
        }
        "bash" if command[4].contains("pg_restore") => {
            let dump = std::fs::read_to_string(file()).unwrap();
            let container = call.container.name.clone();
            loaded.lock().unwrap().push((container, dump));
            ""
        }
        "psql" if sql.contains("information_schema.tables") => "3\n",
        "psql" => "1\n",
        "du" => "40960\t/var/lib/postgresql/data\n",
        _ => "",
    };
    ExecReply {
        code: 0,
        stdout: said.as_bytes().to_vec(),
        stderr: Vec::new(),
    }
}

/// An installation with the database pg-shop, which has its first backup.
fn ready(test: &str) -> (Harness<Sim>, Arc<FakeRemote>, Loaded) {
    let remote = FakeRemote::new(test);
    let given = remote.clone();
    let sim = Sim::start_with(&fresh_dir(test), |config| config.remote = Some(given));
    let loaded = Loaded::default();
    let shared = loaded.clone();
    sim.mock.respond_to_exec(move |call| respond(&shared, call));
    let mut h = sim.harness(Route::Databases);
    run(&h, creation("pg-shop")).unwrap();
    h.wait(8);
    assert_eq!(shop(&h).backups.len(), 1, "{:?}", shop(&h).finished);
    (h, remote, loaded)
}

fn creation(name: &str) -> Cmd {
    Cmd::Create {
        name: name.into(),
        kind: Kind::Postgres,
        version: Kind::Postgres.versions()[0].into(),
        node: "local".into(),
        memory_mib: 1_024,
        disk_gib: 5,
        nightly: true,
        link: String::new(),
    }
}

fn run(h: &Harness<Sim>, command: Cmd) -> Outcome {
    h.world.engine.execute(&admin(), command.into())
}

fn shop(h: &Harness<Sim>) -> Database {
    let data = h.world.data().databases;
    data.get("pg-shop").cloned().unwrap()
}

fn copy_to(h: &Harness<Sim>, url: &str) {
    copy_to_storage(h, url, "");
}

/// Copies to `url` at the S3 storage that answers at `endpoint`.
fn copy_to_storage(h: &Harness<Sim>, url: &str, endpoint: &str) {
    let login = Login {
        user: "havn".into(),
        secret: SECRET.into(),
        endpoint: endpoint.into(),
        ..Login::default()
    };
    let set = Cmd::SetTarget {
        url: url.into(),
        login: Some(login),
    };
    run(h, set).unwrap();
}

fn back_up(h: &mut Harness<Sim>) -> Backup {
    let name = "pg-shop".into();
    run(h, Cmd::Backup { name }).unwrap();
    h.wait(4);
    shop(h).backups[0].clone()
}

/// The file of backup `id` on this server.
fn file(h: &Harness<Sim>, id: u32) -> PathBuf {
    let folder = h.world.dir.join("backups/pg-shop");
    folder.join(format!("{id}.dump"))
}

fn there(remote: &FakeRemote) -> Vec<String> {
    remote.names("databases/pg-shop")
}

/// How the alert about the copies stands, if there is one.
fn alert(h: &Harness<Sim>) -> Option<Status> {
    let alerts = h.world.data().alerts.alerts;
    let about = alerts
        .iter()
        .find(|alert| alert.backups_of() == Some(BackupsOf::Databases));
    about.map(|alert| alert.status.clone())
}

#[test]
fn every_backup_is_copied_and_kept_there_as_long_as_here() {
    let (mut h, remote, _) = ready("copies-kept");
    let first = shop(&h).backups[0].id;
    h.open(Route::Databases)
        .press("Set where backups go")
        .type_into("Backup target", NAS)
        .type_into("User", "havn")
        .type_into("Password", SECRET)
        .press("Save")
        .wait(3);
    assert!(
        h.sees(&format!(
            "Backups of databases and volumes are copied to {NAS} from now on, each as soon as it is done, and those already made first."
        )),
        "{}",
        h.text()
    );
    assert_eq!(there(&remote), [format!("{first}.dump")]);
    let account = h.world.data().databases.account.unwrap();
    assert_eq!(account.host_key.as_deref(), Some(HOST_KEY));
    assert!(h.sees("Signed in as havn"), "{}", h.text());

    let second = back_up(&mut h);
    assert_eq!(second.copied.map(|site| site.address).as_deref(), Some(NAS));
    let said = shop(&h).finished.unwrap().text;
    assert_eq!(
        said,
        format!("Backup {} is done. It is copied to {NAS} next.", second.id)
    );
    let copy = remote
        .folder
        .join(format!("databases/pg-shop/{}.dump", second.id));
    assert_eq!(std::fs::read_to_string(copy).unwrap(), DUMP);

    // The secret is nowhere to be read, and is locked with the newest key.
    h.world.engine.save().unwrap();
    let state = std::fs::read_to_string(h.world.dir.join("state.json")).unwrap();
    let shown = serde_json::to_string(&h.world.data()).unwrap();
    assert!(!state.contains(SECRET) && !shown.contains(SECRET));
    let change = havn_ui_contract::data::system::Cmd::ChangeKey;
    h.world.engine.execute(&admin(), change.into()).unwrap();

    // Two weeks on, the old ones go there as they do here.
    for _ in 0..16 {
        h.world.jump(DAY);
        h.world.pass(5);
    }
    let kept: Vec<String> = shop(&h)
        .backups
        .iter()
        .rev()
        .map(|b| b.id.to_string())
        .collect();
    assert!(!kept.contains(&first.to_string()) && kept.len() > 10);
    let mut expected: Vec<String> = kept.iter().map(|id| format!("{id}.dump")).collect();
    expected.sort();
    assert_eq!(there(&remote), expected);
    assert!(h.world.data().databases.copy_failing.is_none());

    // Those of a deleted database stay as long as was said, then go too.
    let delete = Cmd::Delete {
        name: "pg-shop".into(),
        apps_may_break: false,
    };
    run(&h, delete).unwrap();
    h.world.pass(5);
    assert_eq!(there(&remote), expected);
    let until = h.world.data().databases.kept[0].until;
    let left = until.as_millis() - h.world.data().now.as_millis();
    h.world.jump(u64::try_from(left).unwrap() / 1_000 + 1);
    h.world.pass(5);
    assert!(there(&remote).is_empty(), "{:?}", there(&remote));
}

#[test]
fn a_backup_this_server_lost_is_fetched_when_it_is_wanted() {
    let (mut h, remote, loaded) = ready("copies-fetched");
    copy_to(&h, S3);
    h.wait(2);
    let backup = shop(&h).backups[0].clone();
    let lost = file(&h, backup.id);
    let lose = || std::fs::remove_file(&lost).unwrap();
    lose();

    // To download it.
    let download = || Cmd::Download {
        name: "pg-shop".into(),
        backup: backup.id,
    };
    let note = run(&h, download()).unwrap().note.unwrap();
    assert!(
        note.ends_with("Press Download again in a moment."),
        "{note}"
    );
    h.wait(1);
    let offered = run(&h, download()).unwrap().file.unwrap();
    let Contents::File(path) = h.world.fetch(&admin(), &offered).unwrap().contents else {
        panic!("a dump is sent from the disk")
    };
    assert_eq!(std::fs::read_to_string(path).unwrap(), DUMP);
    assert!(!h.world.dir.join(backup::PASSING_DIR).exists());

    // To restore a copy from it.
    lose();
    let restore = |over_live| Cmd::Restore {
        name: "pg-shop".into(),
        to: backup.at,
        backup: None,
        over_live,
    };
    run(&h, restore(false)).unwrap();
    h.wait(12);
    let made = h.world.data().databases.list;
    let copy = made.iter().find(|db| db.name != "pg-shop").unwrap();
    assert!(copy.finished.as_ref().unwrap().ok, "{:?}", copy.finished);
    assert_eq!(loaded.lock().unwrap().last().unwrap().1, DUMP);

    // Over the live one: the target does not answer, so nothing changes.
    lose();
    let loads = loaded.lock().unwrap().len();
    remote.fails_with("it did not answer");
    run(&h, restore(true)).unwrap();
    h.wait(20);
    let ended = shop(&h).finished.unwrap();
    assert!(!ended.ok);
    let why = format!(
        "The restore did not begin: backup {} could not be fetched: it did not answer.",
        backup.id
    );
    assert!(ended.text.contains(&why), "{}", ended.text);
    assert_eq!(loaded.lock().unwrap().len(), loads);
    let refused = run(&h, download()).unwrap();
    assert!(refused.file.is_none());
    h.wait(1);
    let refused = run(&h, download()).unwrap_err();
    assert_eq!(refused.why, Why::Missing);
    assert!(
        refused.message.ends_with("it did not answer."),
        "{refused:?}"
    );

    // It answers again: what a download was told since is no news to a
    // restore that begins later.
    run(&h, download()).unwrap();
    h.wait(1);
    remote.works_again();
    run(&h, restore(true)).unwrap();
    h.wait(20);
    assert!(shop(&h).finished.unwrap().ok, "{:?}", shop(&h).finished);
    assert!(loaded.lock().unwrap().len() > loads);
}

#[test]
fn a_target_that_does_not_answer_keeps_no_backup_from_being_taken() {
    let (mut h, remote, _) = ready("copies-failing");
    remote.fails_with("it did not answer");
    copy_to(&h, NAS);
    let made = back_up(&mut h);
    assert_eq!((made.state, made.copied), (BackupState::Done, None));
    h.open(Route::Databases).wait(1);
    assert!(
        h.sees(&format!("Nothing is copied to {NAS} since")),
        "{}",
        h.text()
    );
    assert!(h.sees("it did not answer"));
    assert_eq!(alert(&h), Some(Status::Open));
    let tried = || remote.visits.lock().unwrap().len();
    let before = tried();
    h.world.pass(60);
    assert_eq!(tried(), before, "not over and over");
    h.open(Route::Database("pg-shop".into())).wait(1);
    assert!(h.sees("not copied yet"), "{}", h.text());

    // Havn restarts meanwhile. What waits is still sent, once it works.
    remote.works_again();
    let mut h = h.world.restart(true).harness(Route::Databases);
    h.wait(3);
    assert_eq!(there(&remote).len(), 2);
    assert!(h.world.data().databases.copy_failing.is_none());
    assert_ne!(alert(&h), Some(Status::Open));
}

#[test]
fn a_person_can_stop_the_copies_and_start_them_elsewhere() {
    let (mut h, remote, _) = ready("copies-stopped");
    let nothing = run(&h, Cmd::DropTarget).unwrap_err();
    assert_eq!(nothing.why, Why::Conflict);
    copy_to(&h, NAS);
    h.wait(2);
    h.press("Stop copying").wait(1);
    assert!(
        h.sees("New backups stay on the server Havn runs on"),
        "{}",
        h.text()
    );
    h.press_in_dialog("Stop copying").wait(2);
    let data = h.world.data().databases;
    assert!(data.elsewhere().is_none());
    assert!(data.target.unwrap().starts_with("this server, "));
    assert_eq!(there(&remote).len(), 1, "what is there stays");
    back_up(&mut h);
    assert_eq!(there(&remote).len(), 1);

    // Another place gets all that are here, and is all that counts then.
    std::fs::remove_dir_all(remote.folder.join("databases")).unwrap();
    copy_to(&h, S3);
    h.wait(4);
    assert_eq!(there(&remote).len(), 2);
    let data = h.world.data().databases;
    assert!(shop(&h).backups.iter().all(|b| data.is_copied(b)));
}

#[test]
fn havns_own_backup_leaves_out_what_is_copied_already() {
    let (mut h, remote, _) = ready("copies-own");
    let own = fresh_dir("copies-own-target");
    std::fs::create_dir_all(&own).unwrap();
    let set = havn_ui_contract::data::system::Cmd::SetBackupTarget {
        address: own.to_str().unwrap().into(),
        login: None,
    };
    h.world.engine.execute(&admin(), set.into()).unwrap();
    h.wait(2);
    // The newest archive, and whether it holds the dump.
    let holds = |h: &Harness<Sim>, to: &str| {
        let mut archives: Vec<PathBuf> = std::fs::read_dir(&own)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        archives.sort();
        let fresh = fresh_dir(to);
        let key = h.world.dir.join(havn_engine::secrets::KEY_FILE);
        backup::restore(archives.last().unwrap(), &key, &fresh, h.world.data().now).unwrap();
        fresh.join("backups/pg-shop").exists()
    };
    assert!(holds(&h, "copies-own-before"));
    copy_to(&h, S3);
    h.wait(2);
    h.world.jump(3_600);
    h.world.pass(2);
    assert!(!holds(&h, "copies-own-after"));

    // Another storage, where the bucket has the same name, has none of it.
    remote.fails_with("it did not answer");
    copy_to_storage(&h, S3, "https://one.example.com");
    h.world.jump(3_600);
    h.world.pass(2);
    assert!(holds(&h, "copies-own-elsewhere"));
}

/// Where backup `id` is at the target.
fn dump_there(remote: &FakeRemote, id: u32) -> PathBuf {
    remote.folder.join(format!("databases/pg-shop/{id}.dump"))
}

#[test]
fn another_storage_under_the_same_address_gets_every_backup() {
    let (mut h, remote, _) = ready("copies-same-name");
    copy_to_storage(&h, S3, "https://one.example.com");
    h.wait(2);
    assert_eq!(there(&remote).len(), 1);
    let first = remote.visits.lock().unwrap().len();

    // Another key at the same storage changes nothing that is known.
    copy_to_storage(&h, S3, "https://one.example.com");
    h.wait(3);
    let data = h.world.data().databases;
    assert!(data.is_copied(&shop(&h).backups[0]));
    assert_eq!(remote.visits.lock().unwrap().len(), first + 1, "one look");

    std::fs::remove_dir_all(remote.folder.join("databases")).unwrap();
    copy_to_storage(&h, S3, "https://two.example.com");
    let data = h.world.data().databases;
    assert!(!data.is_copied(&shop(&h).backups[0]));
    h.wait(3);
    assert_eq!(there(&remote).len(), 1);
}

#[test]
fn a_target_that_deletes_nothing_still_gets_every_backup() {
    let (mut h, remote, _) = ready("copies-kept-there");
    copy_to(&h, NAS);
    remote.keeps_all.store(true, Ordering::SeqCst);
    for _ in 0..17 {
        h.world.jump(DAY);
        h.world.pass(5);
    }
    let here = shop(&h).backups;
    let data = h.world.data().databases;
    assert!(here.iter().all(|backup| data.is_copied(backup)));
    assert!(there(&remote).len() > here.len(), "the old ones are left");
    assert_eq!(data.copy_failing, None);
    let (since, why) = data.tidying_failing.unwrap();
    assert_eq!(why, "the key may not delete");
    assert_ne!(alert(&h), Some(Status::Open), "nothing is missing");
    h.open(Route::Databases).wait(1);
    assert!(h.sees("Old copies cannot be deleted at"), "{}", h.text());

    // It goes on trying, and says since when.
    h.world.pass(700);
    let data = h.world.data().databases;
    assert_eq!(data.tidying_failing.unwrap().0, since);
    remote.keeps_all.store(false, Ordering::SeqCst);
    h.world.pass(700);
    assert_eq!(h.world.data().databases.tidying_failing, None);
    assert_eq!(there(&remote).len(), shop(&h).backups.len());
}

#[test]
fn a_copy_that_was_cut_off_leaves_nothing_at_the_target() {
    let (mut h, remote, _) = ready("copies-cut-off");
    let id = shop(&h).backups[0].id;
    remote.breaks_off.store(true, Ordering::SeqCst);
    copy_to(&h, NAS);
    h.wait(2);
    assert_eq!(there(&remote), [format!("{id}.dump.partial")]);
    remote.breaks_off.store(false, Ordering::SeqCst);
    h.world.pass(700);
    assert_eq!(there(&remote), [format!("{id}.dump")]);
}

#[test]
fn a_copy_that_was_cut_short_at_the_target_is_not_restored() {
    let (mut h, remote, loaded) = ready("copies-damaged");
    copy_to(&h, NAS);
    h.wait(2);
    let backup = shop(&h).backups[0].clone();
    std::fs::write(dump_there(&remote, backup.id), &DUMP[..9]).unwrap();
    std::fs::remove_file(file(&h, backup.id)).unwrap();
    let restore = Cmd::Restore {
        name: "pg-shop".into(),
        to: backup.at,
        backup: None,
        over_live: true,
    };
    run(&h, restore).unwrap();
    h.wait(10);
    let ended = shop(&h).finished.unwrap();
    let damaged = format!(
        "the copy at the backup target is damaged: it is 9 bytes, and the backup was {}",
        DUMP.len()
    );
    assert!(!ended.ok && ended.text.contains(&damaged), "{}", ended.text);
    assert!(!file(&h, backup.id).exists());
    assert!(loaded.lock().unwrap().is_empty());
}

#[test]
fn a_login_that_does_not_work_is_said_although_nothing_waits() {
    let (mut h, remote, _) = ready("copies-login");
    copy_to(&h, NAS);
    h.wait(3);
    let failing = |h: &Harness<Sim>| h.world.data().databases.copy_failing;
    assert_eq!(failing(&h), None);
    remote.fails_with("it did not take the user or the password");
    copy_to(&h, NAS);
    h.wait(1);
    let (_, why) = failing(&h).unwrap();
    assert_eq!(why, "it did not take the user or the password");
    // Also after a restart, until it works.
    let mut h = h.world.restart(true).harness(Route::Databases);
    h.wait(2);
    assert!(failing(&h).is_some());
    remote.works_again();
    copy_to(&h, NAS);
    h.wait(2);
    assert_eq!(failing(&h), None);
}

#[test]
fn the_apps_run_on_until_the_backup_to_restore_is_here() {
    let (mut h, remote, _) = ready("copies-apps-run");
    let execute = |h: &Harness<Sim>, command: Command| {
        h.world.engine.execute(&admin(), command).unwrap();
    };
    let (app, name) = (|| "shop".to_owned(), "pg-shop".to_owned());
    execute(&h, apps::Cmd::Create { name: app() }.into());
    let deploy = deploys::Cmd::Start {
        app: app(),
        source: "image ghcr.io/acme/shop:1.0".into(),
        anyway: false,
    };
    execute(&h, deploy.into());
    h.wait(15);
    execute(&h, Cmd::Link { name, app: app() }.into());
    h.wait(20);
    copy_to(&h, NAS);
    h.wait(2);
    let backup = shop(&h).backups[0].clone();
    std::fs::remove_file(file(&h, backup.id)).unwrap();
    remote.fails_with("it did not answer");
    let restore = Cmd::Restore {
        name: "pg-shop".into(),
        to: backup.at,
        backup: None,
        over_live: true,
    };
    run(&h, restore).unwrap();
    for _ in 0..10 {
        assert!(!h.world.data().app("shop").unwrap().stopped);
        h.wait(1);
    }
    let after = shop(&h);
    assert!(!after.finished.unwrap().ok);
    let safety = |backup: &Backup| backup.kind == BackupKind::Safety;
    assert!(!after.backups.iter().any(safety), "{:?}", after.backups);
}

// ---- a Havn that was restored from a backup ----

/// Every file at the target, with what is in it.
fn all_there(remote: &FakeRemote) -> Vec<(String, String)> {
    let names = there(remote).into_iter();
    let read = |name: &String| {
        let file = remote.folder.join("databases/pg-shop").join(name);
        std::fs::read_to_string(file).unwrap()
    };
    names.map(|name| (name.clone(), read(&name))).collect()
}

fn ask(h: &Harness<Sim>, command: system::Cmd) -> Outcome {
    h.world.engine.execute(&admin(), command.into())
}

#[test]
fn what_the_old_havn_sent_late_is_listed_in_the_order_it_was_made() {
    let (mut h, remote, _) = ready("copies-late");
    copy_to(&h, NAS);
    h.wait(2);
    let first = shop(&h).backups[0].id;
    // The target was away for a while. Then the newest was sent first.
    h.wait(60);
    let now = h.world.data().now;
    for (id, ago) in [(first + 3, 30), (first + 2, 20), (first + 1, 10)] {
        let name = format!("databases/pg-shop/{id}.dump");
        remote.leave(
            &name,
            "of the old Havn",
            now.minus(Duration::from_secs(ago)),
        );
    }
    remote.fails_with("it did not answer");
    let mut h = h.world.moved("copies-late").harness(Route::Databases);
    h.wait(1);
    assert!(h.sees("Havn cannot look at"), "{}", h.text());
    assert!(!h.sees("Nothing is copied to"), "{}", h.text());
    remote.works_again();
    h.world.jump(600);
    h.wait(3);
    let ids: Vec<u32> = shop(&h).backups.iter().map(|backup| backup.id).collect();
    assert_eq!(ids, [first + 3, first + 2, first + 1, first]);
    assert!(!h.sees("Havn cannot look at"), "{}", h.text());
}

#[test]
fn a_restored_havn_leaves_the_target_alone_until_a_person_has_it_take_over() {
    let (mut h, remote, loaded) = ready("copies-restored");
    copy_to(&h, NAS);
    h.wait(2);
    let first = shop(&h).backups[0].clone();
    let own = fresh_dir("copies-restored-own");
    let archives = || std::fs::read_dir(&own).unwrap().count();

    // The old Havn goes on with its next backup after the archive was made.
    let of_the_old = |id: u32, at| {
        let name = format!("databases/pg-shop/{id}.dump");
        remote.leave(&name, "of the old Havn", at)
    };
    let next = of_the_old(first.id + 1, h.world.data().now);
    std::fs::write(next.with_file_name("notes.txt"), "of somebody").unwrap();
    let sim = h.world.moved("copies-restored");
    let given = loaded.clone();
    sim.mock.respond_to_exec(move |call| respond(&loaded, call));
    let mut h = sim.harness(Route::Fleet);
    let before = (all_there(&remote), archives());
    assert_eq!(before.0.len(), 3);
    assert_eq!(before.1, 1);
    h.wait(1);
    assert!(
        h.sees("This Havn was restored from a backup on"),
        "{}",
        h.text()
    );
    assert!(!h.world.dir.join("restored.json").exists());
    let backup = h.world.data().system.backup;
    assert!(backup.running_since.is_none() && backup.failing.is_none());
    let listed = shop(&h).backups;
    assert_eq!(listed.len(), 2, "{listed:?}");
    assert_eq!(
        (listed[0].id, listed[0].kind),
        (first.id + 1, BackupKind::Found)
    );
    assert!(h.world.data().databases.is_copied(&listed[0]));

    // Nights and hours go by, also after a restart.
    for _ in 0..2 {
        h.world.jump(DAY);
        h.world.pass(5);
    }
    let mut h = h.world.restart(true).harness(Route::Databases);
    h.world.jump(20 * DAY);
    h.world.pass(5);
    assert_eq!((all_there(&remote), archives()), before);
    assert_eq!(shop(&h).backups, listed, "nor is one forgotten");
    let refused = ask(&h, system::Cmd::BackUpNow).unwrap_err();
    assert_eq!(refused.message, system::HELD_BACK);

    // What is there can be used, and a backup by hand stays here.
    let restore = Cmd::Restore {
        name: "pg-shop".into(),
        to: listed[0].at,
        backup: Some(listed[0].id),
        over_live: true,
    };
    run(&h, restore).unwrap();
    h.wait(20);
    assert!(shop(&h).finished.unwrap().ok, "{:?}", shop(&h).finished);
    let brought_back = given.lock().unwrap().last().unwrap().1.clone();
    assert_eq!(brought_back, "of the old Havn");
    let by_hand = back_up(&mut h);
    let said = shop(&h).finished.unwrap().text;
    assert_eq!(said, format!("Backup {} is done.", by_hand.id));
    h.world.pass(5);
    assert_eq!((all_there(&remote), archives()), before);

    // Then what waited is sent, beside what the old one sent last, which is
    // in the list too. So is what it sent of a database that the archive did
    // not know, once there is one of that name.
    let last = of_the_old(first.id + 2, h.world.data().now);
    run(&h, creation("pg-late")).unwrap();
    h.wait(8);
    remote.leave("databases/pg-late/7.dump", "late", h.world.data().now);
    h.open(Route::Admin(AdminTab::System))
        .press("Take over")
        .press_in_dialog("Take over")
        .wait(5);
    assert!(h.sees("This Havn has taken over."), "{}", h.text());
    assert!(there(&remote).contains(&format!("{}.dump", by_hand.id)));
    assert_eq!(std::fs::read_to_string(&last).unwrap(), "of the old Havn");
    let ids = |h: &Harness<Sim>| -> Vec<u32> {
        let backups = shop(h).backups.into_iter();
        backups.map(|backup| backup.id).collect()
    };
    assert!(ids(&h).contains(&(first.id + 2)), "{:?}", ids(&h));
    let late = h.world.data().databases.get("pg-late").unwrap().clone();
    assert!(late.backups.iter().any(|backup| backup.id == 7), "{late:?}");
    let again = ask(&h, system::Cmd::TakeOver).unwrap_err();
    assert_eq!(again.why, Why::Conflict);
    h.world.jump(3_600);
    h.world.pass(3);
    assert_eq!(archives(), before.1 + 1, "its own backup is made again");

    // The nights begin with the next one, and what was kept long enough goes.
    let newest = shop(&h).backups[0].id;
    h.world.jump(DAY);
    h.world.pass(5);
    assert!(shop(&h).backups[0].id > newest);
    h.world.jump(20 * DAY);
    h.world.pass(5);
    let mut left: Vec<String> = ids(&h).iter().map(|id| format!("{id}.dump")).collect();
    left.push("notes.txt".to_owned());
    left.sort();
    assert_eq!(there(&remote), left);
    assert!(!next.exists() && !last.exists());

    // That stays so, and a state from before there was such a mark loads.
    let sim = h.world.restart(true);
    assert!(!sim.data().system.holds_back());
    let sim = sim.restart_with(|world| {
        let system = world["data"]["system"].as_object_mut().unwrap();
        assert!(system.remove("restored").is_some());
    });
    assert!(!sim.data().system.holds_back());
}

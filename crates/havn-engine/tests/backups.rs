//! Backups that leave the server, against the real engine: Havn's own to
//! storage on another server, and back from it.

#![allow(clippy::unwrap_used)]

mod support;

use std::sync::Arc;
use std::sync::atomic::Ordering;

use havn_engine::backup;
use havn_engine::remote::{Place, Remote as _, Secret};
use havn_engine::secrets::KEY_FILE;
use havn_ui_contract::clock;
use havn_ui_contract::data::alerts::RuleKind;
use havn_ui_contract::data::system::Cmd;
use havn_ui_contract::data::target::Login;
use havn_ui_contract::data::{Outcome, Snapshot};
use havn_ui_core::Route;
use havn_ui_core::route::AdminTab;
use support::{FakeRemote, HOST_KEY, Sim, admin, fresh_dir};

const SYSTEM: Route = Route::Admin(AdminTab::System);
const S3: &str = "s3://havn-backups/control-plane";
const NAS: &str = "sftp://nas.example.com/havn";
const HOUR: u64 = 3_600;
const DAY: u64 = 86_400;
const SECRET: &str = "wJalrXUtnFEMI";

/// An installation that can reach storage on another server.
fn start(test: &str) -> (Sim, Arc<FakeRemote>) {
    let remote = FakeRemote::new(test);
    let given = remote.clone();
    let sim = Sim::start_with(&fresh_dir(test), |config| config.remote = Some(given));
    (sim, remote)
}

fn login(user: &str) -> Option<Login> {
    Some(Login {
        user: user.to_owned(),
        secret: SECRET.to_owned(),
        ..Login::default()
    })
}

fn set_target(sim: &Sim, address: &str) -> Outcome {
    let command = Cmd::SetBackupTarget {
        address: address.to_owned(),
        login: login("havn"),
    };
    sim.engine.execute(&admin(), command.into())
}

/// The secret the last visit was made with, and the host key it asked for.
fn last_visit(remote: &FakeRemote) -> (String, Option<String>) {
    match remote.visits.lock().unwrap().last().unwrap().clone() {
        Place::S3 { secret_key, .. } => (secret_key.0, None),
        Place::Sftp {
            secret, host_key, ..
        } => (secret.0, host_key),
    }
}

/// Whether `sim` left nothing behind of what it sent or fetched.
fn is_tidy(sim: &Sim) -> bool {
    !sim.dir.join(backup::PASSING_DIR).exists()
}

#[test]
fn havns_own_backup_goes_to_another_server_and_comes_back_from_it() {
    let (sim, remote) = start("own-elsewhere");
    let mut h = sim.harness(SYSTEM);
    h.type_into("Backup target", S3)
        .type_into("Access key", "HAVNKEY")
        .type_into("Secret key", SECRET)
        .type_into("Endpoint", "https://s3.example.com/")
        .press("Save target")
        .wait(2);
    assert!(
        h.sees("Yes, every hour. The last one finished at"),
        "{}",
        h.text()
    );
    assert!(h.sees("Signed in as HAVNKEY at https://s3.example.com"));
    assert_eq!(remote.names("").len(), 1, "one archive");
    assert_eq!(
        remote.visits.lock().unwrap()[0],
        Place::S3 {
            endpoint: Some("https://s3.example.com".into()),
            region: "us-east-1".into(),
            bucket: "havn-backups".into(),
            prefix: "control-plane".into(),
            access_key: "HAVNKEY".into(),
            secret_key: Secret(SECRET.into()),
        }
    );
    assert!(is_tidy(&h.world));

    // The secret is nowhere to be read.
    h.world.engine.save().unwrap();
    for file in ["state.json", "audit.jsonl"] {
        let text = std::fs::read_to_string(h.world.dir.join(file)).unwrap();
        assert!(!text.contains(SECRET), "{file} holds the secret");
    }
    let shown = serde_json::to_string(&h.world.data()).unwrap();
    assert!(!shown.contains(SECRET), "a page is sent the secret");

    // Every hour, whichever key locks the secret by then.
    let run = |h: &havn_ui_demo::Harness<Sim>, command: Cmd| {
        h.world.engine.execute(&admin(), command.into()).unwrap();
    };
    run(&h, Cmd::ChangeKey);
    h.world.jump(HOUR);
    assert_eq!(remote.names("").len(), 2);
    assert_eq!(last_visit(&remote).0, SECRET);

    // On Sunday the newest is fetched and read back.
    let sunday = clock::utc(2026, 12, 20, 4, 0, 0).as_millis() - h.world.data().now.as_millis();
    h.world.jump(u64::try_from(sunday).unwrap() / 1_000);
    let backup = h.world.data().system.backup;
    assert!(
        backup.restore_tested.is_some() && backup.restore_failed.is_none(),
        "{backup:?}"
    );
    assert!(is_tidy(&h.world));

    // Two weeks on, the first ones go.
    let first = remote.names("")[0].clone();
    h.world.jump(14 * DAY);
    assert!(!remote.names("").contains(&first));
    assert!(h.world.data().system.backup.failing.is_none());

    // A fresh server needs the copy of the key and what is there.
    let fresh = fresh_dir("own-elsewhere-restored");
    let tokio = tokio::runtime::Runtime::new().unwrap();
    let restored = tokio
        .block_on(async {
            let place = remote.visits.lock().unwrap()[0].clone();
            let opened = remote.open(&place).await?;
            let key = h.world.dir.join(KEY_FILE);
            backup::elsewhere::restore(&*opened.files, None, &key, &fresh, h.world.data().now)
                .await
                .map_err(|error| error.to_string())
        })
        .unwrap();
    assert_eq!(
        Some(restored.archive.to_str().unwrap()),
        remote.names("").last().map(String::as_str)
    );
    assert!(fresh.join("state.json").exists() && fresh.join(KEY_FILE).exists());
    assert!(!fresh.join(backup::PASSING_DIR).exists());
}

#[test]
fn an_sftp_server_is_held_to_the_key_it_showed_first() {
    let (mut sim, remote) = start("host-key");
    set_target(&sim, NAS).unwrap();
    sim.pass(1);
    assert_eq!(last_visit(&remote).1, None, "nothing is known at first");
    let account = |sim: &Sim| sim.data().system.backup.account.unwrap();
    assert_eq!(account(&sim).host_key.as_deref(), Some(HOST_KEY));

    // Also after a restart of Havn.
    let mut sim = sim.restart(true);
    sim.jump(HOUR);
    let (secret, asked_for) = last_visit(&remote);
    assert_eq!(
        (secret.as_str(), asked_for.as_deref()),
        (SECRET, Some(HOST_KEY))
    );

    // The server was set up again: setting the target again trusts it anew.
    set_target(&sim, NAS).unwrap();
    assert_eq!(account(&sim).host_key, None);
    let before = sim.data().system.backup.last;
    sim.pass(1);
    assert_eq!(last_visit(&remote).1, None);
    assert_eq!(account(&sim).host_key.as_deref(), Some(HOST_KEY));
    assert_ne!(sim.data().system.backup.last, before, "tried at once");
}

#[test]
fn a_target_that_does_not_let_havn_in_is_said_plainly_and_tried_again() {
    let (sim, remote) = start("own-refused");
    remote.fails_with("it did not take the user or the password");
    set_target(&sim, NAS).unwrap();
    let mut h = sim.harness(SYSTEM);
    h.wait(2);
    assert!(
        h.sees("Havn could not write to sftp://nas.example.com/havn: it did not take the user or the password. Nothing was copied. Havn tries again every hour"),
        "{}",
        h.text()
    );
    let raised = |data: &Snapshot| {
        let alerts = &data.alerts.alerts;
        alerts
            .iter()
            .any(|alert| alert.rule == RuleKind::BackupFailing && !alert.is_over())
    };
    assert!(
        raised(&h.world.data()),
        "{:?}",
        h.world.data().alerts.alerts
    );
    assert!(is_tidy(&h.world));

    remote.works_again();
    h.world.jump(HOUR);
    h.wait(2);
    assert!(h.sees("Yes, every hour."), "{}", h.text());
    assert!(!raised(&h.world.data()));
}

#[test]
fn a_file_on_its_way_when_havn_stopped_is_gone_after_the_restart() {
    let (sim, remote) = start("own-cut-off");
    set_target(&sim, S3).unwrap();
    let left = sim.dir.join(backup::PASSING_DIR).join("backup");
    std::fs::create_dir_all(&left).unwrap();
    std::fs::write(left.join("havn-backup-x.havnbak"), "half").unwrap();
    sim.engine.save().unwrap();
    let mut sim = sim.restart(true);
    let backup = sim.data().system.backup;
    assert!(
        backup.failing.unwrap().1.contains("Havn restarted while"),
        "it is not pretended to have worked"
    );
    assert!(is_tidy(&sim));
    assert!(remote.names("").is_empty());
    sim.jump(HOUR);
    assert_eq!(remote.names("").len(), 1);
    assert!(sim.data().system.backup.failing.is_none());
}

/// Goes to the next Sunday at 04:00.
fn to_sunday(sim: &mut Sim) {
    let sunday = clock::utc(2026, 12, 20, 4, 0, 0).as_millis() - sim.data().now.as_millis();
    sim.jump(u64::try_from(sunday).unwrap() / 1_000);
}

#[test]
fn a_restore_test_that_finds_nobody_in_is_made_later_and_says_nothing_bad() {
    let (mut sim, remote) = start("own-test-later");
    set_target(&sim, S3).unwrap();
    sim.pass(1);
    // The hourly backup of that moment and the test find the target away.
    remote.fails_with("it did not answer");
    to_sunday(&mut sim);
    sim.pass(5);
    let backup = sim.data().system.backup;
    assert!(backup.failing.is_some(), "{backup:?}");
    assert_eq!((backup.restore_tested, backup.restore_failed), (None, None));

    // After the next backup that works, not next Sunday.
    remote.works_again();
    sim.pass(5);
    assert!(sim.data().system.backup.restore_tested.is_none());
    sim.jump(HOUR);
    sim.pass(2);
    let backup = sim.data().system.backup;
    assert!(backup.failing.is_none(), "{backup:?}");
    assert!(backup.restore_tested.is_some(), "{backup:?}");
}

#[test]
fn a_restore_test_that_a_restart_cut_off_is_made_after_it() {
    let (mut sim, remote) = start("own-test-restart");
    set_target(&sim, S3).unwrap();
    sim.pass(1);
    remote.gives_nothing.store(true, Ordering::SeqCst);
    to_sunday(&mut sim);
    sim.pass(2);
    assert!(sim.data().system.backup.restore_tested.is_none());
    remote.gives_nothing.store(false, Ordering::SeqCst);
    sim.engine.save().unwrap();
    let mut sim = sim.restart(true);
    sim.pass(2);
    let backup = sim.data().system.backup;
    assert!(backup.restore_tested.is_some(), "{backup:?}");
}

#[test]
fn a_key_that_may_not_read_is_said_after_a_day_without_a_restore_test() {
    let (mut sim, remote) = start("own-test-unread");
    set_target(&sim, S3).unwrap();
    sim.pass(1);
    remote.gives_nothing.store(true, Ordering::SeqCst);
    to_sunday(&mut sim);
    for _ in 0..23 {
        sim.jump(HOUR);
        sim.pass(1);
    }
    assert_eq!(sim.data().system.backup.restore_failed, None);
    for _ in 0..2 {
        sim.jump(HOUR);
        sim.pass(1);
    }
    let backup = sim.data().system.backup;
    assert!(backup.failing.is_none(), "{backup:?}");
    let (_, why) = backup.restore_failed.unwrap();
    assert_eq!(
        why,
        "it could not be fetched for a day: the key may not read"
    );
}

#[test]
fn what_a_backup_that_was_cut_off_left_there_goes_with_the_next() {
    let (mut sim, remote) = start("own-kept");
    set_target(&sim, S3).unwrap();
    remote.breaks_off.store(true, Ordering::SeqCst);
    sim.pass(1);
    assert!(sim.data().system.backup.failing.is_some());
    let left = |remote: &FakeRemote| {
        let names = remote.names("").into_iter();
        names.filter(|name| name.ends_with(".partial")).count()
    };
    assert_eq!(left(&remote), 1);
    remote.breaks_off.store(false, Ordering::SeqCst);
    sim.jump(HOUR);
    assert!(sim.data().system.backup.failing.is_none());
    assert_eq!((left(&remote), remote.names("").len()), (0, 1));
}

#[test]
fn any_backup_that_is_there_can_be_restored_by_its_name() {
    let (mut sim, remote) = start("own-named");
    set_target(&sim, S3).unwrap();
    sim.pass(1);
    sim.jump(HOUR);
    let names = remote.names("");
    let [first, newest] = names.as_slice() else {
        panic!("{names:?}")
    };
    std::fs::write(remote.folder.join(newest), "damaged").unwrap();
    let key = sim.dir.join(KEY_FILE);
    let now = sim.data().now;
    let tokio = tokio::runtime::Runtime::new().unwrap();
    let restore = |archive: Option<&str>| {
        let fresh = fresh_dir("own-named-restored");
        let place = remote.visits.lock().unwrap()[0].clone();
        tokio.block_on(async {
            let opened = remote.open(&place).await?;
            backup::elsewhere::restore(&*opened.files, archive, &key, &fresh, now)
                .await
                .map_err(|error| error.to_string())
        })
    };
    // The newest is of no use: it says which others there are.
    let others = format!(
        "To restore another backup, add its name to where it is. The newest others are: {first}."
    );
    let why = restore(None).unwrap_err();
    assert!(why.ends_with(&others), "{why}");
    let why = restore(Some("havn-backup-20200101T000000Z.havnbak")).unwrap_err();
    assert!(
        why.starts_with("There is no havn-backup-20200101T000000Z.havnbak there.")
            && why.contains(first.as_str()),
        "{why}"
    );
    let restored = restore(Some(first)).unwrap();
    assert_eq!(restored.archive.to_str(), Some(first.as_str()));

    // From a folder as well, where the file itself is named.
    let fresh = fresh_dir("own-named-folder");
    let why = backup::restore(&remote.folder, &key, &fresh, now).unwrap_err();
    assert!(why.to_string().ends_with(&others), "{why}");
    backup::restore(&remote.folder.join(first), &key, &fresh, now).unwrap();
}

#[test]
fn an_address_names_a_place_or_one_archive_in_it() {
    let name = "havn-backup-20261220T040000Z.havnbak";
    let one = format!("{S3}/{name}");
    let archive_in = backup::elsewhere::archive_in;
    assert_eq!(archive_in(&one), (S3, Some(name)));
    assert_eq!(archive_in(S3), (S3, None));
}

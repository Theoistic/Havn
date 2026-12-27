//! Buckets against the real engine: deleting by age, and copies at the
//! backup target, made every night and put back from there.

#![allow(clippy::unwrap_used)]

mod support;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use havn_engine::remote::utc_stamp;
use havn_engine::{Objects, backup};
use havn_types::Timestamp;
use havn_ui_contract::clock;
use havn_ui_contract::data::alerts::Status;
use havn_ui_contract::data::databases;
use havn_ui_contract::data::storage::{Bucket, Cmd, NO_TARGET};
use havn_ui_contract::data::target::Login;
use havn_ui_contract::data::{Outcome, Why, system};
use havn_ui_core::Route;
use havn_ui_demo::Harness;
use support::objects::FakeStore;
use support::{FakeRemote, Sim, admin, fresh_dir};

const NAS: &str = "sftp://nas.example.com/havn";
const HOUR: u64 = 3_600;
const DAY: u64 = 24 * HOUR;

/// An installation with the empty bucket media, whose copies go nowhere yet.
fn ready(test: &str) -> (Harness<Sim>, Arc<FakeStore>, Arc<FakeRemote>) {
    let (store, remote) = (FakeStore::new(test), FakeRemote::new(test));
    let (objects, given) = (store.clone(), remote.clone());
    let sim = Sim::start_with(&fresh_dir(test), |config| {
        config.remote = Some(given);
        config.objects = Some(Objects {
            store: objects,
            endpoint: "https://s3.example.com".to_owned(),
        });
    });
    let mut h = sim.harness(Route::Storage);
    h.type_into("Name", "media").press("Create bucket").wait(1);
    h.press_in("media", "Manage");
    (h, store, remote)
}

fn run(h: &Harness<Sim>, command: Cmd) -> Outcome {
    h.world.engine.execute(&admin(), command.into())
}

fn copy_to(h: &Harness<Sim>, url: &str) {
    let set = databases::Cmd::SetTarget {
        url: url.into(),
        login: Some(Login {
            user: "havn".into(),
            secret: "wJalrXUtnFEMI".into(),
            ..Login::default()
        }),
    };
    h.world.engine.execute(&admin(), set.into()).unwrap();
}

fn media(h: &Harness<Sim>) -> Bucket {
    h.world.data().storage.bucket("media").cloned().unwrap()
}

fn now(h: &Harness<Sim>) -> Timestamp {
    h.world.data().now
}

/// Lets time go to ten past three, `nights` times, and the night's work end.
fn nights(h: &mut Harness<Sim>, nights: u32) {
    for _ in 0..nights {
        let now = now(h);
        let clock = h.world.data().system.installation.clock();
        let civil = clock.civil(now);
        let seconds = u64::from(civil.hour * 3_600 + civil.minute * 60 + civil.second);
        let due = 3 * HOUR + 10 * 60;
        let wait = if seconds < due { due } else { due + DAY } - seconds;
        h.world.jump(wait);
        h.wait(3);
    }
}

fn holds(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    let pairs = pairs.iter();
    pairs
        .map(|(key, text)| ((*key).to_owned(), (*text).to_owned()))
        .collect()
}

fn there(remote: &FakeRemote) -> usize {
    remote.names("buckets/media/objects").len()
}

fn alert(h: &Harness<Sim>) -> Option<Status> {
    let alerts = h.world.data().alerts.alerts;
    let about = alerts.iter().find(|alert| alert.key == "bucket-copies");
    about.map(|alert| alert.status.clone())
}

#[test]
fn objects_that_are_too_old_go_every_night() {
    let (mut h, store, _) = ready("buckets-aged");
    let start = now(&h);
    let ago = |days: u64| start.minus(std::time::Duration::from_secs(days * DAY));
    store.write("media", "old.txt", "old", ago(31));
    store.write("media", "newer.txt", "newer", ago(28));
    h.type_into("Delete objects older than, in days", "30")
        .press("Set the rule")
        .press_in_dialog("Set the rule")
        .wait(2);
    assert!(h.sees("The first pass runs tonight."), "{}", h.text());
    assert_eq!(store.holds("media").len(), 2, "not before the night");
    nights(&mut h, 1);
    assert_eq!(store.holds("media"), holds(&[("newer.txt", "newer")]));
    nights(&mut h, 3);
    assert!(store.holds("media").is_empty());
    assert_eq!(media(&h).objects, 0);

    h.press("Stop deleting by age").wait(1);
    store.write("media", "older.txt", "older", ago(90));
    nights(&mut h, 1);
    assert_eq!(store.holds("media").len(), 1);
    let refused = Cmd::SetLifecycle {
        name: "media".into(),
        days: Some(0),
    };
    assert_eq!(run(&h, refused).unwrap_err().why, Why::Invalid);
}

#[test]
fn a_bucket_is_copied_every_night_and_only_what_is_new_is_sent() {
    let (mut h, store, remote) = ready("buckets-copied");
    let copy_now = || Cmd::CopyNow {
        name: "media".into(),
    };
    assert_eq!(run(&h, copy_now()).unwrap_err().message, NO_TARGET);
    assert!(h.sees("Nowhere to."), "{}", h.text());
    copy_to(&h, NAS);
    let start = now(&h);
    store.write("media", "logo.png", "a logo", start);
    store.write("media", "price.txt", "10", start);
    h.wait(2);
    assert_eq!(there(&remote), 0, "not before the night");
    nights(&mut h, 1);
    assert_eq!((there(&remote), media(&h).copies.len()), (2, 1));
    let clock = h.world.data().system.installation.clock();
    let first = media(&h).copies[0];
    assert!(clock.stamp(first).ends_with("03:10"), "{first:?}");

    // One is replaced, one goes: the target has all three from now on.
    store.write("media", "price.txt", "12", now(&h));
    store.remove("media", "logo.png");
    nights(&mut h, 1);
    assert_eq!((there(&remote), media(&h).copies.len()), (3, 2));

    // Two weeks after they were first missed, the old ones go.
    nights(&mut h, 13);
    assert_eq!(there(&remote), 3);
    nights(&mut h, 1);
    assert_eq!(there(&remote), 1);
    assert_eq!(media(&h).copies.len(), 14);
    assert!(!media(&h).copies.contains(&first));
    assert!(media(&h).copy_failing.is_none());

    // By hand, any time.
    store.write("media", "new.txt", "new", now(&h));
    h.press("Copy it now").wait(3);
    assert_eq!((there(&remote), media(&h).copies.len()), (2, 15));

    // Switched off, the copies stay as long as they would have.
    h.press("Stop copying it")
        .press_in_dialog("Stop copying")
        .wait(1);
    nights(&mut h, 13);
    assert_eq!(there(&remote), 2);
    nights(&mut h, 2);
    assert_eq!((there(&remote), media(&h).copies.len()), (0, 0));
    assert!(remote.names("buckets/media").is_empty());
}

#[test]
fn a_bucket_is_put_back_and_keeps_what_was_added_since() {
    let (mut h, store, remote) = ready("buckets-put-back");
    copy_to(&h, NAS);
    let start = now(&h);
    for (key, text) in [("a.txt", "a"), ("b.txt", "b"), ("c.txt", "c")] {
        store.write("media", key, text, start);
    }
    nights(&mut h, 1);
    let copy = media(&h).copies[0];
    store.remove("media", "a.txt");
    store.write("media", "b.txt", "spoilt", now(&h));
    store.write("media", "d.txt", "d", now(&h));
    let back = [
        ("a.txt", "a"),
        ("b.txt", "b"),
        ("c.txt", "c"),
        ("d.txt", "d"),
    ];

    let when = h.world.data().system.installation.clock().stamp(copy);
    h.wait(1)
        .press_in(&copy.as_millis().to_string(), "Put back");
    assert!(h.sees("What was written over since"), "{}", h.text());
    h.press_in_dialog("Put it back").wait(3);
    assert_eq!(store.holds("media"), holds(&back));
    let ended = media(&h).put_back.unwrap();
    assert_eq!(
        (ended.ok, ended.text.as_str()),
        (
            true,
            format!("2 objects of media are as they were on {when} again. What was added since is still there.").as_str()
        )
    );
    // Its files are there already: nothing is sent twice.
    let before = there(&remote);
    nights(&mut h, 1);
    assert_eq!(there(&remote), before + 1, "only d.txt");

    // Emptied and deleted, it comes back under its old name.
    let name = || "media".to_owned();
    let copy = media(&h).copies[0];
    run(&h, Cmd::EmptyBucket { name: name() }).unwrap();
    h.wait(1);
    run(&h, Cmd::DeleteBucket { name: name() }).unwrap();
    h.wait(1);
    assert!(h.sees("Deleted buckets."), "{}", h.text());
    run(&h, Cmd::CreateBucket { name: name() }).unwrap();
    let put_back = |to| Cmd::PutBack { name: name(), to };
    // Havn restarts before it has begun: it is picked up.
    run(&h, put_back(copy)).unwrap();
    assert_eq!(run(&h, put_back(copy)).unwrap_err().why, Why::Conflict);
    let mut h = h.world.restart(true).harness(Route::Storage);
    h.wait(3);
    assert_eq!(store.holds("media"), holds(&back));
    let never = clock::utc(2020, 1, 1, 0, 0, 0);
    assert_eq!(run(&h, put_back(never)).unwrap_err().why, Why::Missing);
}

#[test]
fn what_is_left_of_a_deleted_bucket_goes_after_two_weeks() {
    let (mut h, store, remote) = ready("buckets-deleted");
    copy_to(&h, NAS);
    store.write("media", "a.txt", "a", now(&h));
    nights(&mut h, 1);
    store.remove("media", "a.txt");
    h.wait(1);
    let name = "media".to_owned();
    run(&h, Cmd::DeleteBucket { name }).unwrap();
    nights(&mut h, 13);
    assert_eq!(there(&remote), 1);
    nights(&mut h, 2);
    assert!(h.world.data().storage.kept.is_empty());
    for folder in ["", "/objects", "/copies"] {
        let left = remote.names(&format!("buckets/media{folder}"));
        assert!(left.is_empty(), "{folder}: {left:?}");
    }
}

#[test]
fn a_copy_that_fails_is_said_and_finished_when_the_target_is_back() {
    let (mut h, store, remote) = ready("buckets-failing");
    copy_to(&h, NAS);
    store.write("media", "a.txt", "a", now(&h));
    remote.fails_with("it did not answer");
    nights(&mut h, 1);
    let (since, why) = media(&h).copy_failing.unwrap();
    assert_eq!(why, "it did not answer");
    assert!(h.sees("It cannot be copied to"), "{}", h.text());
    assert_eq!(alert(&h), Some(Status::Open));
    h.world.pass(700);
    assert_eq!(media(&h).copy_failing.unwrap().0, since, "since the first");

    // It waits for its next try, and for no longer than a person does.
    remote.works_again();
    h.wait(5);
    assert!(media(&h).copy_failing.is_some());
    // The night's copy survives a restart of Havn.
    let mut h = h.world.restart(true).harness(Route::Storage);
    h.wait(3);
    assert_eq!((there(&remote), media(&h).copies.len()), (1, 1));
    assert!(media(&h).copy_failing.is_none());
    assert_ne!(alert(&h), Some(Status::Open));

    // Putting back says what is wrong, and changes nothing.
    let to = media(&h).copies[0];
    store.remove("media", "a.txt");
    let name = "media".to_owned();
    let lost = remote.names("buckets/media/objects").remove(0);
    std::fs::remove_file(remote.folder.join("buckets/media/objects").join(lost)).unwrap();
    run(&h, Cmd::PutBack { name, to }).unwrap();
    h.wait(3);
    let ended = media(&h).put_back.unwrap();
    assert!(
        !ended.ok && ended.text.contains("a.txt: "),
        "{}",
        ended.text
    );
    assert!(ended.text.contains("What is back stays."));

    // Another address knows none of the copies at the first one.
    copy_to(&h, "s3://havn-backups/other");
    assert!(media(&h).copies.is_empty());
}

#[test]
fn an_object_that_is_replaced_while_the_bucket_is_copied_is_in_the_copy() {
    let (mut h, store, _) = ready("buckets-replaced");
    copy_to(&h, NAS);
    let start = now(&h);
    store.write("media", "price.txt", "10", start);
    store.write_meanwhile("media", "price.txt", "12", start);
    nights(&mut h, 1);
    let to = media(&h).copies[0];
    store.remove("media", "price.txt");
    let name = "media".to_owned();
    run(&h, Cmd::PutBack { name, to }).unwrap();
    h.wait(3);
    assert_eq!(store.holds("media"), holds(&[("price.txt", "12")]));
    assert!(!h.world.dir.join(backup::PASSING_DIR).exists());
}

#[test]
fn a_target_that_deletes_nothing_still_gets_every_copy() {
    let (mut h, store, remote) = ready("buckets-kept-there");
    copy_to(&h, NAS);
    remote.keeps_all.store(true, Ordering::SeqCst);
    store.write("media", "a.txt", "1", now(&h));
    nights(&mut h, 1);
    store.write("media", "a.txt", "2", now(&h));
    nights(&mut h, 15);
    let bucket = media(&h);
    assert_eq!((bucket.copying, bucket.copy_failing), (false, None));
    assert_eq!(bucket.copies.len(), 14, "older ones are not offered");
    assert_eq!(there(&remote), 2);
    let (_, why) = h.world.data().storage.tidying_failing.unwrap();
    assert_eq!(why, "the key may not delete");
    assert_ne!(alert(&h), Some(Status::Open), "nothing is missing");
    assert!(h.sees("Old copies cannot be deleted at"), "{}", h.text());

    remote.keeps_all.store(false, Ordering::SeqCst);
    nights(&mut h, 1);
    assert_eq!(h.world.data().storage.tidying_failing, None);
    assert_eq!(there(&remote), 1);
    assert_eq!(remote.names("buckets/media/copies").len(), 14);
}

#[test]
fn a_copy_that_was_cut_off_leaves_nothing_at_the_target() {
    let (mut h, store, remote) = ready("buckets-cut-off");
    copy_to(&h, NAS);
    store.write("media", "a.txt", "a", now(&h));
    remote.breaks_off.store(true, Ordering::SeqCst);
    nights(&mut h, 1);
    let left = |remote: &FakeRemote| {
        let names = remote.names("buckets/media/objects").into_iter();
        names.filter(|name| name.ends_with(".partial")).count()
    };
    assert_eq!(left(&remote), 1);
    assert_eq!(
        media(&h).copy_failing.unwrap().1,
        "a.txt: the connection broke"
    );
    remote.breaks_off.store(false, Ordering::SeqCst);
    h.world.pass(700);
    assert_eq!((left(&remote), there(&remote)), (0, 1));
}

#[test]
fn what_is_put_back_under_a_rule_goes_again_and_that_is_said() {
    let (mut h, store, _) = ready("buckets-rule");
    copy_to(&h, NAS);
    let ago = |h: &Harness<Sim>, days: u64| {
        let age = std::time::Duration::from_secs(days * DAY);
        now(h).minus(age)
    };
    store.write("media", "old.txt", "old", ago(&h, 40));
    store.write("media", "new.txt", "new", ago(&h, 1));
    nights(&mut h, 1);
    let name = || "media".to_owned();
    let to = media(&h).copies[0];
    let days = Some(30);
    run(&h, Cmd::SetLifecycle { name: name(), days }).unwrap();
    store.remove("media", "old.txt");
    store.remove("media", "new.txt");
    let note = run(&h, Cmd::PutBack { name: name(), to }).unwrap().note;
    assert!(note.unwrap().contains("30 days"));
    h.wait(3);
    assert_eq!(store.holds("media").len(), 2);
    let ended = media(&h).put_back.unwrap();
    assert!(
        ended.ok && ended.text.contains("1 of them"),
        "{}",
        ended.text
    );
    nights(&mut h, 1);
    assert_eq!(store.holds("media"), holds(&[("new.txt", "new")]));
}

#[test]
fn a_restored_havn_copies_no_bucket_until_it_takes_over_and_puts_them_back() {
    let (mut h, store, remote) = ready("buckets-restored");
    copy_to(&h, NAS);
    store.write("media", "logo.png", "a logo", now(&h));
    nights(&mut h, 1);
    let first = media(&h).copies[0];

    // The old Havn makes another copy after its last archive.
    let lists = remote.folder.join("buckets/media/copies");
    let list = |at: Timestamp| lists.join(format!("{}.json", utc_stamp(at)));
    let copy = first.plus(Duration::from_secs(3_600));
    std::fs::copy(list(first), list(copy)).unwrap();
    let mut h = h.world.moved("buckets-restored").harness(Route::Storage);
    store.remove("media", "logo.png");
    nights(&mut h, 15);
    assert_eq!((there(&remote), media(&h).copies), (1, vec![copy, first]));
    let name = || "media".to_owned();
    let refused = run(&h, Cmd::CopyNow { name: name() }).unwrap_err();
    assert_eq!(refused.message, system::HELD_BACK);

    run(
        &h,
        Cmd::PutBack {
            name: name(),
            to: copy,
        },
    )
    .unwrap();
    h.wait(3);
    assert_eq!(store.holds("media"), holds(&[("logo.png", "a logo")]));
    h.world
        .engine
        .execute(&admin(), system::Cmd::TakeOver.into())
        .unwrap();
    nights(&mut h, 1);
    assert_eq!((there(&remote), media(&h).copies.len()), (1, 1));
    assert!(
        media(&h).copies[0] > copy,
        "a new one, and the old ones went"
    );
}

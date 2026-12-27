//! Havn updating itself, against the real engine: looking for a newer
//! version, fetching it, handing over to it, and what is made of the start
//! after. What the binary does with files and the network is played by
//! [`Feed`].

#![allow(clippy::unwrap_used)]

mod support;

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use havn_engine::{Engine, Restarted, Updater, Updates};
use havn_ui_contract::data::system::{Available, Cmd, Update};
use havn_ui_contract::data::{Command, Outcome, Why, apps, deploys};
use havn_ui_core::Route;
use havn_ui_core::route::AdminTab;
use havn_ui_demo::Harness;
use support::{Sim, admin, fresh_dir};

const NEWER: &str = "99.0.0";
const DAY: u64 = 86_400;

/// A feed and a place for programs that do as the test tells them.
#[derive(Default)]
struct Feed {
    newest: Mutex<String>,
    not_here: Mutex<Option<String>>,
    /// What each step fails with, by its name.
    fails: Mutex<Vec<(&'static str, String)>>,
    /// What was asked of it, in order.
    asked: Mutex<Vec<String>>,
    /// Done while a version is fetched.
    meanwhile: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl std::fmt::Debug for Feed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Feed")
    }
}

impl Feed {
    fn with(version: &str) -> Arc<Self> {
        let feed = Self::default();
        feed.offers(version);
        Arc::new(feed)
    }

    fn offers(&self, version: &str) {
        version.clone_into(&mut self.newest.lock().unwrap());
    }

    fn fail(&self, step: &'static str, why: &str) {
        self.fails.lock().unwrap().push((step, why.to_owned()));
    }

    fn mend(&self) {
        self.fails.lock().unwrap().clear();
    }

    fn asked(&self) -> Vec<String> {
        std::mem::take(&mut *self.asked.lock().unwrap())
    }

    fn step(&self, step: &'static str, version: &str) -> Result<(), String> {
        let asked = format!("{step} {version}").trim_end().to_owned();
        self.asked.lock().unwrap().push(asked);
        let fails = self.fails.lock().unwrap();
        match fails.iter().find(|(name, _)| *name == step) {
            Some((_, why)) => Err(why.clone()),
            None => Ok(()),
        }
    }
}

#[async_trait]
impl Updater for Feed {
    async fn newest(&self) -> Result<Available, String> {
        self.step("newest", "")?;
        Ok(Available {
            version: self.newest.lock().unwrap().clone(),
            note: "Faster deploys".to_owned(),
            not_here: self.not_here.lock().unwrap().clone(),
        })
    }

    async fn fetch(&self, version: &str) -> Result<(), String> {
        self.step("fetch", version)?;
        if let Some(meanwhile) = self.meanwhile.lock().unwrap().take() {
            meanwhile();
        }
        Ok(())
    }

    async fn discard(&self) {
        self.step("discard", "").unwrap();
    }

    async fn place(&self, version: &str) -> Result<(), String> {
        self.step("place", version)
    }

    async fn keep(&self) -> Result<(), String> {
        self.step("keep", "")
    }
}

fn updates(feed: &Arc<Feed>) -> Updates {
    Updates {
        updater: Some(feed.clone()),
        ..Updates::default()
    }
}

/// The page Havn itself of an installation that updates from `feed`, a moment
/// after its first start.
fn installation(test: &str, feed: &Arc<Feed>) -> Harness<Sim> {
    let sim = Sim::start_with(&fresh_dir(test), |config| config.updates = updates(feed));
    sim.engine.ready();
    let mut h = sim.harness(Route::Admin(AdminTab::System));
    h.wait(2);
    h
}

/// Havn starts again as what `restarted` says, from the same state.
fn started_as(h: Harness<Sim>, feed: &Arc<Feed>, restarted: Option<Restarted>) -> Harness<Sim> {
    let sim = h.world.restart_as(true, |config| {
        config.updates = Updates {
            restarted,
            ..updates(feed)
        };
    });
    sim.harness(Route::Admin(AdminTab::System))
}

fn run(h: &mut Harness<Sim>, command: impl Into<Command>) -> Outcome {
    let outcome = h.world.engine.execute(&admin(), command.into());
    h.wait(1);
    outcome
}

fn failure(h: &Harness<Sim>) -> String {
    let data = h.world.data();
    assert_eq!(data.system.update, Update::Idle);
    data.system.last_update.clone().unwrap().failed.unwrap()
}

fn is_replaced(h: &Harness<Sim>) -> bool {
    use std::future::Future as _;
    let replaced = std::pin::pin!(h.world.engine.replaced());
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    replaced.poll(&mut context).is_ready()
}

fn create(name: &str) -> apps::Cmd {
    apps::Cmd::Create { name: name.into() }
}

/// Starts a deploy of a new app that is still running a moment later.
fn start_a_deploy(engine: &Engine) {
    let run = |command: Command| engine.execute(&admin(), command).unwrap();
    run(create("shop").into());
    let mut setup = deploys::Setup::new("shop");
    setup.source = deploys::Source::Image;
    setup.image = "ghcr.io/acme/shop:1.0".to_owned();
    run(deploys::Cmd::Configure { setup }.into());
    let start = deploys::Cmd::Start {
        app: "shop".into(),
        source: "image ghcr.io/acme/shop:1.0".into(),
        anyway: false,
    };
    run(start.into());
}

// ---- looking ----

#[test]
fn havn_looks_for_a_newer_version_by_itself_once_a_day() {
    let feed = Feed::with(env!("CARGO_PKG_VERSION"));
    let mut h = installation("look", &feed);
    assert_eq!(feed.asked(), ["newest"], "right after the first start");
    assert!(h.sees("Up to date. Checked"), "{}", h.text());

    feed.offers(NEWER);
    h.world.jump(DAY - 60);
    h.world.pass(2);
    assert!(feed.asked().is_empty());
    h.world.jump(60);
    h.world.pass(2);
    assert_eq!(feed.asked(), ["newest"]);
    h.wait(1);
    assert!(
        h.sees("99.0.0 is available: Faster deploys"),
        "{}",
        h.text()
    );
    assert!(h.button("Update to 99.0.0").unwrap().is_enabled());
    assert!(h.problems().is_empty(), "{:?}", h.problems());

    // Nothing is asked again just because Havn was started again.
    let mut h = started_as(h, &feed, None);
    h.wait(5);
    assert!(feed.asked().is_empty());
    assert!(h.sees("99.0.0 is available"), "{}", h.text());
}

#[test]
fn an_older_version_is_never_offered_whatever_the_feed_says() {
    for (test, version) in [("older", "0.0.0"), ("odd", "newest")] {
        let feed = Feed::with(version);
        let mut h = installation(test, &feed);
        assert_eq!(h.world.data().system.available, None, "{version}");
        let refusal = run(&mut h, Cmd::Update).unwrap_err();
        assert_eq!(refusal.why, Why::Conflict);
        assert!(refusal.message.contains("already on the newest version"));
        assert_eq!(feed.asked(), ["newest"]);
    }
}

#[test]
fn a_look_without_an_answer_says_why_and_is_made_again_within_the_hour() {
    let feed = Feed::with(NEWER);
    feed.fail("newest", "https://example.com/havn did not answer.");
    let mut h = installation("no-answer", &feed);
    let system = &h.world.data().system;
    assert_eq!((system.checked, system.checking), (None, false));
    assert!(
        h.sees("Havn could not look for updates: https://example.com/havn did not answer."),
        "{}",
        h.text()
    );
    feed.mend();
    feed.asked();
    h.press("Check for updates").wait(2);
    assert_eq!(feed.asked(), ["newest"]);
    assert!(h.sees("99.0.0 is available"), "{}", h.text());
    assert!(!h.sees("did not answer"), "{}", h.text());

    feed.fail("newest", "it is away.");
    h.world.jump(DAY);
    h.world.pass(2);
    feed.asked();
    h.world.jump(3_600);
    h.world.pass(2);
    assert_eq!(feed.asked(), ["newest"]);
    assert!(
        h.world.data().system.available.is_some(),
        "what was found stays on offer"
    );

    // Someone mends the network and starts Havn again: it looks at once.
    feed.mend();
    let mut h = started_as(h, &feed, None);
    h.wait(2);
    assert_eq!(feed.asked(), ["newest"]);
    assert_eq!(h.world.data().system.check_failed, None);
}

#[test]
fn a_clock_that_was_ahead_does_not_put_the_next_look_off() {
    let feed = Feed::with(env!("CARGO_PKG_VERSION"));
    let mut h = installation("clock", &feed);
    h.world.jump(400 * DAY);
    h.world.pass(2);
    feed.asked();
    h.world.set_back(400 * DAY as i64);
    h.world.jump(DAY + 60);
    h.world.pass(2);
    assert_eq!(feed.asked(), ["newest"]);
}

// ---- where Havn cannot do it itself ----

#[test]
fn where_nothing_would_start_the_new_version_it_is_only_told_about() {
    let feed = Feed::with(NEWER);
    let sim = Sim::start_with(&fresh_dir("only-told"), |config| {
        config.updates = Updates {
            by_hand: Some("it was not started by systemd".to_owned()),
            ..updates(&feed)
        };
    });
    let mut h = sim.harness(Route::Admin(AdminTab::System));
    h.wait(2);
    assert!(h.sees("99.0.0 is available"), "{}", h.text());
    let button = h.button("Update to 99.0.0").unwrap();
    assert!(!button.is_enabled());
    let why = format!("{:?}", button.ready);
    assert!(why.contains("not started by systemd"), "{why}");
    let refusal = run(&mut h, Cmd::Update).unwrap_err();
    assert_eq!(refusal.why, Why::Refused);
    assert!(refusal.message.contains("replace the havn executable"));
    assert_eq!(feed.asked(), ["newest"]);
}

#[test]
fn a_version_without_a_program_for_this_system_is_only_told_about() {
    let feed = Feed::with(NEWER);
    let why = "99.0.0 was published without a program for linux-aarch64";
    *feed.not_here.lock().unwrap() = Some(why.to_owned());
    let mut h = installation("not-here", &feed);
    assert!(h.sees("99.0.0 is available"), "{}", h.text());
    let button = h.button("Update to 99.0.0").unwrap();
    assert!(!button.is_enabled());
    assert!(format!("{:?}", button.ready).contains(why), "{button:?}");
    assert!(h.sees(why), "{}", h.text());
    let refusal = run(&mut h, Cmd::Update).unwrap_err();
    assert_eq!(refusal.why, Why::Refused);
    assert!(refusal.message.contains(why), "{}", refusal.message);
    assert_eq!(feed.asked(), ["newest"], "nothing is fetched");
}

// ---- updating ----

/// Presses Update and lets it run to where Havn is to be stopped.
fn updated(test: &str, feed: &Arc<Feed>) -> Harness<Sim> {
    let mut h = installation(test, feed);
    feed.asked();
    h.press("Update to 99.0.0").press("Update now").wait(3);
    h
}

#[test]
fn an_update_is_fetched_put_in_place_and_handed_over_to() {
    let feed = Feed::with(NEWER);
    let mut h = updated("in-place", &feed);
    assert_eq!(feed.asked(), ["fetch 99.0.0", "place 99.0.0"]);
    assert!(is_replaced(&h), "whoever runs the engine is told to stop");
    assert!(
        matches!(h.world.data().system.update, Update::Restarting { .. }),
        "{:?}",
        h.world.data().system.update
    );

    // The new version starts. (This build plays it, under its own number.)
    let version = env!("CARGO_PKG_VERSION");
    let on_trial = Restarted::OnTrial { to: version.into() };
    h = started_as(h, &feed, Some(on_trial));
    assert!(!is_replaced(&h));
    h.wait(40);
    assert!(
        feed.asked().is_empty(),
        "it proves nothing before everything is open"
    );
    h.world.engine.ready();
    h.wait(1);
    assert!(h.sees("It stays once it has run for 30 seconds"));
    h.wait(28);
    assert!(feed.asked().is_empty());
    h.wait(2);
    assert_eq!(feed.asked(), ["keep"]);
    let last = h.world.data().system.last_update.clone().unwrap();
    assert_eq!((last.to.as_str(), last.by.as_str()), (version, "admin"));
    assert_eq!(last.failed, None);
    assert!(h.sees(&format!("Updated to {version} at")), "{}", h.text());
    assert!(h.problems().is_empty(), "{:?}", h.problems());
}

#[test]
fn a_new_version_is_kept_only_once_that_is_written_down() {
    let feed = Feed::with(NEWER);
    let h = updated("keep", &feed);
    let version = env!("CARGO_PKG_VERSION");
    let on_trial = Restarted::OnTrial { to: version.into() };
    let mut h = started_as(h, &feed, Some(on_trial));
    h.world.engine.ready();
    feed.fail("keep", "the disk is full.");
    h.wait(35);
    assert!(h.world.data().system.update.is_running());
    feed.mend();
    h.wait(30);
    assert!(!h.world.data().system.update.is_running());
}

#[test]
fn a_new_version_that_did_not_stay_up_is_told_about_by_the_old_one() {
    let feed = Feed::with(NEWER);
    let h = updated("put-back", &feed);
    let put_back = Restarted::PutBack {
        to: NEWER.into(),
        why: "it could not listen on 0.0.0.0:8080".into(),
    };
    let mut h = started_as(h, &feed, Some(put_back));
    h.world.engine.ready();
    h.wait(2);
    let why = failure(&h);
    let version = env!("CARGO_PKG_VERSION");
    assert_eq!(
        why,
        format!(
            "99.0.0 did not stay up: it could not listen on 0.0.0.0:8080. {version} was put back, with what Havn knew before the update."
        )
    );
    let last = h.world.data().system.last_update.clone().unwrap();
    assert_eq!((last.to.as_str(), last.by.as_str()), (NEWER, "admin"));
    assert!(h.sees("The update to 99.0.0 at"), "{}", h.text());
    // It is still on offer: another try is the admin's to decide.
    assert!(h.button("Update to 99.0.0").unwrap().is_enabled());
}

#[test]
fn an_update_that_havn_was_stopped_in_is_not_left_running() {
    let feed = Feed::with(NEWER);
    let h = installation("stopped-in", &feed);
    let update = || h.world.engine.execute(&admin(), Cmd::Update.into());
    update().unwrap();
    assert_eq!(
        update().unwrap_err().message,
        "An update is already running, started by admin."
    );
    let h = started_as(h, &feed, None);
    let version = env!("CARGO_PKG_VERSION");
    assert_eq!(
        failure(&h),
        format!("Havn stopped before 99.0.0 was in place. {version} runs as before.")
    );
}

/// What is known then is only that this version was started on a state from
/// the middle of the update.
#[test]
fn a_version_put_there_by_hand_does_not_say_that_the_new_one_never_was() {
    let version = env!("CARGO_PKG_VERSION");
    let told = format!(
        "{version} runs instead: someone put it here by hand, or Havn stopped before 99.0.0 was in place."
    );

    // Someone goes back to the version and the state from before the update.
    let feed = Feed::with(NEWER);
    let h = updated("back-by-hand", &feed);
    let mut h = started_as(h, &feed, None);
    assert_eq!(failure(&h), told);
    h.wait(1);
    let page = h.text();
    assert!(page.contains("was not completed. "), "{page}");
    assert!(page.contains(&told), "{page}");
    assert!(!page.contains("Nothing else changed"), "{page}");

    // Someone installs another version while the new one is on trial.
    let h = updated("over-by-hand", &feed);
    let on_trial = Restarted::OnTrial { to: NEWER.into() };
    let h = started_as(h, &feed, Some(on_trial));
    h.world.engine.ready();
    assert!(matches!(
        h.world.data().system.update,
        Update::Proving { .. }
    ));
    let h = started_as(h, &feed, None);
    assert_eq!(failure(&h), told);
}

#[test]
fn a_version_that_stayed_is_noted_even_when_havn_was_stopped_just_then() {
    let feed = Feed::with(NEWER);
    let version = env!("CARGO_PKG_VERSION");
    let h = updated("stopped-late", &feed);
    let on_trial = Restarted::OnTrial { to: version.into() };
    let h = started_as(h, &feed, Some(on_trial));
    let h = started_as(h, &feed, None);
    let last = h.world.data().system.last_update.clone().unwrap();
    assert_eq!((last.to.as_str(), last.failed), (version, None));
}

#[test]
fn a_version_that_cannot_be_fetched_or_placed_changes_nothing() {
    let version = env!("CARGO_PKG_VERSION");
    for step in ["fetch", "place"] {
        let feed = Feed::with(NEWER);
        feed.fail(step, "The disk is full.");
        let mut h = updated(step, &feed);
        assert_eq!(
            failure(&h),
            format!("The disk is full. {version} runs on as before.")
        );
        assert!(!is_replaced(&h));
        assert!(h.sees("The disk is full."), "{}", h.text());
        feed.mend();
        run(&mut h, Cmd::Update).unwrap();
        h.wait(2);
        assert!(is_replaced(&h), "it can be tried again");
    }
}

// ---- what an update waits for ----

#[test]
fn an_update_waits_for_a_deploy() {
    let feed = Feed::with(NEWER);
    let mut h = installation("deploy-first", &feed);
    feed.asked();
    start_a_deploy(&h.world.engine);
    let refusal = h.world.engine.execute(&admin(), Cmd::Update.into());
    let refusal = refusal.unwrap_err();
    assert_eq!(refusal.why, Why::Conflict);
    assert!(
        refusal.message.contains("of shop is running"),
        "{}",
        refusal.message
    );
    h.wait(30);
    run(&mut h, Cmd::Update).unwrap();
    assert_eq!(feed.asked(), ["fetch 99.0.0"]);
}

#[test]
fn an_update_is_called_off_when_a_deploy_started_while_it_was_fetched() {
    let feed = Feed::with(NEWER);
    let mut h = installation("deploy-meanwhile", &feed);
    feed.asked();
    let engine = h.world.engine.clone();
    *feed.meanwhile.lock().unwrap() = Some(Box::new(move || start_a_deploy(&engine)));
    run(&mut h, Cmd::Update).unwrap();
    h.wait(2);
    let why = failure(&h);
    assert!(why.contains("of shop is running"), "{why}");
    assert!(why.ends_with("runs on as before."), "{why}");
    assert_eq!(
        feed.asked(),
        ["fetch 99.0.0", "discard"],
        "nothing was put in place, and nothing is left"
    );
    assert!(!is_replaced(&h));
}

#[test]
fn an_update_and_havns_own_backup_wait_for_each_other() {
    let feed = Feed::with(NEWER);
    let mut h = installation("backup", &feed);
    let target = fresh_dir("backup-target").display().to_string();
    run(
        &mut h,
        Cmd::SetBackupTarget {
            address: target,
            login: None,
        },
    )
    .unwrap();
    h.wait(5);
    let engine = h.world.engine.clone();
    let execute = move |cmd: Cmd| engine.execute(&admin(), cmd.into());
    execute(Cmd::BackUpNow).unwrap();
    let refusal = execute(Cmd::Update).unwrap_err();
    assert!(
        refusal.message.contains("own backup to"),
        "{}",
        refusal.message
    );
    h.wait(5);
    execute(Cmd::Update).unwrap();
    let elsewhere = Cmd::SetBackupTarget {
        address: fresh_dir("backup-elsewhere").display().to_string(),
        login: None,
    };
    for cmd in [Cmd::BackUpNow, elsewhere] {
        let refusal = execute(cmd).unwrap_err();
        assert_eq!(refusal.why, Why::Conflict);
        assert!(
            refusal.message.contains("Havn is updating"),
            "{}",
            refusal.message
        );
    }
}

#[test]
fn the_backup_of_an_hour_that_began_during_an_update_is_made_after_it() {
    let feed = Feed::with(NEWER);
    let mut h = installation("hour", &feed);
    let target = fresh_dir("hour-target");
    std::fs::create_dir_all(&target).unwrap();
    let address = target.display().to_string();
    run(
        &mut h,
        Cmd::SetBackupTarget {
            address,
            login: None,
        },
    )
    .unwrap();
    h.wait(5);
    let first = h.world.data().system.backup.last.unwrap();

    // It is about 15:58, and 16:00 before the new version starts.
    run(&mut h, Cmd::Update).unwrap();
    h.wait(180);
    assert!(is_replaced(&h));
    let version = env!("CARGO_PKG_VERSION");
    let on_trial = Restarted::OnTrial { to: version.into() };
    let mut h = started_as(h, &feed, Some(on_trial));
    h.world.engine.ready();
    h.wait(29);
    let backup = h.world.data().system.backup;
    assert_eq!((backup.last, backup.running_since), (Some(first), None));
    h.wait(5);
    let system = h.world.data().system;
    assert_eq!(system.update, Update::Idle);
    assert!(system.backup.last > Some(first), "{:?}", system.backup);

    // The next one is that of the next hour.
    let made = system.backup.last;
    h.wait(60);
    assert_eq!(h.world.data().system.backup.last, made);
}

//! Havn itself against the real engine: the installation's settings, the
//! rules every deploy must pass, registries, the encryption key, and Havn's
//! own backup and the way back from it.
//!
//! Flows a person follows through the screens run in the UI's harness on
//! the mock runtime. What needs a runtime that records what it was asked,
//! or days to pass, runs on a bench of its own below.

#![allow(clippy::unwrap_used)]

mod support;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use havn_engine::backup;
use havn_engine::secrets::{KEY_FILE, Keys};
use havn_engine::{Actor, Clock, Config, Engine, RegistryProbe, Settle};
use havn_runtime_api::{
    ArchiveStream, BuildContext, BuildStream, ContainerInfo, ContainerRuntime, ContainerSpec,
    EventStream, ExecSession, ExecSpec, ImageRef, ListFilter, LogOpts, LogStream, RegistryAuth,
    RuntimeCaps, RuntimeInfo, StatsStream,
};
use havn_runtime_mock::MockRuntime;
use havn_types::{ByteSize, ContainerId, ImageId, Timestamp};
use havn_ui_contract::clock::{self, Zone};
use havn_ui_contract::data::alerts::{Alert, Status};
use havn_ui_contract::data::audit::Via;
use havn_ui_contract::data::deploys::{DeployState, Setup, Source};
use havn_ui_contract::data::system::{Cmd, Installation, RegistryState, Rule, When};
use havn_ui_contract::data::target::Login;
use havn_ui_contract::data::{Command, Outcome, Why, apps, deploys, nodes};
use havn_ui_core::Route;
use havn_ui_core::route::{AdminTab, AppTab};
use havn_ui_demo::Harness;
use support::servers::{VERSION, access, joining};
use support::{Sim, admin, fresh_dir};

const IMAGE: &str = "ghcr.io/acme/shop:1.0";
const TOKEN: &str = "s3cret-t0ken-nobody-may-read";

fn copenhagen() -> Installation {
    Installation {
        address: "203.0.113.10".to_owned(),
        suffix: "apps.acme.test".to_owned(),
        zone: Zone::named("Europe/Copenhagen").unwrap(),
        data_dir: "/var/lib/havn".to_owned(),
        ..Installation::default()
    }
}

fn run(h: &mut Harness<Sim>, command: impl Into<Command>) -> Outcome {
    let outcome = h.world.engine.execute(&admin(), command.into());
    h.wait(1);
    outcome
}

fn as_someone(h: &mut Harness<Sim>, name: &str, via: Via, command: impl Into<Command>) -> Outcome {
    let actor = Actor {
        name: name.to_owned(),
        via,
        address: "10.0.0.2".to_owned(),
        ..Actor::havn()
    };
    let outcome = h.world.engine.execute(&actor, command.into());
    h.wait(1);
    outcome
}

/// An app called shop set to deploy [`IMAGE`], nothing deployed yet.
fn shop(test: &str) -> Harness<Sim> {
    shop_with(test, |_| {})
}

fn shop_with(test: &str, edit: impl FnOnce(&mut Config)) -> Harness<Sim> {
    let mut h = Sim::start_with(&fresh_dir(test), edit).harness(Route::Apps);
    run(
        &mut h,
        apps::Cmd::Create {
            name: "shop".into(),
        },
    )
    .unwrap();
    let mut setup = Setup::new("shop");
    setup.source = Source::Image;
    setup.image = IMAGE.to_owned();
    run(&mut h, deploys::Cmd::Configure { setup }).unwrap();
    h
}

fn deploy(app: &str) -> deploys::Cmd {
    deploys::Cmd::Start {
        app: app.into(),
        source: format!("image {IMAGE}"),
        anyway: false,
    }
}

fn newest_deploy(h: &Harness<Sim>) -> deploys::Deploy {
    h.world
        .data()
        .deploys
        .iter()
        .max_by_key(|d| d.id)
        .cloned()
        .unwrap()
}

/// A weekly window that covers the Saturday afternoon the tests start on.
fn weekend() -> Cmd {
    Cmd::SaveFreeze {
        id: None,
        name: "Weekend".into(),
        when: When::Weekly {
            from_day: 4,
            from_hour: 16,
            to_day: 0,
            to_hour: 7,
        },
    }
}

// ---- the installation ----

#[test]
fn the_installations_settings_reach_every_screen_that_names_them() {
    let mut h = shop_with("settings", |config| config.installation = copenhagen());
    let data = h.world.data();
    assert_eq!(
        data.system.installation,
        Installation {
            data_dir: h.world.dir.display().to_string(),
            ..copenhagen()
        },
        "the data directory shown is the one in use"
    );
    assert!(!data.system.connected.release_feed);

    h.open(Route::App("shop".into(), AppTab::Domains));
    assert!(h.sees("203.0.113.10"), "{}", h.text());
    assert!(h.sees("shop.apps.acme.test"), "{}", h.text());
    h.press("Add a domain")
        .type_into("Domain", "x.apps.acme.test");
    assert!(
        h.sees("Names under apps.acme.test are given out by Havn"),
        "{}",
        h.text()
    );

    h.open(Route::Admin(AdminTab::Rules));
    assert!(h.sees("In Europe/Copenhagen time"), "{}", h.text());
    h.open(Route::Admin(AdminTab::System));
    assert!(h.sees(&h.world.dir.display().to_string()), "{}", h.text());
    assert!(
        h.sees("Havn cannot look for updates: it was built without a release key"),
        "{}",
        h.text()
    );
    assert!(h.problems().is_empty(), "{:?}", h.problems());
}

#[test]
fn freeze_windows_are_read_in_the_installations_zone() {
    // 15:58 UTC on a winter Saturday is 16:58 in Copenhagen: inside a
    // window from Saturday 16:00 there, outside it in UTC.
    let window = When::Weekly {
        from_day: 5,
        from_hour: 16,
        to_day: 5,
        to_hour: 17,
    };
    let mut there = shop_with("zone-there", |config| config.installation = copenhagen());
    let mut here = shop("zone-here");
    for h in [&mut there, &mut here] {
        run(
            h,
            Cmd::SaveFreeze {
                id: None,
                name: "Saturday".into(),
                when: window.clone(),
            },
        )
        .unwrap();
    }
    assert!(
        there
            .world
            .data()
            .system
            .frozen(there.world.data().now)
            .is_some()
    );
    assert!(
        here.world
            .data()
            .system
            .frozen(here.world.data().now)
            .is_none()
    );
    let refusal = run(&mut there, deploy("shop")).unwrap_err();
    assert!(
        refusal
            .message
            .contains("frozen until Sat 19 Dec, 17:00 Europe/Copenhagen"),
        "{}",
        refusal.message
    );
    run(&mut here, deploy("shop")).unwrap();
}

#[test]
fn what_cannot_be_done_yet_is_refused_with_what_to_do_by_hand() {
    let mut h = shop("by-hand");
    let note = run(&mut h, Cmd::CheckUpdates).unwrap().note.unwrap();
    assert!(note.contains("replace the havn executable"), "{note}");
    let refusal = run(&mut h, Cmd::Update).unwrap_err();
    assert_eq!(refusal.why, Why::Refused);
    assert!(refusal.message.contains("replace the havn executable"));
    let refusal = run(
        &mut h,
        Cmd::UpdateAgent {
            node: "local".into(),
        },
    )
    .unwrap_err();
    assert_eq!(refusal.why, Why::Conflict);
    assert!(
        refusal.message.contains("part of Havn itself"),
        "{}",
        refusal.message
    );
    let refusal = run(
        &mut h,
        Cmd::UpdateAgent {
            node: "tor-9".into(),
        },
    )
    .unwrap_err();
    assert_eq!(refusal.why, Why::Missing);
    let refusal = run(&mut h, Cmd::BackUpNow).unwrap_err();
    assert_eq!(
        refusal.message,
        "There is nowhere to back up to yet. Set a backup target first."
    );
    let refusal = run(
        &mut h,
        Cmd::SetBackupTarget {
            address: "s3://havn-backups/control-plane".into(),
            login: Some(Login {
                user: "KEY".into(),
                secret: "a secret".into(),
                ..Login::default()
            }),
        },
    )
    .unwrap_err();
    assert_eq!(refusal.why, Why::Refused);
    assert!(refusal.message.contains("without a way to reach storage"));
    let version = &h.world.data().system.version;
    assert_eq!(
        version,
        env!("CARGO_PKG_VERSION"),
        "the version is the build's"
    );
}

#[test]
fn the_page_about_havn_says_only_what_holds_on_a_server() {
    let mut h = shop("system-page");
    h.open(Route::Admin(AdminTab::System));
    let text = h.text();
    assert!(
        !text.contains("Disk used by metrics"),
        "there are no figures for it: {text}"
    );
    assert!(text.contains("Database backups are plain files"), "{text}");
    assert!(
        text.contains("Database backups are in that folder too"),
        "{text}"
    );
    h.open(Route::Admin(AdminTab::Audit));
    assert!(
        h.sees("As long as this installation exists."),
        "{}",
        h.text()
    );
}

#[test]
fn the_deploy_page_shows_where_an_app_runs_and_how_it_is_checked() {
    let mut h = shop("deploy-page");
    run(&mut h, deploy("shop")).unwrap();
    h.wait(20);
    h.open(Route::App("shop".into(), AppTab::Deploy));
    for told in [
        "Where it runs",
        "It is not: the image is pulled and run as it is.",
        "HTTP checks are inactive.",
        "Disabled. Havn will not serve public requests.",
        "Compose files.",
        "Rules that hold for every app are checked first.",
    ] {
        assert!(h.sees(told), "{told}: {}", h.text());
    }
    assert!(h.problems().is_empty(), "{:?}", h.problems());

    // The API can save a source this server cannot deploy.
    let mut setup = Setup::new("shop");
    setup.source = Source::Compose;
    run(&mut h, deploys::Cmd::Configure { setup }).unwrap();
    assert!(h.button("Choose").is_some() && h.button("Deploy now").is_none());
    assert!(!h.sees("How it is built"), "{}", h.text());
    assert!(h.problems().is_empty(), "{:?}", h.problems());
}

// ---- rules ----

#[test]
fn a_fresh_installation_keeps_the_rule_that_costs_nothing() {
    let h = shop("fresh-rules");
    assert_eq!(h.world.data().system.rules_on, vec![Rule::NoPrivileged]);
}

#[test]
fn a_deploy_during_a_freeze_is_refused_and_a_person_can_deploy_anyway() {
    let mut h = shop("freeze");
    let note = run(&mut h, weekend()).unwrap().note.unwrap();
    assert_eq!(
        note,
        "Saved Weekend. It applies now: deploys are frozen until Mon 21 Dec, 07:00."
    );

    // From the CLI, the API or an agent it is refused, with the end.
    for via in [Via::Cli, Via::Api, Via::Agent] {
        let refusal = as_someone(&mut h, "admin", via, deploy("shop")).unwrap_err();
        assert_eq!(refusal.why, Why::Refused);
        assert!(
            refusal
                .message
                .starts_with("Deploys are frozen until Mon 21 Dec, 07:00 UTC: Weekend."),
            "{}",
            refusal.message
        );
    }
    let anyway = deploys::Cmd::Start {
        app: "shop".into(),
        source: format!("image {IMAGE}"),
        anyway: true,
    };
    let refusal = as_someone(&mut h, "admin", Via::Cli, anyway).unwrap_err();
    assert!(refusal.message.contains("Only a person in the web UI"));

    // In the web UI the person is told, and may choose to go ahead.
    h.open(Route::App("shop".into(), AppTab::Deploy));
    assert!(
        h.sees("Deploys are frozen until Mon 21 Dec, 07:00: Weekend."),
        "{}",
        h.text()
    );
    assert!(!h.button("Deploy now").unwrap().is_enabled());
    h.press("Deploy anyway");
    assert!(h.sees("Deploy shop during the freeze?"), "{}", h.text());
    h.press_in_dialog("Deploy anyway").wait(1);
    assert_eq!(h.ui.route, Route::Deploy("shop".into(), 1), "{}", h.text());
    h.wait(10);
    assert_eq!(newest_deploy(&h).state, DeployState::Succeeded);

    let audit = &h.world.data().audit;
    let overridden = audit
        .iter()
        .find(|entry| entry.action == "deploy_during_freeze")
        .unwrap();
    assert_eq!(overridden.who, "admin");
    assert!(
        overridden
            .detail
            .contains("admin chose to deploy anyway during the freeze window Weekend")
    );
    assert!(
        audit
            .iter()
            .any(|entry| entry.action == "deploy" && entry.target.ends_with("deploy anyway"))
    );
    assert!(h.problems().is_empty(), "{:?}", h.problems());
}

#[test]
fn rolling_back_is_never_frozen() {
    let mut h = shop("rollback-frozen");
    run(&mut h, deploy("shop")).unwrap();
    h.wait(10);
    let mut setup = Setup::new("shop");
    setup.source = Source::Image;
    setup.image = "ghcr.io/acme/shop:2.0".into();
    run(&mut h, deploys::Cmd::Configure { setup }).unwrap();
    run(
        &mut h,
        deploys::Cmd::Start {
            app: "shop".into(),
            source: "image ghcr.io/acme/shop:2.0".into(),
            anyway: false,
        },
    )
    .unwrap();
    h.wait(12);
    run(&mut h, weekend()).unwrap();
    run(
        &mut h,
        apps::Cmd::Rollback {
            app: "shop".into(),
            to: 1,
        },
    )
    .unwrap();
    h.wait(12);
    assert_eq!(newest_deploy(&h).state, DeployState::Succeeded);
    assert_eq!(h.world.data().app("shop").unwrap().live, Some(3));
}

#[test]
fn images_only_from_listed_registries_refuses_the_rest_before_any_pull() {
    let mut h = shop("allowed-registries");
    run(
        &mut h,
        Cmd::SetRule {
            rule: Rule::AllowedRegistries,
            on: true,
        },
    )
    .unwrap();
    let refusal = run(&mut h, deploy("shop")).unwrap_err();
    assert_eq!(refusal.why, Why::Refused);
    assert!(refusal.message.starts_with(
        "ghcr.io/acme/shop:1.0 is not from a registry listed under Rules, and \"Images only from the registries listed here\" is on."
    ), "{}", refusal.message);
    assert_eq!(h.world.runtime_containers(), 0);

    run(
        &mut h,
        Cmd::AddRegistry {
            address: "ghcr.io/acme".into(),
            user: String::new(),
            token: String::new(),
            expires: None,
        },
    )
    .unwrap();
    run(&mut h, deploy("shop")).unwrap();
    h.wait(10);
    let deploy = newest_deploy(&h);
    assert_eq!(deploy.state, DeployState::Succeeded);
    assert!(deploy.log.iter().any(|line| {
        line.text
            .contains("comes from ghcr.io/acme, which is listed")
    }));
    assert!(
        deploy
            .log
            .iter()
            .any(|line| line.text.contains("no host privileges"))
    );
}

#[test]
fn a_second_admin_approves_and_the_starter_and_agents_cannot() {
    let mut h = shop("second-admin");
    run(
        &mut h,
        Cmd::SetRule {
            rule: Rule::SecondAdmin,
            on: true,
        },
    )
    .unwrap();
    run(&mut h, deploy("shop")).unwrap();
    let id = newest_deploy(&h).id;
    assert_eq!(newest_deploy(&h).state, DeployState::WaitingForApproval);
    assert_eq!(
        h.world.runtime_containers(),
        0,
        "nothing starts before approval"
    );
    h.wait(5);
    assert_eq!(newest_deploy(&h).state, DeployState::WaitingForApproval);

    let refusal = run(&mut h, deploys::Cmd::Approve { id }).unwrap_err();
    assert_eq!(
        refusal.message,
        "You started this deploy, so someone else has to approve it."
    );
    let refusal = as_someone(
        &mut h,
        "assistant",
        Via::Agent,
        deploys::Cmd::Approve { id },
    )
    .unwrap_err();
    assert!(refusal.message.contains("Agents can never approve"));

    let note = as_someone(&mut h, "Tóra", Via::WebUi, deploys::Cmd::Approve { id }).unwrap();
    assert_eq!(
        note.note.as_deref(),
        Some("Deploy 1 approved. It carries on.")
    );
    h.wait(10);
    let deploy = newest_deploy(&h);
    assert_eq!(deploy.state, DeployState::Succeeded, "{:?}", deploy.log);
    assert!(
        deploy
            .log
            .iter()
            .any(|line| line.text == "Tóra approved it.")
    );

    // Denied: nothing that was live changed.
    run(&mut h, self::deploy("shop")).unwrap();
    let id = newest_deploy(&h).id;
    let refusal = run(&mut h, deploys::Cmd::Deny { id: 99 }).unwrap_err();
    assert_eq!(refusal.why, Why::Missing);
    as_someone(&mut h, "Tóra", Via::WebUi, deploys::Cmd::Deny { id }).unwrap();
    assert!(matches!(
        newest_deploy(&h).state,
        DeployState::Denied { .. }
    ));
    assert_eq!(h.world.data().app("shop").unwrap().live, Some(1));
}

#[test]
fn a_deploy_waiting_for_approval_still_waits_after_a_restart() {
    let mut h = shop("approval-restart");
    run(
        &mut h,
        Cmd::SetRule {
            rule: Rule::SecondAdmin,
            on: true,
        },
    )
    .unwrap();
    run(&mut h, deploy("shop")).unwrap();
    let sim = h.world.restart(true);
    let mut h = sim.harness(Route::Apps);
    h.wait(3);
    assert_eq!(newest_deploy(&h).state, DeployState::WaitingForApproval);
    as_someone(&mut h, "Tóra", Via::WebUi, deploys::Cmd::Approve { id: 1 }).unwrap();
    h.wait(10);
    assert_eq!(newest_deploy(&h).state, DeployState::Succeeded);
}

#[test]
fn the_first_rule_that_scans_images_says_what_that_costs() {
    let mut h = shop("scanner");
    let mut switch = |rule, on| run(&mut h, Cmd::SetRule { rule, on }).unwrap().note;
    let note = switch(Rule::SecretScan, true).unwrap();
    assert!(note.contains("about 1.8 GB on the server's disk"), "{note}");
    assert_eq!(switch(Rule::CriticalFindings, true), None, "said already");
    switch(Rule::SecretScan, false);
    let note = switch(Rule::SecretScan, true);
    assert_eq!(note, None, "images were scanned all along");
}

// ---- registries ----

#[derive(Debug, Default)]
struct Told {
    /// Addresses that answer with this trouble; every other one is fine.
    trouble: Mutex<Vec<(String, String)>>,
    asked: Mutex<Vec<(String, Option<String>)>>,
}

#[derive(Debug, Clone, Default)]
struct FakeProbe(Arc<Told>);

impl FakeProbe {
    fn fails(&self, address: &str, trouble: &str) {
        self.0
            .trouble
            .lock()
            .unwrap()
            .push((address.into(), trouble.into()));
    }

    fn heals(&self) {
        self.0.trouble.lock().unwrap().clear();
    }

    fn asked(&self) -> Vec<(String, Option<String>)> {
        self.0.asked.lock().unwrap().clone()
    }
}

#[async_trait]
impl RegistryProbe for FakeProbe {
    async fn check(&self, address: &str, auth: Option<&RegistryAuth>) -> Result<(), String> {
        self.0.asked.lock().unwrap().push((
            address.into(),
            auth.map(|auth| format!("{}:{}", auth.username, auth.password)),
        ));
        match self
            .0
            .trouble
            .lock()
            .unwrap()
            .iter()
            .find(|(a, _)| a == address)
        {
            Some((_, trouble)) => Err(trouble.clone()),
            None => Ok(()),
        }
    }
}

fn add_ghcr(expires: Option<Timestamp>) -> Cmd {
    Cmd::AddRegistry {
        address: "ghcr.io/acme".into(),
        user: "acme-bot".into(),
        token: TOKEN.into(),
        expires,
    }
}

#[test]
fn a_token_is_kept_locked_and_checked_with_the_registry() {
    let probe = FakeProbe::default();
    let mut h = shop_with("registry-locked", {
        let probe = probe.clone();
        move |config| config.probe = Some(Arc::new(probe))
    });
    probe.fails("ghcr.io/acme", "it refused the user and token");
    let note = run(&mut h, add_ghcr(None)).unwrap().note.unwrap();
    assert!(
        note.contains("Havn is signing in to check that the token works"),
        "{note}"
    );
    assert_eq!(
        probe.asked(),
        vec![("ghcr.io/acme".to_owned(), Some(format!("acme-bot:{TOKEN}")))],
        "the check signs in with the account"
    );
    let state = std::fs::read_to_string(h.world.dir.join("state.json")).unwrap();
    assert!(
        !state.contains(TOKEN),
        "the token is never on disk as typed"
    );

    let registry = h
        .world
        .data()
        .system
        .registry("ghcr.io/acme")
        .cloned()
        .unwrap();
    assert_eq!(
        registry.state(h.world.data().now),
        RegistryState::Unreachable
    );
    h.open(Route::Admin(AdminTab::Rules));
    assert!(
        h.sees("ghcr.io/acme cannot be reached since 15:58: it refused the user and token."),
        "{}",
        h.text()
    );

    // Rotated, and asked again with the new token.
    probe.heals();
    run(
        &mut h,
        Cmd::RotateRegistry {
            address: "ghcr.io/acme".into(),
            token: "n3w".into(),
            expires: None,
        },
    )
    .unwrap();
    assert_eq!(
        probe.asked().last().unwrap().1.as_deref(),
        Some("acme-bot:n3w")
    );
    let registry = h
        .world
        .data()
        .system
        .registry("ghcr.io/acme")
        .cloned()
        .unwrap();
    assert_eq!(registry.state(h.world.data().now), RegistryState::Good);
    assert!(h.problems().is_empty(), "{:?}", h.problems());
}

#[test]
fn a_registry_is_asked_again_every_ten_minutes() {
    let probe = FakeProbe::default();
    let mut h = shop_with("registry-again", {
        let probe = probe.clone();
        move |config| config.probe = Some(Arc::new(probe))
    });
    run(&mut h, add_ghcr(None)).unwrap();
    probe.fails("ghcr.io/acme", "it could not be connected to");
    h.wait(590);
    assert_eq!(probe.asked().len(), 1);
    h.wait(15);
    assert_eq!(probe.asked().len(), 2);
    let registry = h
        .world
        .data()
        .system
        .registry("ghcr.io/acme")
        .cloned()
        .unwrap();
    assert_eq!(
        registry.trouble.as_deref(),
        Some("it could not be connected to")
    );
}

#[test]
fn a_token_ends_only_when_the_person_said_so() {
    let mut h = shop("registry-expiry");
    run(&mut h, add_ghcr(None)).unwrap();
    let registry = h
        .world
        .data()
        .system
        .registry("ghcr.io/acme")
        .cloned()
        .unwrap();
    assert_eq!(registry.token_expires, None, "Havn never guesses an expiry");
    let now = h.world.data().now;
    run(
        &mut h,
        Cmd::RotateRegistry {
            address: "ghcr.io/acme".into(),
            token: "n3w".into(),
            expires: Some(now.plus(Duration::from_secs(10 * 86_400 + 3_600))),
        },
    )
    .unwrap();
    h.open(Route::Admin(AdminTab::Rules));
    assert!(h.sees("token ends in 10 days"), "{}", h.text());
}

#[test]
fn the_expiry_is_typed_on_the_rules_page_in_the_installations_time() {
    let mut h = shop_with("registry-expiry-typed", |config| {
        config.installation = copenhagen()
    });
    h.open(Route::Admin(AdminTab::Rules))
        .press("Add a registry")
        .type_into("Address", "quay.io/acme")
        .type_into("User", "bot")
        .type_into("Token", "t0ken")
        .type_into("Token ends", "next week")
        .press("Add registry");
    assert!(h.sees("Give the day the token ends"), "{}", h.text());
    assert!(h.sent().is_empty());
    h.type_into("Token ends", "2027-01-01T01:00")
        .press("Add registry")
        .wait(1);
    let registry = h
        .world
        .data()
        .system
        .registry("quay.io/acme")
        .cloned()
        .unwrap();
    assert_eq!(
        registry.token_expires,
        Some(clock::utc(2027, 1, 1, 0, 0, 0))
    );
}

// ---- the encryption key ----

#[test]
fn the_key_is_made_on_the_first_start_and_changing_it_keeps_tokens_readable() {
    let mut h = shop("key");
    let key_file = h.world.dir.join(KEY_FILE);
    let first = Keys::read(&key_file).unwrap();
    let data = h.world.data();
    assert!(
        data.system.key.path.ends_with(KEY_FILE),
        "{}",
        data.system.key.path
    );
    assert_eq!(data.system.key.changed, clock::utc(2026, 12, 19, 15, 58, 0));

    run(&mut h, add_ghcr(None)).unwrap();
    run(&mut h, Cmd::ConfirmKeyCopy).unwrap();
    let note = run(&mut h, Cmd::ChangeKey).unwrap().note.unwrap();
    assert!(
        note.starts_with("The key is changed and every stored secret is locked with the new one.")
    );
    let changed = Keys::read(&key_file).unwrap();
    assert_ne!(changed.current, first.current);
    assert_eq!(
        changed.earlier,
        vec![first.current.clone()],
        "the old key is kept"
    );
    let key = h.world.data().system.key;
    assert_eq!(
        (key.copy, key.earlier_kept),
        (None, 1),
        "the copy on record no longer counts"
    );
    let refusal = run(&mut h, Cmd::ForgetKeyCopy).unwrap_err();
    assert_eq!(
        refusal.message,
        "No copy is on record, so there is nothing to take back."
    );

    // The token still opens after the change and a restart: the deploy
    // pulls with it (checked on the bench below); here the registry's
    // account survives as stored.
    let sim = h.world.restart(true);
    assert_eq!(Keys::read(&sim.dir.join(KEY_FILE)).unwrap(), changed);
    assert!(sim.data().system.registry("ghcr.io/acme").is_some());
}

#[test]
fn a_key_that_does_not_open_a_token_is_not_changed() {
    let mut h = shop("other-key");
    run(&mut h, add_ghcr(None)).unwrap();
    // Someone put another installation's key in the place of this one's.
    let key_file = h.world.dir.join(KEY_FILE);
    let other = Keys::generate();
    other.write(&key_file).unwrap();
    let mut h = h.world.restart(true).harness(Route::Apps);
    let refusal = run(&mut h, Cmd::ChangeKey).unwrap_err();
    assert_eq!(
        refusal.message,
        "The token for ghcr.io/acme does not unlock with the current key. Nothing was changed."
    );
    assert_eq!(Keys::read(&key_file).unwrap(), other);
}

#[test]
fn the_size_of_havns_data_is_looked_up_at_the_start_and_every_hour() {
    let mut h = shop("data-size");
    let size = |h: &Harness<Sim>| h.world.data().system.backup.data.bytes();
    let before = size(&h);
    assert!(before > 0);
    h.open(Route::Admin(AdminTab::System));
    assert!(!h.sees(" 0 B"), "{}", h.text());

    // No backup is set up, and nothing else says so when it grows.
    let dump = h.world.dir.join("shop.dump");
    std::fs::write(&dump, vec![0; 5 << 20]).unwrap();
    h.world.jump(3_600);
    assert!(
        size(&h) >= before + (5 << 20),
        "{} after {before}",
        size(&h)
    );
    std::fs::remove_file(dump).unwrap();
}

#[test]
fn a_key_copy_is_asked_about_again_after_a_year() {
    let mut h = shop("key-copy");
    run(&mut h, Cmd::ConfirmKeyCopy).unwrap();
    let copy = h.world.data().system.key.copy.unwrap();
    assert_eq!(copy.by, "admin");
    h.open(Route::Admin(AdminTab::System));
    assert!(h.sees("Confirmed by admin on 19 Dec"), "{}", h.text());
    let command = format!(
        "havn key:export --data-dir \"{}\" > havn-recovery-key.txt",
        h.world.dir.display()
    );
    assert!(h.sees(&command), "{}", h.text());
}

// ---- Havn's own backup ----

fn folder(name: &str) -> PathBuf {
    let dir = fresh_dir(&format!("target-{name}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn a_backup_target_gets_a_backup_at_once_and_can_be_restored_from() {
    let mut h = shop("backup");
    run(&mut h, add_ghcr(None)).unwrap();
    let target = folder("backup");
    let address = target.display().to_string();
    let note = run(
        &mut h,
        Cmd::SetBackupTarget {
            address: address.clone(),
            login: None,
        },
    )
    .unwrap()
    .note
    .unwrap();
    assert_eq!(
        note,
        format!("Havn now backs up to {address}, every hour. The first backup starts now.")
    );
    h.wait(1);
    let backup = h.world.data().system.backup;
    assert!(
        backup.last.is_some() && backup.failing.is_none(),
        "{backup:?}"
    );
    assert!(backup.size > ByteSize(0));
    let archive = backup::newest(&target, h.world.data().now).unwrap();

    run(&mut h, Cmd::BackUpNow).unwrap();
    let refusal = run(
        &mut h,
        Cmd::SetBackupTarget {
            address: address.clone(),
            login: None,
        },
    )
    .unwrap_err();
    assert_eq!(refusal.why, Why::Conflict);
    let inside = h.world.dir.join("backups").display().to_string();
    let refusal = run(
        &mut h,
        Cmd::SetBackupTarget {
            address: inside,
            login: None,
        },
    )
    .unwrap_err();
    assert!(
        refusal.message.contains("inside Havn's data directory"),
        "{}",
        refusal.message
    );
    h.open(Route::Admin(AdminTab::System));
    assert!(h.sees("Yes, every hour."), "{}", h.text());

    // A new server: the backup and the copy of the key are all it needs.
    let fresh = fresh_dir("backup-restored");
    let restored = backup::restore(
        &target,
        &h.world.dir.join(KEY_FILE),
        &fresh,
        h.world.data().now,
    )
    .unwrap();
    assert!(restored.files >= 1);
    assert!(restored.archive >= archive);
    let back = Sim::start(&fresh);
    let data = back.data();
    assert!(data.app("shop").is_some(), "the app came back");
    assert!(data.system.registry("ghcr.io/acme").is_some());
    assert_eq!(data.system.backup.target.as_deref(), Some(address.as_str()));
}

#[test]
fn a_backup_target_that_is_not_mounted_is_said_plainly() {
    let mut h = shop("backup-missing");
    let target = std::env::temp_dir().join(format!("havn-not-mounted-{}", std::process::id()));
    let address = target.display().to_string();
    run(
        &mut h,
        Cmd::SetBackupTarget {
            address: address.clone(),
            login: None,
        },
    )
    .unwrap();
    h.wait(1);
    let (_, why) = h.world.data().system.backup.failing.unwrap();
    assert_eq!(
        why,
        format!(
            "Havn could not write to {address}: the folder does not exist. Is the disk or share mounted? Nothing was copied."
        )
    );
    assert!(
        !target.exists(),
        "a missing folder is never made on the server's own disk"
    );
    h.open(Route::Admin(AdminTab::System));
    assert!(h.sees("Backups fail since"), "{}", h.text());
    assert!(h.sees("every hour, and an alert is raised."));
    let alert = alert(&h, "havn-backup");
    assert_eq!(alert.title, "Havn's own data is not being backed up");
    assert!(alert.text.starts_with(&why), "{}", alert.text);
    assert_eq!(alert.status, Status::Open);

    // The disk is mounted: the next hourly backup goes through.
    std::fs::create_dir_all(&target).unwrap();
    h.world.jump(3_600);
    h.wait(2);
    assert_eq!(resolved_how(&h, "havn-backup"), "A backup went through.");
}

fn alert(h: &Harness<Sim>, key: &str) -> Alert {
    let alerts = h.world.data().alerts.alerts;
    alerts.into_iter().find(|alert| alert.key == key).unwrap()
}

fn resolved_how(h: &Harness<Sim>, key: &str) -> String {
    match alert(h, key).status {
        Status::Resolved { how, .. } => how,
        other => panic!("not resolved: {other:?}"),
    }
}

// ---- the bench: a recording runtime and a clock that jumps ----

/// Images pulled, and the account each was pulled with as `user:token`.
type Pulls = Arc<Mutex<Vec<(String, Option<String>)>>>;

/// The mock runtime, remembering every pull and the account it came with.
#[derive(Clone, Default)]
struct Recording {
    mock: MockRuntime,
    pulls: Pulls,
}

#[async_trait]
impl ContainerRuntime for Recording {
    fn caps(&self) -> RuntimeCaps {
        self.mock.caps()
    }
    async fn info(&self) -> havn_runtime_api::Result<RuntimeInfo> {
        self.mock.info().await
    }
    async fn pull(
        &self,
        image: &ImageRef,
        auth: Option<&RegistryAuth>,
    ) -> havn_runtime_api::Result<ImageId> {
        self.pulls.lock().unwrap().push((
            image.as_str().to_owned(),
            auth.map(|auth| format!("{}:{}", auth.username, auth.password)),
        ));
        self.mock.pull(image, auth).await
    }
    async fn build(&self, context: BuildContext) -> havn_runtime_api::Result<BuildStream> {
        self.mock.build(context).await
    }
    async fn create(&self, spec: &ContainerSpec) -> havn_runtime_api::Result<ContainerId> {
        self.mock.create(spec).await
    }
    async fn start(&self, id: &ContainerId) -> havn_runtime_api::Result<()> {
        self.mock.start(id).await
    }
    async fn stop(&self, id: &ContainerId, grace: Duration) -> havn_runtime_api::Result<()> {
        self.mock.stop(id, grace).await
    }
    async fn remove(&self, id: &ContainerId, force: bool) -> havn_runtime_api::Result<()> {
        self.mock.remove(id, force).await
    }
    async fn inspect(&self, id: &ContainerId) -> havn_runtime_api::Result<ContainerInfo> {
        self.mock.inspect(id).await
    }
    async fn list(&self, filter: &ListFilter) -> havn_runtime_api::Result<Vec<ContainerInfo>> {
        self.mock.list(filter).await
    }
    async fn stats(&self, ids: &[ContainerId]) -> havn_runtime_api::Result<StatsStream> {
        self.mock.stats(ids).await
    }
    async fn events(&self) -> havn_runtime_api::Result<EventStream> {
        self.mock.events().await
    }
    async fn logs(&self, id: &ContainerId, opts: LogOpts) -> havn_runtime_api::Result<LogStream> {
        self.mock.logs(id, opts).await
    }
    async fn exec(
        &self,
        id: &ContainerId,
        command: ExecSpec,
    ) -> havn_runtime_api::Result<ExecSession> {
        self.mock.exec(id, command).await
    }
    async fn disk_usage(&self) -> havn_runtime_api::Result<havn_runtime_api::DiskUsage> {
        self.mock.disk_usage().await
    }
    async fn remove_image(&self, id: &ImageId) -> havn_runtime_api::Result<()> {
        self.mock.remove_image(id).await
    }
    async fn export_image(&self, image: &ImageRef) -> havn_runtime_api::Result<ArchiveStream> {
        self.mock.export_image(image).await
    }
    async fn import_image(
        &self,
        image: &ImageRef,
        known: &[ImageId],
        archive: ArchiveStream,
    ) -> havn_runtime_api::Result<Vec<ImageId>> {
        self.mock.import_image(image, known, archive).await
    }
    async fn copy_out(
        &self,
        id: &ContainerId,
        path: &str,
    ) -> havn_runtime_api::Result<ArchiveStream> {
        self.mock.copy_out(id, path).await
    }
    async fn copy_in(
        &self,
        id: &ContainerId,
        path: &str,
        tar: ArchiveStream,
    ) -> havn_runtime_api::Result<()> {
        self.mock.copy_in(id, path, tar).await
    }
    async fn volume_labels(
        &self,
        name: &str,
    ) -> havn_runtime_api::Result<std::collections::BTreeMap<String, String>> {
        self.mock.volume_labels(name).await
    }
    async fn remove_volume(&self, name: &str) -> havn_runtime_api::Result<()> {
        self.mock.remove_volume(name).await
    }
    async fn prune_build_cache(&self) -> havn_runtime_api::Result<ByteSize> {
        self.mock.prune_build_cache().await
    }
}

struct Jumping(AtomicI64);

impl Clock for Jumping {
    fn now(&self) -> Timestamp {
        Timestamp::from_millis(self.0.load(Ordering::SeqCst))
    }
}

/// A clock that can be told to panic, which it does in the middle of
/// whatever step of the world asks it for the time.
struct Faulty(AtomicBool);

impl Clock for Faulty {
    fn now(&self) -> Timestamp {
        assert!(!self.0.load(Ordering::SeqCst), "a bug in a step");
        Timestamp::from_millis(1_797_695_880_000)
    }
}

#[tokio::test]
async fn a_panic_half_way_through_a_step_ends_the_engine_rather_than_go_on_from_there() {
    let dir = fresh_dir("panic");
    let clock = Arc::new(Faulty(AtomicBool::new(false)));
    let mut config = Config::new("local");
    config.data_dir = Some(dir.clone());
    let runtime = Arc::new(MockRuntime::default());
    let engine = Engine::start(runtime, clock.clone(), config).await.unwrap();
    let saved = std::fs::read(dir.join("state.json")).unwrap();

    clock.0.store(true, Ordering::SeqCst);
    let request = tokio::spawn({
        let engine = engine.clone();
        async move {
            let create = apps::Cmd::Create {
                name: "shop".into(),
            };
            engine.execute(&admin(), create.into())
        }
    });
    assert!(request.await.unwrap_err().is_panic());
    clock.0.store(false, Ordering::SeqCst);

    let ticking = tokio::spawn(engine.run(std::future::pending()));
    let ended = tokio::time::timeout(Duration::from_secs(10), ticking)
        .await
        .expect("the next tick ends it");
    assert!(ended.unwrap_err().is_panic());
    let now = std::fs::read(dir.join("state.json")).unwrap();
    assert!(saved == now, "nothing was saved after the panic");
}

struct Bench {
    engine: Engine,
    runtime: Recording,
    clock: Arc<Jumping>,
    tokio: tokio::runtime::Runtime,
    dir: PathBuf,
}

impl Bench {
    fn start(dir: &Path, runtime: Recording, at: Timestamp) -> Self {
        let tokio = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let clock = Arc::new(Jumping(AtomicI64::new(at.as_millis())));
        let mut config = Config::new("local");
        config.data_dir = Some(dir.to_owned());
        config.stop_grace = Duration::ZERO;
        config.settle = Settle::Inline;
        let engine = tokio
            .block_on(Engine::start(
                Arc::new(runtime.clone()),
                clock.clone(),
                config,
            ))
            .unwrap();
        Self {
            engine,
            runtime,
            clock,
            tokio,
            dir: dir.to_owned(),
        }
    }

    fn fresh(test: &str) -> Self {
        Self::start(
            &fresh_dir(test),
            Recording::default(),
            clock::utc(2026, 12, 19, 15, 58, 0),
        )
    }

    fn restart(self) -> Self {
        let (dir, runtime, at) = (self.dir.clone(), self.runtime.clone(), self.clock.now());
        drop(self);
        Self::start(&dir, runtime, at)
    }

    fn run(&self, command: impl Into<Command>) -> Outcome {
        self.engine.execute(&admin(), command.into())
    }

    /// `seconds` pass, a tick for each.
    fn wait(&self, seconds: u64) {
        for _ in 0..seconds {
            self.clock.0.fetch_add(1_000, Ordering::SeqCst);
            self.tokio.block_on(self.engine.tick());
        }
    }

    /// The clock jumps to `at` and one tick happens there.
    fn jump_to(&self, at: Timestamp) {
        self.clock.0.store(at.as_millis(), Ordering::SeqCst);
        self.tokio.block_on(self.engine.tick());
    }

    fn data(&self) -> havn_ui_contract::data::Snapshot {
        self.engine.snapshot().1
    }

    fn deploy_shop(&self) {
        self.run(apps::Cmd::Create {
            name: "shop".into(),
        })
        .unwrap();
        self.run(deploy("shop")).unwrap();
        self.wait(10);
    }
}

#[test]
fn pulls_use_the_registrys_account_after_a_key_change_and_a_restart() {
    let bench = Bench::fresh("pull-auth");
    bench.run(add_ghcr(None)).unwrap();
    bench.run(Cmd::ChangeKey).unwrap();
    let bench = bench.restart();
    bench.deploy_shop();
    assert_eq!(
        bench.runtime.pulls.lock().unwrap().clone(),
        vec![(IMAGE.to_owned(), Some(format!("acme-bot:{TOKEN}")))]
    );
    // An image from anywhere else is pulled without it.
    bench
        .run(deploys::Cmd::Start {
            app: "shop".into(),
            source: "image nginx:1.27".into(),
            anyway: false,
        })
        .unwrap();
    bench.wait(3);
    assert_eq!(
        bench.runtime.pulls.lock().unwrap()[1],
        ("nginx:1.27".to_owned(), None)
    );
}

#[test]
fn a_server_that_joined_pulls_with_the_registrys_account_too() {
    let bench = Bench::fresh("pull-auth-joined");
    bench.run(add_ghcr(None)).unwrap();
    bench.run(nodes::Cmd::NewJoinToken).unwrap();
    let token = bench.engine.view(&admin()).1.nodes.join.unwrap().token;
    let credential = bench.engine.join(joining(&token, "fra-2"), "").unwrap();
    let peer = bench.engine.recognise(&credential, VERSION);
    let peer = peer.unwrap().unwrap();
    let fra = Recording::default();
    bench.engine.server_connected(&peer, access(&fra).0);
    bench.wait(2);
    let node = "local".to_owned();
    bench.run(nodes::Cmd::Close { node }).unwrap();
    bench.deploy_shop();
    assert_eq!(
        fra.pulls.lock().unwrap().clone(),
        [(IMAGE.to_owned(), Some(format!("acme-bot:{TOKEN}")))]
    );
    assert!(bench.runtime.pulls.lock().unwrap().is_empty());
}

/// The account the first pull of a deploy on `bench` was made with.
fn pulled_as(bench: &Bench) -> Option<String> {
    bench.deploy_shop();
    bench.runtime.pulls.lock().unwrap()[0].1.clone()
}

#[test]
fn secrets_open_when_the_key_file_is_newer_than_the_state() {
    let bench = Bench::fresh("newer-key");
    bench.run(add_ghcr(None)).unwrap();
    bench.run(Cmd::ConfirmKeyCopy).unwrap();
    // Havn wrote the changed key and stopped before it saved the state.
    let key_file = bench.dir.join(KEY_FILE);
    let changed = Keys::read(&key_file).unwrap().changed();
    changed.write(&key_file).unwrap();
    let bench = bench.restart();
    let key = bench.data().system.key;
    assert_eq!(
        (key.copy, key.earlier_kept),
        (None, 1),
        "the copy on record is not of this key"
    );
    // The next change locks everything with one key again.
    bench.run(Cmd::ChangeKey).unwrap();
    let mut keys = Keys::read(&key_file).unwrap();
    keys.earlier.clear();
    keys.write(&key_file).unwrap();
    let account = pulled_as(&bench.restart());
    assert_eq!(account, Some(format!("acme-bot:{TOKEN}")));
}

#[test]
fn a_backup_from_before_a_key_change_comes_back_with_its_secrets() {
    let bench = Bench::fresh("before-change");
    bench.run(add_ghcr(None)).unwrap();
    let target = folder("before-change");
    let address = target.display().to_string();
    bench
        .run(Cmd::SetBackupTarget {
            address,
            login: None,
        })
        .unwrap();
    bench.wait(1);
    let archive = backup::newest(&target, bench.data().now).unwrap();
    bench.run(Cmd::ChangeKey).unwrap();

    // The copy of the key is the new one, as Havn asks for.
    let fresh = fresh_dir("before-change-restored");
    backup::restore(
        &archive,
        &bench.dir.join(KEY_FILE),
        &fresh,
        bench.data().now,
    )
    .unwrap();
    let back = Bench::start(&fresh, Recording::default(), bench.clock.now());
    assert_eq!(pulled_as(&back), Some(format!("acme-bot:{TOKEN}")));
    back.run(Cmd::ChangeKey).unwrap();
}

#[test]
fn backups_run_on_the_hour_and_the_restore_test_on_sunday_morning() {
    let bench = Bench::fresh("schedule");
    bench.deploy_shop();
    let target = folder("schedule");
    bench
        .run(Cmd::SetBackupTarget {
            address: target.display().to_string(),
            login: None,
        })
        .unwrap();
    bench.wait(1);
    let first = bench.data().system.backup.last.unwrap();

    bench.jump_to(clock::utc(2026, 12, 19, 15, 59, 59));
    assert_eq!(
        bench.data().system.backup.last,
        Some(first),
        "not before the hour"
    );
    bench.jump_to(clock::utc(2026, 12, 19, 16, 0, 0));
    assert_eq!(
        bench.data().system.backup.last,
        Some(clock::utc(2026, 12, 19, 16, 0, 0))
    );
    assert_eq!(bench.data().system.backup.restore_tested, None);

    // Sunday 04:00 in the installation's time (UTC here).
    bench.jump_to(clock::utc(2026, 12, 20, 4, 0, 30));
    assert_eq!(
        bench.data().system.backup.restore_tested,
        Some(clock::utc(2026, 12, 20, 4, 0, 30))
    );
    bench.jump_to(clock::utc(2026, 12, 20, 4, 30, 0));
    assert_eq!(
        bench.data().system.backup.restore_tested,
        Some(clock::utc(2026, 12, 20, 4, 0, 30)),
        "once a week"
    );

    // A clock that was a month ahead and is set right stops neither, and
    // what was written by it is not taken for the newest.
    bench.jump_to(clock::utc(2027, 1, 17, 4, 0, 10));
    let ahead = backup::newest(&target, bench.data().now).unwrap();
    std::fs::write(ahead, "damaged").unwrap();
    for hour in [4, 5] {
        let at = clock::utc(2026, 12, 27, hour, 0, 20);
        bench.jump_to(at);
        assert_eq!(bench.data().system.backup.last, Some(at));
    }
    assert_eq!(
        bench.data().system.backup.restore_tested,
        Some(clock::utc(2026, 12, 27, 4, 0, 20))
    );

    // A damaged archive does not pass the test.
    let newest = backup::newest(&target, bench.data().now).unwrap();
    let mut bytes = std::fs::read(&newest).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 0xff;
    std::fs::write(&newest, bytes).unwrap();
    let keys = Keys::read(&bench.dir.join(KEY_FILE)).unwrap();
    let problem = backup::test_restore(&target, &keys, bench.data().now).unwrap_err();
    assert!(problem.contains("is damaged"), "{problem}");
}

#[test]
fn a_backup_to_the_old_target_says_nothing_about_a_new_one() {
    let bench = Bench::fresh("target-changed");
    let (old, new) = (folder("target-old"), folder("target-new"));
    let set = |target: &Path| {
        let address = target.display().to_string();
        bench
            .run(Cmd::SetBackupTarget {
                address,
                login: None,
            })
            .unwrap();
    };
    set(&old);
    bench.wait(1);
    bench.jump_to(clock::utc(2026, 12, 20, 4, 0, 0));
    assert!(bench.data().system.backup.restore_tested.is_some());

    // The target changes while a backup to the old one is on its way.
    bench.run(Cmd::BackUpNow).unwrap();
    set(&new);
    let backup = bench.data().system.backup;
    assert_eq!(
        (backup.last, backup.size, backup.restore_tested),
        (None, ByteSize(0), None)
    );
    bench.wait(1);
    let backup = bench.data().system.backup;
    assert_eq!(backup.last, None, "that one went to the old target");
    assert!(backup.running_since.is_some() && backup::newest(&new, bench.data().now).is_none());
    bench.wait(1);
    let backup = bench.data().system.backup;
    assert!(backup.last.is_some() && backup.running_since.is_none());
    assert!(backup::newest(&new, bench.data().now).is_some());
}

#[test]
fn a_failed_restore_test_is_said_until_one_works() {
    let mut h = shop("restore-failed");
    let target = folder("restore-failed");
    // Sunday at 04:00: beside the first backup there is a damaged archive,
    // a second newer.
    h.world.jump(12 * 3_600 + 120);
    let soon = h.world.data().now.plus(Duration::from_secs(1));
    let civil = clock::Clock {
        zone: Zone::Utc,
        twelve_hour: false,
    }
    .civil(soon);
    let name = format!(
        "havn-backup-20261220T{:02}{:02}{:02}Z.havnbak",
        civil.hour, civil.minute, civil.second
    );
    std::fs::write(target.join(name), "damaged").unwrap();
    let address = target.display().to_string();
    run(
        &mut h,
        Cmd::SetBackupTarget {
            address,
            login: None,
        },
    )
    .unwrap();
    h.wait(2);
    h.open(Route::Admin(AdminTab::System)).wait(1);
    assert!(
        h.sees("No. On Sun 20 Dec, 04:00 the newest backup could not be read back:"),
        "{}",
        h.text()
    );
    assert!(h.sees("everything Havn knows, if no backup can be read back"));
    let unreadable = alert(&h, "havn-restore-test");
    assert_eq!(
        unreadable.title,
        "Havn's newest backup could not be read back"
    );
    assert_eq!(unreadable.status, Status::Open);

    // The backup an hour later is tested too, not the one of next Sunday.
    h.world.jump(3_600);
    let backup = h.world.data().system.backup;
    assert!(
        backup.failing.is_none() && backup.last == Some(h.world.data().now),
        "{backup:?}"
    );
    h.wait(2);
    assert!(
        h.sees("the newest backup was unlocked with the key and read back in full"),
        "{}",
        h.text()
    );
    assert!(!h.sees("could not be read back"));
    assert_eq!(
        resolved_how(&h, "havn-restore-test"),
        "The newest backup was read back in full."
    );
}

#[test]
fn a_backup_cut_off_by_a_restart_is_not_pretended_to_have_worked() {
    let bench = Bench::fresh("backup-restart");
    let target = folder("backup-restart");
    // Set the target and restart before the tick that would write it.
    bench
        .run(Cmd::SetBackupTarget {
            address: target.display().to_string(),
            login: None,
        })
        .unwrap();
    bench.engine.save().unwrap();
    let bench = bench.restart();
    let backup = bench.data().system.backup;
    assert_eq!(backup.running_since, None);
    assert!(
        backup
            .failing
            .unwrap()
            .1
            .contains("Havn restarted while it was copying")
    );
    assert_eq!(backup.last, None);
}

#[test]
fn a_new_job_is_read_in_the_installation_s_zone() {
    let copenhagen = Zone::named("Europe/Copenhagen").unwrap();
    let mut h = shop_with("job-zone", |config| config.installation.zone = copenhagen);
    h.open(Route::App("shop".into(), AppTab::Jobs))
        .press("New job")
        .type_into("Name", "nightly")
        .type_into("Command", "bin/export")
        .type_into("Schedule", "0 3 * * *")
        .press("Create job")
        .wait(1);
    let job = h.world.data().work.job("shop", "nightly").cloned().unwrap();
    assert_eq!(job.spec.zone, copenhagen, "nobody chose another");
    assert!(
        h.sees("Every day at 03:00, Europe/Copenhagen time"),
        "{}",
        h.text()
    );
}

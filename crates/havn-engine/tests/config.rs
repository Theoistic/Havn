//! An app's settings against the real engine on the mock runtime: the
//! flows of `ui/demo/tests/config.rs` that the engine makes real, down to
//! the environment and the limits the runtime's containers are created
//! with, and the state file the secrets are kept in.

#![allow(clippy::unwrap_used)]

mod support;

use std::collections::BTreeMap;
use std::sync::Arc;

use havn_engine::Actor;
use havn_runtime_api::{ContainerRuntime, ContainerSpec, ListFilter};
use havn_ui_contract::data::apps::ProcessChange;
use havn_ui_contract::data::audit::Via;
use havn_ui_contract::data::config::{
    Access, AppConfig, Cert, Change, Cmd, Domain, DomainState, Health, Variable,
};
use havn_ui_contract::data::deploys::DeployState;
use havn_ui_contract::data::{Command, Outcome, Refusal, Why, apps, deploys, system};
use havn_ui_core::Route;
use havn_ui_core::route::{AdminTab, AppTab};
use havn_ui_demo::Harness;
use support::tls::{Answer, FakeAuthority, FakeDns, Pem, certificate};
use support::{Sim, admin, fresh_dir};

const V1: &str = "ghcr.io/acme/shop:1.0";
const V2: &str = "ghcr.io/acme/shop:2.0";

// ---- the setting ----

fn fresh(test: &str) -> Harness<Sim> {
    Sim::start(&fresh_dir(test)).harness(Route::Apps)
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

/// shop with v1 live, on its variables page.
fn shop_live(test: &str) -> Harness<Sim> {
    let mut h = fresh(test);
    create(&mut h, "shop");
    deploy(&mut h, "shop", V1);
    h.wait(10);
    assert_eq!(live(&h), Some(1), "{}", h.text());
    h.open(Route::App("shop".into(), AppTab::Variables));
    h
}

fn live(h: &Harness<Sim>) -> Option<u32> {
    h.world.data().app("shop").and_then(|app| app.live)
}

fn config(h: &Harness<Sim>) -> AppConfig {
    h.world.data().config.get("shop")
}

fn variable(h: &Harness<Sim>, name: &str) -> Option<Variable> {
    config(h).variable(name).cloned()
}

fn pending(h: &Harness<Sim>) -> Vec<String> {
    config(h)
        .staged
        .iter()
        .map(|staged| staged.change.name().to_owned())
        .collect()
}

fn execute(h: &Harness<Sim>, command: Cmd) -> Outcome {
    h.world.engine.execute(&admin(), Command::Config(command))
}

fn refused(h: &Harness<Sim>, command: Cmd) -> Refusal {
    execute(h, command).expect_err("a refusal")
}

fn set(name: &str, value: &str, secret: bool) -> Change {
    Change::Set {
        name: name.into(),
        value: value.into(),
        secret,
    }
}

fn marin() -> Actor {
    Actor {
        name: "Marin J.".to_owned(),
        via: Via::Cli,
        address: "10.0.0.7".to_owned(),
        ..Actor::havn()
    }
}

/// Adds a variable through the form and saves it as pending.
fn add(h: &mut Harness<Sim>, name: &str, value: &str, secret: bool) {
    h.open(Route::App("shop".into(), AppTab::Variables))
        .press("Add a variable")
        .type_into("Name", name);
    if secret {
        h.type_into("Keep it secret", "true");
    }
    h.type_into("Value", value).press("Save as pending").wait(1);
}

/// Changes a variable through its form and saves it as pending.
fn change(h: &mut Harness<Sim>, name: &str, value: &str) {
    h.open(Route::App("shop".into(), AppTab::Variables))
        .press_in(name, "Edit")
        .type_into("Value", value)
        .press("Save as pending")
        .wait(1);
}

/// Asks to release what is pending, and says yes.
fn release(h: &mut Harness<Sim>, count: usize) {
    let label = if count == 1 {
        "Release 1 change".to_owned()
    } else {
        format!("Release {count} changes")
    };
    h.open(Route::App("shop".into(), AppTab::Variables))
        .press(&label)
        .press(&label)
        .wait(1);
}

/// A freeze window that covers the Saturday afternoon the tests start on.
fn freeze(h: &Harness<Sim>) {
    let weekend = system::Cmd::SaveFreeze {
        id: None,
        name: "Weekend".into(),
        when: system::When::Weekly {
            from_day: 4,
            from_hour: 16,
            to_day: 0,
            to_hour: 7,
        },
    };
    h.world.engine.execute(&admin(), weekend.into()).unwrap();
}

/// Marin says no to the newest deploy, which waits for a second admin.
fn deny(h: &mut Harness<Sim>) {
    let newest = h.world.data().deploys[0].clone();
    assert_eq!(newest.state, DeployState::WaitingForApproval);
    let deny = deploys::Cmd::Deny { id: newest.id };
    h.world.engine.execute(&marin(), deny.into()).unwrap();
    h.wait(1);
}

/// What the runtime created the container with.
fn spec_of(h: &Harness<Sim>, container: &str) -> ContainerSpec {
    let tokio = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let all = tokio
        .block_on(h.world.mock.list(&ListFilter {
            include_stopped: true,
            ..ListFilter::default()
        }))
        .unwrap();
    let info = all
        .into_iter()
        .find(|info| info.labels.get("havn.container").map(String::as_str) == Some(container))
        .unwrap_or_else(|| panic!("the runtime has no container {container}"));
    h.world.mock.spec(&info.id).unwrap()
}

fn env_of(h: &Harness<Sim>, container: &str) -> BTreeMap<String, String> {
    spec_of(h, container).env
}

fn state_file(h: &Harness<Sim>) -> String {
    h.world.engine.save().unwrap();
    std::fs::read_to_string(h.world.dir.join("state.json")).unwrap()
}

fn sound(h: &Harness<Sim>) {
    let problems: Vec<String> = h.problems().iter().map(ToString::to_string).collect();
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

// ---- variables ----

#[test]
fn a_new_variable_is_pending_until_it_is_released_and_then_containers_have_it() {
    let mut h = shop_live("cfg-release");
    add(&mut h, "FEATURE_WAITLIST", "on", false);
    assert_eq!(pending(&h), ["FEATURE_WAITLIST"]);
    assert!(h.sees("Pending changes"), "{}", h.text());
    assert_eq!(
        variable(&h, "FEATURE_WAITLIST"),
        None,
        "saving changes nothing that runs"
    );
    assert!(!env_of(&h, "shop-web-r1-0").contains_key("FEATURE_WAITLIST"));
    sound(&h);

    release(&mut h, 1);
    assert!(h.sees("being released as v2"), "{}", h.text());
    let newest = h.world.data().deploys[0].clone();
    assert_eq!(newest.source, "config: FEATURE_WAITLIST");
    assert_eq!(
        newest.changes,
        ["Code: the same image as v1", "Settings: changed"]
    );
    assert_eq!(
        variable(&h, "FEATURE_WAITLIST"),
        None,
        "not live before the release is"
    );

    h.wait(12);
    assert_eq!(live(&h), Some(2), "{}", h.text());
    assert_eq!(h.world.data().deploys[0].state, DeployState::Succeeded);
    assert_eq!(variable(&h, "FEATURE_WAITLIST").unwrap().value, "on");
    assert!(pending(&h).is_empty() && config(&h).releasing.is_none());
    let app = h.world.data().app("shop").cloned().unwrap();
    assert_eq!(
        app.release(2).unwrap().image,
        V1,
        "the same image, nothing built"
    );
    let env = env_of(&h, "shop-web-r2-0");
    assert_eq!(env.get("FEATURE_WAITLIST").map(String::as_str), Some("on"));
    assert_eq!(env.get("HAVN_APP").map(String::as_str), Some("shop"));
    assert_eq!(env.get("HAVN_RELEASE").map(String::as_str), Some("2"));
    assert_eq!(h.world.runtime_containers(), 1, "the old container is gone");
    sound(&h);
}

#[test]
fn a_secret_is_sealed_everywhere_but_in_the_container_and_shown_only_on_request() {
    let mut h = shop_live("cfg-secret");
    add(&mut h, "MAIL_TOKEN", "s3cr3t-value", true);
    let leaks = |h: &Harness<Sim>| {
        format!("{:?}", h.world.data()).contains("s3cr3t-value")
            || state_file(h).contains("s3cr3t-value")
    };
    assert!(!leaks(&h), "pending, it is neither sent nor kept in clear");
    assert!(
        h.sees("new secret") && !h.sees("s3cr3t-value"),
        "{}",
        h.text()
    );
    assert!(h.world.dir.join("havn.key").exists());

    release(&mut h, 1);
    h.wait(12);
    assert_eq!(live(&h), Some(2));
    assert!(!leaks(&h), "released, still neither sent nor kept in clear");
    assert_eq!(
        env_of(&h, "shop-web-r2-0")
            .get("MAIL_TOKEN")
            .map(String::as_str),
        Some("s3cr3t-value"),
        "the container gets the value itself"
    );

    h.press_in("MAIL_TOKEN", "Show").wait(1);
    assert!(h.sees("s3cr3t-value"), "{}", h.text());
    let entry = &h.world.data().audit[0];
    assert_eq!(
        (entry.action.as_str(), entry.target.as_str()),
        ("reveal_secret", "shop: MAIL_TOKEN")
    );
    assert!(
        !state_file(&h).contains("s3cr3t-value"),
        "a shown secret is never written to disk"
    );
    sound(&h);
    h.wait(31);
    assert!(!h.sees("s3cr3t-value"), "{}", h.text());
    assert!(h.world.data().config.revealed.is_none());
}

#[test]
fn secrets_survive_a_restart_and_need_their_key() {
    let mut h = shop_live("cfg-restart");
    add(&mut h, "MAIL_TOKEN", "s3cr3t-value", true);
    release(&mut h, 1);
    h.wait(12);
    add(&mut h, "API_KEY", "pending-value", true);
    let Harness { world, .. } = h;

    // The runtime forgets its containers: the engine starts them again
    // with the environment of their release.
    let mut h = world
        .restart(false)
        .harness(Route::App("shop".into(), AppTab::Variables));
    h.wait(3);
    assert_eq!(
        env_of(&h, "shop-web-r2-0")
            .get("MAIL_TOKEN")
            .map(String::as_str),
        Some("s3cr3t-value")
    );
    assert_eq!(pending(&h), ["API_KEY"], "pending changes are kept too");
    h.press_in("MAIL_TOKEN", "Show").wait(1);
    assert!(h.sees("s3cr3t-value"), "{}", h.text());
    let Harness { world, .. } = h;
    let dir = world.dir.clone();
    drop(world);

    // Without the key the secrets could never be read: Havn does not start.
    std::fs::remove_file(dir.join("havn.key")).unwrap();
    let started = std::panic::catch_unwind(|| Sim::start(&dir));
    assert!(
        started.is_err(),
        "it started without the key to its secrets"
    );
}

#[test]
fn someone_elses_change_is_seen_and_a_release_over_it_is_refused() {
    let mut h = shop_live("cfg-conflict");
    add(&mut h, "QUEUE_CONCURRENCY", "8", false);
    let seen = config(&h).staged_rev;
    h.world
        .engine
        .execute(
            &marin(),
            Command::Config(Cmd::Stage {
                app: "shop".into(),
                changes: vec![set("LOG_LEVEL", "debug", false)],
            }),
        )
        .unwrap();
    h.wait(20);
    assert!(
        h.sees("Marin J. changed LOG_LEVEL through the CLI 20 seconds ago"),
        "{}",
        h.text()
    );
    let refusal = refused(
        &h,
        Cmd::Release {
            app: "shop".into(),
            seen,
        },
    );
    assert_eq!(refusal.why, Why::Conflict);
    assert!(
        refusal.message.ends_with(". Nothing was released."),
        "{}",
        refusal.message
    );
    assert_eq!(pending(&h).len(), 2);
    assert_eq!(live(&h), Some(1));

    // Replacing Marin's pending change says so.
    let replaced = execute(
        &h,
        Cmd::Stage {
            app: "shop".into(),
            changes: vec![set("LOG_LEVEL", "warn", false)],
        },
    )
    .unwrap();
    assert_eq!(
        replaced.note.as_deref(),
        Some("Saved. It took the place of Marin J.'s pending change to LOG_LEVEL.")
    );

    h.press("Drop mine").wait(1);
    assert!(
        pending(&h).is_empty(),
        "both pending changes were mine by then"
    );
    sound(&h);
}

#[test]
fn pasted_env_text_is_saved_together_or_not_at_all() {
    let mut h = shop_live("cfg-import");
    h.press("Import from .env").type_into(
        "Paste the text",
        "# from staging\nLOG_LEVEL=debug\nexport MAIL_API_KEY=\"abc 123\"\nnonsense\nNEW_FLAG=\n",
    );
    h.press("Save 3 as pending").wait(1);
    assert_eq!(pending(&h), ["LOG_LEVEL", "MAIL_API_KEY", "NEW_FLAG"]);
    assert!(
        !format!("{:?}", h.world.data()).contains("abc 123"),
        "a value taken for a secret is not sent back"
    );
    release(&mut h, 3);
    h.wait(12);
    let env = env_of(&h, "shop-web-r2-0");
    assert_eq!(env.get("MAIL_API_KEY").map(String::as_str), Some("abc 123"));
    assert_eq!(env.get("NEW_FLAG").map(String::as_str), Some(""));

    // One bad line refuses the whole lot.
    let refusal = refused(
        &h,
        Cmd::Stage {
            app: "shop".into(),
            changes: vec![set("GOOD", "1", false), set("9X", "1", false)],
        },
    );
    assert_eq!(refusal.why, Why::Invalid);
    assert!(pending(&h).is_empty());
}

#[test]
fn a_list_that_sets_a_secret_twice_keeps_the_last_value() {
    let mut h = shop_live("cfg-twice");
    execute(
        &h,
        Cmd::Stage {
            app: "shop".into(),
            changes: vec![set("TOKEN", "first", true), set("TOKEN", "second", true)],
        },
    )
    .unwrap();
    h.wait(1);
    assert_eq!(pending(&h), ["TOKEN"]);
    release(&mut h, 1);
    h.wait(12);
    assert_eq!(
        env_of(&h, "shop-web-r2-0").get("TOKEN").map(String::as_str),
        Some("second")
    );
}

#[test]
fn changes_cannot_be_released_while_a_deploy_runs() {
    let mut h = shop_live("cfg-busy");
    add(&mut h, "QUEUE_CONCURRENCY", "8", false);
    deploy(&mut h, "shop", V2);
    let refusal = refused(
        &h,
        Cmd::Release {
            app: "shop".into(),
            seen: config(&h).staged_rev,
        },
    );
    assert_eq!(
        (refusal.why, refusal.message.as_str()),
        (
            Why::Refused,
            "A deploy of shop is running. The changes stay pending; release them once it is done."
        )
    );
    h.wait(12);
    assert_eq!(live(&h), Some(2));
    assert!(
        !env_of(&h, "shop-web-r2-0").contains_key("QUEUE_CONCURRENCY"),
        "a new image does not take pending changes with it"
    );
    release(&mut h, 1);
    h.wait(12);
    assert_eq!(live(&h), Some(3));
    let app = h.world.data().app("shop").cloned().unwrap();
    assert_eq!(
        app.release(3).unwrap().image,
        V2,
        "released with the image that is live"
    );
}

#[test]
fn taking_a_change_back_while_it_is_released_waits_for_the_next_release() {
    let mut h = shop_live("cfg-taken-back");
    add(&mut h, "CURRENCY", "DKK", false);
    release(&mut h, 1);
    h.wait(12);
    let stage = |h: &mut Harness<Sim>, value: &str| {
        let changes = vec![set("CURRENCY", value, false)];
        let app = "shop".into();
        execute(h, Cmd::Stage { app, changes }).unwrap();
        h.wait(1);
    };
    stage(&mut h, "EUR");
    release(&mut h, 1);
    stage(&mut h, "EUR");
    assert!(pending(&h).is_empty(), "that is on its way already");
    let import = |h: &mut Harness<Sim>| {
        h.press("Import from .env")
            .type_into("Paste the text", "CURRENCY=EUR");
        h.sees("It already has this value.")
    };
    assert!(import(&mut h), "{}", h.text());
    h.press("Cancel").press_in("CURRENCY", "Edit");
    let save = format!("{:?}", h.button("Save as pending").unwrap().ready);
    assert!(save.contains("the value that is being released"), "{save}");
    // This is what is live, and will not be for long.
    change(&mut h, "CURRENCY", "DKK");
    h.wait(12);
    assert_eq!(variable(&h, "CURRENCY").unwrap().value, "EUR");
    assert_eq!(pending(&h), ["CURRENCY"]);
    release(&mut h, 1);
    h.wait(12);
    assert_eq!(variable(&h, "CURRENCY").unwrap().value, "DKK");
}

#[test]
fn a_release_that_fails_leaves_the_old_values_and_the_changes_pending() {
    let mut h = shop_live("cfg-fails");
    add(&mut h, "CURRENCY", "DKK", false);
    release(&mut h, 1);
    h.wait(12);
    change(&mut h, "CURRENCY", "EUR");
    add(&mut h, "PAYMENT_KEY", "pk_new", true);
    release(&mut h, 2);
    h.wait(1);
    assert_eq!(
        env_of(&h, "shop-web-r3-0")
            .get("CURRENCY")
            .map(String::as_str),
        Some("EUR"),
        "the new containers have the new values"
    );
    h.world.crash("shop-web-r3-0", 1);
    h.wait(4);
    assert_eq!(live(&h), Some(2), "{}", h.text());
    assert_eq!(variable(&h, "CURRENCY").unwrap().value, "DKK");
    assert_eq!(pending(&h), ["CURRENCY", "PAYMENT_KEY"]);
    let failed = config(&h).failed.unwrap();
    assert!(
        failed.reason.contains("exited with code 1"),
        "{}",
        failed.reason
    );
    assert!(
        h.sees("The last release of changes did not go live"),
        "{}",
        h.text()
    );
    sound(&h);

    // Trying again works, the secret included, and clears the note.
    release(&mut h, 2);
    h.wait(12);
    assert_eq!(live(&h), Some(4), "{}", h.text());
    assert_eq!(variable(&h, "CURRENCY").unwrap().value, "EUR");
    assert!(config(&h).failed.is_none());
    assert_eq!(
        env_of(&h, "shop-web-r4-0")
            .get("PAYMENT_KEY")
            .map(String::as_str),
        Some("pk_new")
    );
}

#[test]
fn what_undid_a_release_that_fails_is_dropped_with_it() {
    let mut h = shop_live("cfg-undone");
    add(&mut h, "NEW", "1", false);
    add(&mut h, "OTHER", "1", false);
    release(&mut h, 2);
    h.wait(1);
    let changes = vec![Change::Remove { name: "NEW".into() }];
    let app = "shop".into();
    execute(&h, Cmd::Stage { app, changes }).unwrap();
    h.wait(1);
    assert_eq!(pending(&h), ["NEW"], "it is on its way");
    h.world.crash("shop-web-r2-0", 1);
    h.wait(4);
    assert_eq!(live(&h), Some(1), "{}", h.text());
    assert_eq!(pending(&h), ["OTHER"], "there is no NEW to remove");
}

#[test]
fn a_release_a_freeze_refuses_leaves_everything_as_it_was() {
    let mut h = shop_live("cfg-frozen");
    add(&mut h, "PAYMENT_KEY", "pk_new", true);
    release(&mut h, 1);
    h.wait(1);
    h.world.crash("shop-web-r2-0", 1);
    h.wait(4);
    let before = config(&h);
    assert!(before.failed.is_some(), "{}", h.text());

    freeze(&h);
    let refusal = refused(
        &h,
        Cmd::Release {
            app: "shop".into(),
            seen: before.staged_rev,
        },
    );
    assert_eq!(
        (refusal.why, refusal.message.as_str()),
        (
            Why::Refused,
            "Deploys are frozen until Mon 21 Dec, 07:00 UTC: Weekend. Rolling back, scaling and restarting still work."
        ),
        "no way out that this release does not have"
    );
    let after = config(&h);
    assert_eq!(pending(&h), ["PAYMENT_KEY"]);
    assert_eq!(after.staged_rev, before.staged_rev);
    assert_eq!(
        after.failed.map(|failed| failed.deploy),
        before.failed.map(|failed| failed.deploy)
    );

    // Once the window is gone the same list goes live, the secret included.
    let id = h.world.data().system.freezes[0].id;
    h.world
        .engine
        .execute(&admin(), system::Cmd::RemoveFreeze { id }.into())
        .unwrap();
    h.wait(1);
    release(&mut h, 1);
    h.wait(12);
    assert_eq!(live(&h), Some(3), "{}", h.text());
    assert_eq!(
        env_of(&h, "shop-web-r3-0")
            .get("PAYMENT_KEY")
            .map(String::as_str),
        Some("pk_new")
    );
}

#[test]
fn a_release_of_settings_a_second_admin_denies_does_not_go_live() {
    let mut h = shop_live("cfg-denied");
    let rule = system::Cmd::SetRule {
        rule: system::Rule::SecondAdmin,
        on: true,
    };
    h.world.engine.execute(&admin(), rule.into()).unwrap();

    add(&mut h, "CURRENCY", "EUR", false);
    release(&mut h, 1);
    deny(&mut h);
    let after = config(&h);
    assert!(after.releasing.is_none());
    assert_eq!(pending(&h), ["CURRENCY"]);
    let reason = after.failed.unwrap().reason;
    assert!(reason.contains("It was denied by Marin J."), "{reason}");

    execute(&h, limits(1, 6, 256)).unwrap();
    deny(&mut h);
    let after = config(&h);
    let reason = after.process_failed.unwrap().1.reason;
    assert!(reason.contains("It was denied by Marin J."), "{reason}");
    let web = h.world.data().app("shop").unwrap().processes[0].clone();
    assert_eq!(web.memory.bytes(), 512 * 1024 * 1024, "back to what runs");
    sound(&h);
}

#[test]
fn an_app_that_does_not_run_stores_the_values_and_uses_them_when_it_starts() {
    // Never deployed: the values wait for the first deploy.
    let mut h = fresh("cfg-not-running");
    create(&mut h, "shop");
    add(&mut h, "EXPORT_DIR", "/out", false);
    let deploys = h.world.data().deploys.len();
    release(&mut h, 1);
    assert_eq!(variable(&h, "EXPORT_DIR").unwrap().value, "/out");
    assert_eq!(h.world.data().deploys.len(), deploys, "no release is made");
    deploy(&mut h, "shop", V1);
    h.wait(10);
    assert_eq!(
        env_of(&h, "shop-web-r1-0")
            .get("EXPORT_DIR")
            .map(String::as_str),
        Some("/out")
    );

    // Stopped: it starts again with what was stored meanwhile.
    h.world
        .engine
        .execute(
            &admin(),
            Command::Apps(apps::Cmd::Stop { app: "shop".into() }),
        )
        .unwrap();
    h.wait(3);
    assert_eq!(h.world.runtime_containers(), 0);
    change(&mut h, "EXPORT_DIR", "/elsewhere");
    release(&mut h, 1);
    assert!(
        h.world.data().deploys.len() == deploys + 1,
        "still no release is made"
    );
    h.world
        .engine
        .execute(
            &admin(),
            Command::Apps(apps::Cmd::Start { app: "shop".into() }),
        )
        .unwrap();
    h.wait(3);
    assert_eq!(
        env_of(&h, "shop-web-r1-0")
            .get("EXPORT_DIR")
            .map(String::as_str),
        Some("/elsewhere")
    );
}

#[test]
fn rolling_back_brings_back_the_variables_of_that_release() {
    let mut h = shop_live("cfg-rollback");
    add(&mut h, "LOG_LEVEL", "warn", false);
    add(&mut h, "OLD_TOKEN", "t0ken", true);
    release(&mut h, 2);
    h.wait(12);
    assert_eq!(live(&h), Some(2));
    change(&mut h, "LOG_LEVEL", "debug");
    h.press_in("OLD_TOKEN", "Remove").wait(1);
    release(&mut h, 2);
    h.wait(12);
    assert_eq!(live(&h), Some(3));
    assert_eq!(variable(&h, "OLD_TOKEN"), None);

    h.open(Route::app("shop"))
        .press_in("2", "Roll back")
        .press("Roll back to v2")
        .wait(12);
    assert_eq!(live(&h), Some(4), "{}", h.text());
    assert_eq!(variable(&h, "LOG_LEVEL").unwrap().value, "warn");
    assert!(variable(&h, "OLD_TOKEN").unwrap().secret);
    let env = env_of(&h, "shop-web-r4-0");
    assert_eq!(env.get("LOG_LEVEL").map(String::as_str), Some("warn"));
    assert_eq!(
        env.get("OLD_TOKEN").map(String::as_str),
        Some("t0ken"),
        "a removed secret comes back with the release that had it"
    );
}

#[test]
fn a_state_of_an_earlier_havn_keeps_past_variables_and_limits_being_released() {
    let mut h = shop_live("cfg-old-state");
    add(&mut h, "LOG_LEVEL", "warn", false);
    release(&mut h, 1);
    h.wait(12);
    change(&mut h, "LOG_LEVEL", "debug");
    release(&mut h, 1);
    h.wait(12);
    assert_eq!(live(&h), Some(3));
    let rule = system::Cmd::SetRule {
        rule: system::Rule::SecondAdmin,
        on: true,
    };
    h.world.engine.execute(&admin(), rule.into()).unwrap();
    execute(&h, limits(1, 6, 256)).unwrap();
    h.wait(1);

    // Both were in the app's settings, in the snapshot.
    let Harness { world, .. } = h;
    let world = world.restart_with(|world| {
        let keep = &mut world["config"];
        let release = keep["process_releases"]["shop"].take();
        let before = &release["before"][0];
        let limits = serde_json::json!({
            "deploy": release["deploy"],
            "process": "web",
            "cpu": before["cpu"],
            "memory": before["memory"],
        });
        let variables = keep["secrets"]["shop"]["variables"].take();
        keep.as_object_mut().unwrap().remove("process_releases");
        let secrets = keep["secrets"]["shop"].as_object_mut().unwrap();
        secrets.remove("variables");
        let history: Vec<serde_json::Value> = variables
            .as_object()
            .unwrap()
            .iter()
            .map(|(version, given)| serde_json::json!([version.parse::<u32>().unwrap(), given]))
            .collect();
        assert!(history.len() >= 3, "{history:?}");
        let old = &mut world["data"]["config"]["apps"][0];
        assert_eq!(old["app"], "shop");
        old["history"] = history.into();
        old["limits_release"] = limits;
        // And the image's own command was these words.
        let web = &mut world["data"]["apps"][0]["processes"][0];
        web["command"] = "(the image's own command)".into();
    });
    let mut h = world.harness(Route::app("shop"));
    deny(&mut h);
    let web = h.world.data().app("shop").unwrap().processes[0].clone();
    assert_eq!(web.memory.bytes(), 512 * 1024 * 1024, "back to what runs");
    assert_eq!(web.command, "", "those words are nothing to run");

    let rule = system::Cmd::SetRule {
        rule: system::Rule::SecondAdmin,
        on: false,
    };
    h.world.engine.execute(&admin(), rule.into()).unwrap();
    h.press_in("2", "Roll back")
        .press("Roll back to v2")
        .wait(12);
    assert_eq!(variable(&h, "LOG_LEVEL").unwrap().value, "warn");
}

#[test]
fn the_server_refuses_what_the_page_would_not_send() {
    let h = shop_live("cfg-refusals");
    let app = || "shop".to_owned();
    let cases = [
        (
            Cmd::Release {
                app: app(),
                seen: 0,
            },
            Why::Invalid,
            "Nothing is pending for shop.",
        ),
        (
            Cmd::Stage {
                app: app(),
                changes: vec![],
            },
            Why::Invalid,
            "There was nothing to save.",
        ),
        (
            Cmd::Stage {
                app: app(),
                changes: vec![set("PORT", "1", false)],
            },
            Why::Invalid,
            "\"PORT\": PORT is set by Havn itself.",
        ),
        (
            Cmd::Stage {
                app: app(),
                changes: vec![set("TOKEN", "", true)],
            },
            Why::Invalid,
            "TOKEN: a secret with no value protects nothing. Remove it instead.",
        ),
        (
            Cmd::Stage {
                app: app(),
                changes: vec![set("BIG", &"x".repeat(32 * 1024 + 1), false)],
            },
            Why::Invalid,
            "BIG: a value holds at most 32 KiB.",
        ),
        (
            Cmd::Stage {
                app: app(),
                changes: vec![Change::Remove {
                    name: "NOPE".into(),
                }],
            },
            Why::Missing,
            "There is no variable called NOPE (any more).",
        ),
        (
            Cmd::Unstage {
                app: app(),
                name: "LOG_LEVEL".into(),
            },
            Why::Missing,
            "LOG_LEVEL has no pending change any more. It may have been released or taken back.",
        ),
        (
            Cmd::DropMine { app: app() },
            Why::Missing,
            "None of the pending changes are yours.",
        ),
        (
            Cmd::Reveal {
                app: app(),
                name: "NOPE".into(),
            },
            Why::Missing,
            "shop has no variable called NOPE.",
        ),
        (
            Cmd::Stage {
                app: "ghost".into(),
                changes: vec![set("A", "1", false)],
            },
            Why::Missing,
            "There is no app called ghost. It may have been deleted.",
        ),
    ];
    for (command, why, message) in cases {
        let refusal = refused(&h, command);
        assert_eq!((refusal.why, refusal.message.as_str()), (why, message));
    }
    execute(
        &h,
        Cmd::Stage {
            app: app(),
            changes: vec![set("LOG_LEVEL", "info", false)],
        },
    )
    .unwrap();
    let release = execute(
        &h,
        Cmd::Release {
            app: app(),
            seen: config(&h).staged_rev,
        },
    )
    .unwrap();
    assert_eq!(
        release.note.as_deref(),
        Some("Releasing 1 change to shop as v2, deploy 2.")
    );
    assert_eq!(release.deploy, Some(2));
    let refusal = refused(
        &h,
        Cmd::Reveal {
            app: app(),
            name: "LOG_LEVEL".into(),
        },
    );
    assert_eq!(refusal.why, Why::Missing, "not live yet");
}

// ---- how it runs ----

/// New bounds and memory for shop's web process, with the CPU it has.
fn limits(min: u32, max: u32, memory_mib: u64) -> Cmd {
    Cmd::SetProcess {
        app: "shop".into(),
        process: "web".into(),
        min,
        max,
        cpu_millis: 500,
        memory_mib,
    }
}

#[test]
fn new_limits_come_with_new_containers_as_a_release() {
    let mut h = shop_live("cfg-limits");
    h.open(Route::App("shop".into(), AppTab::Runtime))
        .press_in("web", "Change")
        .type_into("Memory for each replica, in MiB", "256")
        .type_into("CPU for each replica, in cores", "0.25")
        .press("Save")
        .wait(1);
    let newest = h.world.data().deploys[0].clone();
    assert_eq!(newest.source, "config: limits of web");
    h.wait(12);
    assert_eq!(live(&h), Some(2), "{}", h.text());
    let resources = spec_of(&h, "shop-web-r2-0").resources;
    assert_eq!(resources.memory.unwrap().bytes(), 256 * 1024 * 1024);
    assert_eq!(resources.cpu.unwrap().0, 250);
    assert_eq!(h.world.runtime_containers(), 1);
    sound(&h);
}

#[test]
fn limits_whose_release_fails_go_back_to_what_runs() {
    let mut h = shop_live("cfg-limits-fail");
    let outcome = execute(
        &h,
        Cmd::SetProcess {
            app: "shop".into(),
            process: "web".into(),
            min: 1,
            max: 6,
            cpu_millis: 500,
            memory_mib: 256,
        },
    )
    .unwrap();
    assert_eq!(
        outcome.note.as_deref(),
        Some("Saved. Replicas with the new limits start beside the old ones as deploy 2.")
    );
    assert_eq!(outcome.deploy, Some(2));
    h.wait(1);
    h.world.crash("shop-web-r2-0", 1);
    h.wait(4);
    let web = h.world.data().app("shop").unwrap().processes[0].clone();
    assert_eq!(web.memory.bytes(), 512 * 1024 * 1024, "back to what runs");
    let (change, failed) = config(&h).process_failed.unwrap();
    assert_eq!(change, ProcessChange::Limits("web".into()));
    assert!(
        failed.reason.contains("exited with code 1"),
        "{}",
        failed.reason
    );
    assert_eq!(live(&h), Some(1));
    h.open(Route::App("shop".into(), AppTab::Runtime));
    assert!(
        h.sees("The new limits of web did not go live"),
        "{}",
        h.text()
    );
    sound(&h);
}

#[test]
fn a_deploy_behind_cancelled_limits_does_not_get_them() {
    let mut h = shop_live("cfg-limits-cancelled");
    let send = |h: &Harness<Sim>, command| {
        let command = Command::Deploys(command);
        h.world.engine.execute(&admin(), command).unwrap()
    };
    let deploy = || deploys::Cmd::Start {
        app: "shop".into(),
        source: format!("image {V2}"),
        anyway: false,
    };
    let memory =
        |h: &Harness<Sim>, id: &str| spec_of(h, id).resources.memory.unwrap().bytes() >> 20;
    // One that waits behind it, and one asked for right after.
    execute(&h, limits(1, 6, 1024)).unwrap();
    send(&h, deploy());
    send(&h, deploys::Cmd::Cancel { id: 2 });
    h.wait(12);
    assert_eq!((live(&h), memory(&h, "shop-web-r3-0")), (Some(3), 512));
    execute(&h, limits(1, 6, 1024)).unwrap();
    send(&h, deploys::Cmd::Cancel { id: 4 });
    send(&h, deploy());
    h.wait(12);
    assert_eq!((live(&h), memory(&h, "shop-web-r5-0")), (Some(5), 512));
    let (change, _) = config(&h).process_failed.unwrap();
    assert_eq!(change, ProcessChange::Limits("web".into()));
    sound(&h);
}

#[test]
fn limits_a_freeze_refuses_leave_everything_as_it_was() {
    let mut h = shop_live("cfg-limits-frozen");
    execute(&h, limits(1, 6, 256)).unwrap();
    h.wait(1);
    h.world.crash("shop-web-r2-0", 1);
    h.wait(4);
    assert!(config(&h).process_failed.is_some());

    freeze(&h);
    let refusal = refused(&h, limits(2, 4, 256));
    assert!(
        refusal.message.starts_with("Deploys are frozen until"),
        "{}",
        refusal.message
    );
    let web = h.world.data().app("shop").unwrap().processes[0].clone();
    assert_eq!((web.min, web.max, web.replicas), (1, 6, 1));
    assert_eq!(web.memory.bytes(), 512 * 1024 * 1024);
    assert!(config(&h).process_failed.is_some());

    // The bounds alone need no deploy, so a freeze does not hold them.
    execute(&h, limits(1, 4, 512)).unwrap();
}

#[test]
fn bounds_alone_need_no_release_and_are_checked() {
    let mut h = shop_live("cfg-bounds");
    let saved = execute(
        &h,
        Cmd::SetProcess {
            app: "shop".into(),
            process: "web".into(),
            min: 2,
            max: 4,
            cpu_millis: 500,
            memory_mib: 512,
        },
    )
    .unwrap();
    assert_eq!(saved.note.as_deref(), Some("Saved."));
    h.wait(3);
    assert_eq!(
        h.world.runtime_containers(),
        2,
        "raising the fewest starts one"
    );
    assert_eq!(h.world.data().deploys.len(), 1, "no release for bounds");

    for (min, max, cpu, memory, says) in [
        (
            0,
            4,
            500,
            512,
            "At least 1 replica. To run nothing, stop the app.",
        ),
        (
            3,
            2,
            500,
            512,
            "The most (2) cannot be below the fewest (3).",
        ),
        (1, 51, 500, 512, "At most 50 replicas of one process."),
        (
            1,
            4,
            9_000,
            512,
            "Between 0.05 and 8 cores: no server has more.",
        ),
        (
            1,
            4,
            500,
            16,
            "Between 32 MiB and 16 GiB: no server has more.",
        ),
    ] {
        let refusal = refused(
            &h,
            Cmd::SetProcess {
                app: "shop".into(),
                process: "web".into(),
                min,
                max,
                cpu_millis: cpu,
                memory_mib: memory,
            },
        );
        assert_eq!(
            (refusal.why, refusal.message.as_str()),
            (Why::Invalid, says)
        );
    }
    let refusal = refused(
        &h,
        Cmd::SetProcess {
            app: "shop".into(),
            process: "web".into(),
            min: 1,
            max: 4,
            cpu_millis: 500,
            memory_mib: 16 * 1024 - 1,
        },
    );
    assert_eq!(refusal.why, Why::NoRoom, "{}", refusal.message);
    assert!(refusal.message.ends_with("Nothing was changed."));
}

#[test]
fn health_settings_are_kept_and_the_grace_is_what_stopping_gets() {
    let mut h = shop_live("cfg-health");
    let health = Health {
        path: "/up".into(),
        interval: 20,
        timeout: 2,
        failures: 3,
        grace: 0,
    };
    let saved = execute(
        &h,
        Cmd::SetHealth {
            app: "shop".into(),
            health: health.clone(),
        },
    )
    .unwrap();
    assert!(
        saved
            .note
            .unwrap()
            .starts_with("Saved. Replicas stopped from now on get 0 s")
    );
    let again = execute(
        &h,
        Cmd::SetHealth {
            app: "shop".into(),
            health: health.clone(),
        },
    )
    .unwrap();
    assert_eq!(again.note.as_deref(), Some("Nothing changed."));
    let refusal = refused(
        &h,
        Cmd::SetHealth {
            app: "shop".into(),
            health: Health {
                timeout: 30,
                ..health.clone()
            },
        },
    );
    assert_eq!(
        (refusal.why, refusal.message.as_str()),
        (
            Why::Invalid,
            "Shorter than the time between checks, or checks pile up."
        )
    );
    h.open(Route::App("shop".into(), AppTab::Runtime));
    sound(&h);

    let Harness { world, .. } = h;
    let h = world.restart(true).harness(Route::app("shop"));
    assert_eq!(config(&h).health, health, "kept across a restart");
}

#[test]
fn the_advisor_cannot_apply_its_advice_by_itself_and_no_switch_says_so() {
    let mut h = shop_live("cfg-advisor");
    h.open(Route::App("shop".into(), AppTab::Runtime));
    assert!(h.sees("The advisor only suggests; a person applies its advice under Attention."));
    assert!(!h.sees("the advisor applies its advice by itself"));
    let refusal = refused(
        &h,
        Cmd::SetAdvisorApplies {
            app: "shop".into(),
            process: "web".into(),
            on: true,
        },
    );
    assert_eq!(
        (refusal.why, refusal.message.as_str()),
        (
            Why::Refused,
            "The advisor cannot apply its advice by itself on this server yet. Nothing was changed."
        )
    );
    assert!(config(&h).advisor_applies.is_empty());
    let refusal = refused(
        &h,
        Cmd::SetAdvisorApplies {
            app: "shop".into(),
            process: "worker".into(),
            on: true,
        },
    );
    assert_eq!(
        (refusal.why, refusal.message.as_str()),
        (Why::Missing, "shop has no process called worker.")
    );
}

#[test]
fn what_needs_a_proxy_or_volumes_is_refused_and_says_so() {
    let h = shop_live("cfg-honest");
    let refusal = refused(
        &h,
        Cmd::SetAccess {
            app: "shop".into(),
            access: Access::SignIn,
        },
    );
    assert_eq!(
        (refusal.why, refusal.message.as_str()),
        (
            Why::Refused,
            "The reverse proxy cannot limit who reaches an app yet. Nothing was changed."
        )
    );
    let refusal = refused(
        &h,
        Cmd::SetAccess {
            app: "shop".into(),
            access: Access::Addresses(vec!["example.com".into()]),
        },
    );
    assert_eq!(refusal.why, Why::Invalid, "what is typed is checked first");
    assert_eq!(config(&h).access, Access::Public);
    execute(
        &h,
        Cmd::SetAccess {
            app: "shop".into(),
            access: Access::Public,
        },
    )
    .unwrap();
}

// ---- domains ----

#[test]
fn a_domain_is_kept_and_never_claims_to_serve_without_the_proxy() {
    let mut h = shop_live("cfg-domains");
    h.open(Route::App("shop".into(), AppTab::Domains))
        .press("Add a domain")
        .type_into("Domain", "  Shop.Example.com ")
        .press("Add domain")
        .wait(1);
    assert!(
        h.sees("The reverse proxy is off on this server, so nothing serves these names"),
        "{}",
        h.text()
    );
    h.wait(60);
    let domain = config(&h).domain("shop.example.com").cloned().unwrap();
    assert!(
        matches!(domain.state, DomainState::Issuing { failing: None, .. }),
        "nothing is asked of Let's Encrypt without the proxy, and nothing serves: {:?}",
        domain.state
    );
    let checked = execute(
        &h,
        Cmd::CheckDomain {
            app: "shop".into(),
            host: "shop.example.com".into(),
        },
    )
    .unwrap();
    assert!(
        checked.note.unwrap().contains(
            "public address is not set (public_address in havn.toml), so Havn cannot check"
        ),
        "the default address is this machine's own: not checked, and said so"
    );
    let refusal = refused(
        &h,
        Cmd::Renew {
            app: "shop".into(),
            host: "shop.example.com".into(),
        },
    );
    assert!(refusal.message.contains("--proxy"), "{}", refusal.message);
    sound(&h);

    execute(
        &h,
        Cmd::AddDomain {
            app: "shop".into(),
            host: "www.shop.example.com".into(),
        },
    )
    .unwrap();
    execute(
        &h,
        Cmd::AddRedirect {
            app: "shop".into(),
            from: "www.shop.example.com".into(),
            to: "shop.example.com".into(),
        },
    )
    .unwrap();
    let refusal = refused(
        &h,
        Cmd::AddRedirect {
            app: "shop".into(),
            from: "shop.example.com".into(),
            to: "www.shop.example.com".into(),
        },
    );
    assert_eq!(
        refusal.why,
        Why::Refused,
        "never a chain: {}",
        refusal.message
    );

    let Harness { world, .. } = h;
    let h = world
        .restart(true)
        .harness(Route::App("shop".into(), AppTab::Domains));
    assert_eq!(config(&h).domains.len(), 2, "kept across a restart");
    assert_eq!(config(&h).redirects.len(), 1);
    sound(&h);

    execute(
        &h,
        Cmd::RemoveDomain {
            app: "shop".into(),
            host: "shop.example.com".into(),
        },
    )
    .unwrap();
    assert!(config(&h).redirects.is_empty(), "redirects go with it");
}

#[test]
fn a_domain_belongs_to_one_app_and_is_freed_when_that_app_is_deleted() {
    let mut h = shop_live("cfg-owner");
    create(&mut h, "blog");
    execute(
        &h,
        Cmd::AddDomain {
            app: "shop".into(),
            host: "shop.example.com".into(),
        },
    )
    .unwrap();
    let taken = h.world.engine.execute(
        &admin(),
        Command::Config(Cmd::AddDomain {
            app: "blog".into(),
            host: "shop.example.com".into(),
        }),
    );
    let refusal = taken.unwrap_err();
    assert_eq!(
        (refusal.why, refusal.message.as_str()),
        (
            Why::Conflict,
            "shop.example.com belongs to shop. Remove it there first."
        )
    );
    for (host, says) in [
        ("https://x.example.com", "Only the name"),
        ("192.168.1.1", "That is an address"),
        ("x.localhost", "given out by Havn"),
    ] {
        let refusal = h
            .world
            .engine
            .execute(
                &admin(),
                Command::Config(Cmd::AddDomain {
                    app: "blog".into(),
                    host: host.into(),
                }),
            )
            .unwrap_err();
        assert!(
            refusal.why == Why::Invalid && refusal.message.contains(says),
            "{host}: {}",
            refusal.message
        );
    }

    h.world
        .engine
        .execute(
            &admin(),
            Command::Apps(apps::Cmd::Delete { app: "shop".into() }),
        )
        .unwrap();
    h.world
        .engine
        .execute(
            &admin(),
            Command::Config(Cmd::AddDomain {
                app: "blog".into(),
                host: "shop.example.com".into(),
            }),
        )
        .unwrap();
    assert!(h.world.data().config.of("shop").is_none());
}

// ---- certificates ----

/// The public address of the installations below.
const PUBLIC: &str = "203.0.113.10";

/// shop, not deployed, on an installation with the proxy, a public
/// address, a certificate authority and a DNS that answer as told.
fn secured(test: &str) -> (Harness<Sim>, Arc<FakeAuthority>, Arc<FakeDns>) {
    let authority = FakeAuthority::new();
    let dns = Arc::new(FakeDns::default());
    let tls = support::tls::tls(&authority, &dns);
    let sim = Sim::start_with(&fresh_dir(test), |config| {
        config.proxy = true;
        config.installation.address = PUBLIC.to_owned();
        config.tls = tls;
    });
    let mut h = sim.harness(Route::Apps);
    create(&mut h, "shop");
    (h, authority, dns)
}

fn add_domain(h: &Harness<Sim>, host: &str) {
    execute(
        h,
        Cmd::AddDomain {
            app: "shop".into(),
            host: host.into(),
        },
    )
    .unwrap();
}

fn upload(host: &str, pem: &Pem) -> Cmd {
    upload_pair(host, &pem.chain, &pem.key)
}

fn upload_pair(host: &str, chain: &str, key: &str) -> Cmd {
    Cmd::UploadCertificate {
        app: "shop".into(),
        host: host.into(),
        certificate: chain.into(),
        key: key.into(),
    }
}

/// What the proxy is handed to serve: each host with its key.
fn served(h: &Harness<Sim>) -> Vec<(String, String)> {
    h.world
        .engine
        .certificates()
        .borrow()
        .iter()
        .map(|certificate| (certificate.host.clone(), certificate.key.clone()))
        .collect()
}

/// A line from the middle of a private key, to look for where it must
/// not be.
fn key_line(pem: &Pem) -> String {
    pem.key.lines().nth(1).unwrap().to_owned()
}

fn domain(h: &Harness<Sim>, host: &str) -> Domain {
    config(h).domain(host).cloned().unwrap()
}

#[test]
fn an_uploaded_certificate_is_checked_locked_and_served_until_replaced_or_removed() {
    let (mut h, authority, _) = secured("cfg-upload");
    add_domain(&h, "shop.example.com");
    let good = certificate(&["shop.example.com"], "Example Trust CA", (2027, 6, 1));
    let stranger = certificate(&["shop.example.com"], "Example Trust CA", (2027, 6, 1));
    let blog = certificate(&["blog.example.com"], "Another Trust CA", (2027, 6, 1));
    let ended = certificate(&["shop.example.com"], "Example Trust CA", (2026, 12, 10));

    let refusals = [
        (
            upload_pair("shop.example.com", &good.chain, &stranger.key),
            "The private key does not belong to this certificate. Nothing was changed.",
        ),
        (
            upload("shop.example.com", &blog),
            "The certificate is for blog.example.com and does not cover shop.example.com. Nothing was changed.",
        ),
        (
            upload_pair(
                "shop.example.com",
                &format!("{}{}", good.chain, blog.chain),
                &good.key,
            ),
            "The certificates are out of order",
        ),
        (
            upload("shop.example.com", &ended),
            "The certificate ended on 2026-12-10. Nothing was changed.",
        ),
        (
            upload_pair("shop.example.com", "nonsense", &good.key),
            "That is not a certificate in PEM form",
        ),
    ];
    for (command, words) in refusals {
        let refusal = refused(&h, command);
        assert!(
            refusal.why == Why::Invalid && refusal.message.starts_with(words),
            "{}",
            refusal.message
        );
    }
    assert!(served(&h).is_empty());
    assert_eq!(domain(&h, "shop.example.com").cert, Cert::None);

    h.open(Route::App("shop".into(), AppTab::Domains))
        .wait(1)
        .press("Upload a certificate")
        .type_into("Certificate", &good.chain)
        .type_into("Private key", &good.key)
        .press("Store certificate")
        .wait(1);
    let Cert::Own { issuer, expires } = domain(&h, "shop.example.com").cert else {
        panic!("not stored: {}", h.text());
    };
    assert_eq!(issuer, "Example Trust CA");
    assert!(h.sees("Yours, from Example Trust CA"), "{}", h.text());
    assert_eq!(
        served(&h),
        [("shop.example.com".to_owned(), good.key.clone())]
    );
    let secret = key_line(&good);
    assert!(!state_file(&h).contains(&secret), "locked on disk");
    assert!(
        !format!("{:?}", h.world.data()).contains(&secret),
        "never in a snapshot"
    );
    assert!(
        h.world
            .data()
            .audit
            .iter()
            .all(|entry| !entry.detail.contains(&secret) && !entry.target.contains(&secret)),
        "never in the audit log"
    );
    assert!(
        authority.asked().is_empty(),
        "an uploaded certificate is not renewed"
    );
    sound(&h);

    let newer = certificate(&["shop.example.com"], "Other Trust CA", (2027, 9, 1));
    let receipt = execute(&h, upload("shop.example.com", &newer)).unwrap();
    assert_eq!(
        receipt.note.unwrap(),
        "Stored. shop.example.com is served over https with it until 1 Sep 2027; Havn does not renew it."
    );
    let Cert::Own {
        expires: replaced, ..
    } = domain(&h, "shop.example.com").cert
    else {
        panic!("not replaced");
    };
    assert!(replaced > expires);
    assert_eq!(served(&h)[0].1, newer.key);

    // Locked again with a new key, and still served after a restart.
    h.world
        .engine
        .execute(
            &admin(),
            Command::System(havn_ui_contract::data::system::Cmd::ChangeKey),
        )
        .unwrap();
    let Harness { world, .. } = h;
    let h = world
        .restart(true)
        .harness(Route::App("shop".into(), AppTab::Domains));
    assert_eq!(served(&h)[0].1, newer.key);
    assert!(!state_file(&h).contains(&key_line(&newer)));

    execute(
        &h,
        Cmd::RemoveDomain {
            app: "shop".into(),
            host: "shop.example.com".into(),
        },
    )
    .unwrap();
    assert!(served(&h).is_empty(), "removed with its domain");
    let chain_line = newer.chain.lines().nth(1).unwrap();
    assert!(!state_file(&h).contains(chain_line), "and deleted");
}

#[test]
fn a_wildcard_is_served_with_an_uploaded_certificate_and_not_asked_for_without_a_credential() {
    let (mut h, authority, _) = secured("cfg-wildcard");
    add_domain(&h, "*.shop.example.com");
    assert_eq!(
        domain(&h, "*.shop.example.com").state,
        DomainState::NeedsCredential
    );
    h.open(Route::App("shop".into(), AppTab::Domains)).wait(120);
    assert!(h.sees("Needs a DNS credential"), "{}", h.text());
    assert!(authority.asked().is_empty());
    sound(&h);

    let wildcard = certificate(&["*.shop.example.com"], "Example Trust CA", (2027, 6, 1));
    execute(&h, upload("*.shop.example.com", &wildcard)).unwrap();
    assert_eq!(domain(&h, "*.shop.example.com").state, DomainState::Serving);
    assert_eq!(served(&h)[0].0, "*.shop.example.com");

    let refusal = refused(
        &h,
        Cmd::UseLetsEncrypt {
            app: "shop".into(),
            host: "*.shop.example.com".into(),
        },
    );
    assert_eq!(
        (refusal.why, refusal.message.as_str()),
        (
            Why::Refused,
            "*.shop.example.com is a wildcard: Let's Encrypt can only issue for it once a DNS credential is set. The uploaded certificate stays in use."
        )
    );
    h.wait(60);
    assert!(authority.asked().is_empty());
    sound(&h);
}

#[test]
fn lets_encrypt_is_asked_once_the_name_points_here_and_failures_back_off() {
    let (mut h, authority, dns) = secured("cfg-acme");
    dns.points("shop.example.com", "198.51.100.7");
    add_domain(&h, "shop.example.com");
    assert!(matches!(
        domain(&h, "shop.example.com").state,
        DomainState::CheckingDns { .. }
    ));
    h.open(Route::App("shop".into(), AppTab::Domains)).wait(2);
    assert_eq!(
        domain(&h, "shop.example.com").state,
        DomainState::PointsElsewhere {
            found: "198.51.100.7".into(),
            checked: domain_checked(&h),
        }
    );
    assert!(h.sees("Points elsewhere"), "{}", h.text());
    assert!(
        authority.asked().is_empty(),
        "not asked before it points here"
    );

    // Pointed here, it is looked up again at once on request, and Let's
    // Encrypt refuses the first time.
    dns.points("shop.example.com", PUBLIC);
    authority.answers(Answer::Refuse(
        "the authority could not fetch the answer".into(),
    ));
    let note = execute(
        &h,
        Cmd::CheckDomain {
            app: "shop".into(),
            host: "shop.example.com".into(),
        },
    )
    .unwrap()
    .note
    .unwrap();
    assert_eq!(note, "Looking shop.example.com up now.");
    h.wait(3);
    let DomainState::Issuing {
        failing: Some(failing),
        ..
    } = domain(&h, "shop.example.com").state
    else {
        panic!("{:?}", domain(&h, "shop.example.com").state);
    };
    assert_eq!(failing.reason, "the authority could not fetch the answer");
    assert!(h.sees("No certificate yet"), "{}", h.text());
    assert!(h.sees("the authority could not fetch the answer"));
    assert_eq!(*authority.accounts.lock().unwrap(), 1);
    sound(&h);

    // Never a tight loop: ten minutes, then twenty.
    h.wait(590);
    assert_eq!(authority.asked().len(), 1);
    h.wait(15);
    assert_eq!(authority.asked().len(), 2);
    h.wait(1_190);
    assert_eq!(authority.asked().len(), 2);

    // A person asks now, and it works.
    authority.answers(Answer::Issue((2027, 3, 19)));
    h.press("Try now").wait(2);
    assert_eq!(authority.asked().len(), 3);
    let Cert::LetsEncrypt { expires, failing } = domain(&h, "shop.example.com").cert else {
        panic!("{}", h.text());
    };
    assert_eq!(failing, None);
    assert_eq!(domain(&h, "shop.example.com").state, DomainState::Serving);
    assert_eq!(served(&h).len(), 1);
    assert_eq!(*authority.accounts.lock().unwrap(), 1, "one account");
    assert!(
        !state_file(&h).contains(support::tls::ACCOUNT),
        "the account is locked on disk"
    );
    sound(&h);

    // Kept across a restart, account and all: renewal 30 days before the
    // end needs no new account.
    let Harness { world, .. } = h;
    let mut h = world
        .restart(true)
        .harness(Route::App("shop".into(), AppTab::Domains));
    assert_eq!(served(&h).len(), 1);
    h.world.jump(58 * 86_400);
    h.wait(2);
    assert_eq!(authority.asked().len(), 3, "not yet due");
    authority.answers(Answer::Issue((2027, 5, 18)));
    h.world.jump(2 * 86_400);
    h.wait(2);
    assert_eq!(authority.asked().len(), 4, "renewed");
    let Cert::LetsEncrypt {
        expires: renewed, ..
    } = domain(&h, "shop.example.com").cert
    else {
        panic!("renewal lost the certificate");
    };
    assert!(renewed > expires);
    assert_eq!(*authority.accounts.lock().unwrap(), 1);
    sound(&h);
}

/// When the domain was last looked up, as its state says.
/// An installation whose own address is `havn.example.com`, in `dir`.
fn at_its_own_address(
    test: &str,
    authority: &Arc<FakeAuthority>,
    dns: &Arc<FakeDns>,
) -> Harness<Sim> {
    let tls = support::tls::tls(authority, dns);
    let sim = Sim::start_with(&fresh_dir(test), |config| {
        config.proxy = true;
        config.installation.address = PUBLIC.to_owned();
        config.tls = tls;
        config.own_addresses = vec![havn_engine::OwnAddress {
            host: "havn.example.com".to_owned(),
            upstream: "127.0.0.1:7080".parse().unwrap(),
        }];
    });
    sim.harness(Route::Admin(AdminTab::System))
}

#[test]
fn havns_own_address_gets_a_certificate_like_a_domain_and_no_app_can_have_it() {
    let (authority, dns) = (FakeAuthority::new(), Arc::new(FakeDns::default()));
    dns.points("havn.example.com", PUBLIC);
    authority.answers(Answer::Refuse("the port is closed".into()));
    let mut h = at_its_own_address("cfg-own-address", &authority, &dns);
    h.wait(3);
    assert!(h.sees("Havn's own addresses"), "{}", h.text());
    assert!(h.sees("the port is closed"), "{}", h.text());
    sound(&h);

    authority.answers(Answer::Issue((2027, 3, 19)));
    h.press("Try now").wait(2);
    assert_eq!(authority.asked(), ["havn.example.com", "havn.example.com"]);
    assert_eq!(served(&h).len(), 1);
    assert_eq!(served(&h)[0].0, "havn.example.com");
    assert!(h.sees("Let's Encrypt, renewed by Havn"), "{}", h.text());
    sound(&h);

    create(&mut h, "shop");
    let refusal = refused(
        &h,
        Cmd::AddDomain {
            app: "shop".into(),
            host: "havn.example.com".into(),
        },
    );
    assert!(
        refusal.message.contains("Havn's own address"),
        "{}",
        refusal.message
    );
}

/// What the page says is wrong before there is a certificate, the log has to
/// say: with Havn's own name nobody can read it anywhere else.
#[test]
fn what_keeps_havns_own_name_from_its_certificate_is_logged_once_for_each_change() {
    let (authority, dns) = (FakeAuthority::new(), Arc::new(FakeDns::default()));
    dns.points("havn.example.com", "198.51.100.7");
    let mut h = at_its_own_address("cfg-own-logged", &authority, &dns);
    let warnings = |h: &mut Harness<Sim>, seconds| {
        support::logs::warnings(|| {
            h.wait(seconds);
        })
    };
    let logged = warnings(&mut h, 200);
    assert_eq!(logged.len(), 1, "{logged:#?}");
    assert!(
        logged[0].contains("havn.example.com does not lead to this server: it answers with 198.51.100.7. Havn asks for its certificate once each of its addresses is this server's, 203.0.113.10"),
        "{logged:#?}"
    );

    dns.points_to("havn.example.com", &[PUBLIC, "2001:db8::9"]);
    let logged = warnings(&mut h, 200);
    assert_eq!(logged.len(), 1, "{logged:#?}");
    assert!(
        logged[0].contains("it answers with 2001:db8::9 (AAAA record)."),
        "{logged:#?}"
    );

    // A CDN answers with other addresses each time.
    let logged: Vec<String> = (0..20)
        .flat_map(|round| {
            let address = format!("192.0.2.{}", round % 10);
            dns.points("havn.example.com", &address);
            warnings(&mut h, 60)
        })
        .collect();
    assert_eq!(logged.len(), 3, "five in all: {logged:#?}");
    assert!(authority.asked().is_empty());

    authority.answers(Answer::RateLimit);
    dns.points("havn.example.com", PUBLIC);
    let logged = warnings(&mut h, 200);
    assert_eq!(logged.len(), 1, "{logged:#?}");
    assert!(
        logged[0].contains(
            "Let's Encrypt limits this server: Havn asks for no certificate until Sat 19 Dec, "
        ),
        "{logged:#?}"
    );

    // Whoever restarts Havn to see what is wrong reads it again.
    let mut later = None;
    let logged = support::logs::warnings(|| later = Some(h.world.restart(true)));
    assert!(
        logged
            .iter()
            .any(|line| line.contains("limits this server")),
        "{logged:#?}"
    );
    let mut h = later.unwrap().harness(Route::Admin(AdminTab::System));
    let logged = warnings(&mut h, 200);
    assert!(logged.is_empty(), "{logged:#?}");
}

#[test]
fn a_name_points_here_when_every_address_it_has_is_this_servers() {
    let (mut h, authority, dns) = secured("cfg-every-address");
    let found = |h: &Harness<Sim>| match domain(h, "shop.example.com").state {
        DomainState::PointsElsewhere { found, .. } => Some(found),
        _ => None,
    };
    dns.points_to("shop.example.com", &[PUBLIC, "2001:db8::9"]);
    add_domain(&h, "shop.example.com");
    h.open(Route::App("shop".into(), AppTab::Domains)).wait(2);
    assert_eq!(found(&h).as_deref(), Some("2001:db8::9 (AAAA record)"));
    assert!(h.sees("2001:db8::9 (AAAA record)"), "{}", h.text());
    assert!(
        authority.asked().is_empty(),
        "Let's Encrypt goes by the AAAA"
    );

    dns.points_to("shop.example.com", &["198.51.100.7", PUBLIC]);
    h.wait(61);
    assert_eq!(found(&h).as_deref(), Some("198.51.100.7"));

    // Those this server has itself are right, however many they are.
    let own = ["2001:db8::10", "2001:db8::11"];
    *dns.own.lock().unwrap() = own.map(|own| own.parse().unwrap()).to_vec();
    dns.points_to("shop.example.com", &[PUBLIC, own[0], own[1]]);
    h.wait(61);
    assert_eq!(found(&h), None);
    assert_eq!(authority.asked(), ["shop.example.com"]);
}

#[test]
fn a_certificate_of_ones_own_ends_the_wait_for_a_name_that_points_elsewhere() {
    let (mut h, authority, dns) = secured("cfg-own-elsewhere");
    dns.points("shop.example.com", "198.51.100.7");
    add_domain(&h, "shop.example.com");
    h.wait(2);
    domain_checked(&h);

    let own = certificate(&["shop.example.com"], "Example CA", (2031, 1, 1));
    execute(&h, upload("shop.example.com", &own)).unwrap();
    assert_eq!(domain(&h, "shop.example.com").state, DomainState::Serving);
    h.wait(120);
    assert_eq!(domain(&h, "shop.example.com").state, DomainState::Serving);
    assert!(authority.asked().is_empty());

    // As a Havn from before kept it: it went on waiting.
    let waiting = DomainState::PointsElsewhere {
        found: "198.51.100.7".to_owned(),
        checked: h.world.data().now,
    };
    let world = h.world.restart_with(|world| {
        let state = &mut world["data"]["config"]["apps"][0]["domains"][0]["state"];
        assert_eq!(*state, "Serving");
        *state = serde_json::to_value(waiting).unwrap();
    });
    let mut h = world.harness(Route::Apps);
    h.wait(1);
    assert_eq!(domain(&h, "shop.example.com").state, DomainState::Serving);
}

fn domain_checked(h: &Harness<Sim>) -> havn_types::Timestamp {
    match domain(h, "shop.example.com").state {
        DomainState::PointsElsewhere { checked, .. } => checked,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_new_dns_record_is_seen_within_a_minute_also_after_the_clock_is_set_back() {
    let (mut h, _, dns) = secured("cfg-looked-up");
    dns.points("shop.example.com", "198.51.100.7");
    add_domain(&h, "shop.example.com");
    h.world.jump(86_400);
    h.wait(2);
    h.world.set_back(86_400);
    h.wait(1);
    let looked = domain_checked(&h);
    assert!(looked <= h.world.data().now);
    h.wait(30);
    dns.points("shop.example.com", PUBLIC);
    h.wait(32);
    let state = domain(&h, "shop.example.com").state;
    assert!(
        !matches!(state, DomainState::PointsElsewhere { .. }),
        "{state:?}"
    );
}

#[test]
fn a_failed_renewal_keeps_the_certificate_and_a_rate_limit_stops_every_request() {
    let (mut h, authority, dns) = secured("cfg-renew");
    dns.points("shop.example.com", PUBLIC);
    add_domain(&h, "shop.example.com");
    h.open(Route::App("shop".into(), AppTab::Domains)).wait(3);
    assert_eq!(authority.asked().len(), 1);

    authority.answers(Answer::Refuse("CAA forbids Let's Encrypt".into()));
    let note = execute(
        &h,
        Cmd::Renew {
            app: "shop".into(),
            host: "shop.example.com".into(),
        },
    )
    .unwrap()
    .note
    .unwrap();
    assert!(note.starts_with("Asking Let's Encrypt for shop.example.com now"));
    h.wait(2);
    let Cert::LetsEncrypt {
        failing: Some(failing),
        ..
    } = domain(&h, "shop.example.com").cert
    else {
        panic!("{}", h.text());
    };
    assert_eq!(failing.reason, "CAA forbids Let's Encrypt");
    assert_eq!(served(&h).len(), 1, "the certificate in use stays");
    assert!(h.sees("Renewal failing"), "{}", h.text());
    sound(&h);

    authority.answers(Answer::RateLimit);
    h.wait(605);
    assert_eq!(authority.asked().len(), 3);
    let limited = h.world.data().config.rate_limited_until.expect("limited");
    let refusal = refused(
        &h,
        Cmd::Renew {
            app: "shop".into(),
            host: "shop.example.com".into(),
        },
    );
    assert_eq!(refusal.why, Why::Failed);
    assert!(
        refusal
            .message
            .starts_with("Let's Encrypt is not issuing until")
    );
    assert!(h.sees("Let's Encrypt is not issuing certificates until"));
    // The clock was a day ahead and is set right.
    h.world.set_back(86_400);
    let now = h.world.data().now;
    let ahead = limited.duration_since(now);
    let limited = h.world.data().config.rate_limited_until.expect("limited");
    assert!(limited.duration_since(now) < ahead);
    assert!(limited <= now.plus(std::time::Duration::from_secs(3 * 3_600)));
    h.world.jump(2 * 3_600);
    h.wait(2);
    assert_eq!(authority.asked().len(), 3, "nothing is asked while limited");
    authority.answers(Answer::Issue((2027, 6, 1)));
    h.world
        .jump(limited.duration_since(h.world.data().now).as_secs());
    h.wait(2);
    assert_eq!(
        authority.asked().len(),
        4,
        "asked again once the wait is over"
    );
    assert!(matches!(
        domain(&h, "shop.example.com").cert,
        Cert::LetsEncrypt { failing: None, .. }
    ));
    sound(&h);
}

/// Lets Let's Encrypt take over shop.example.com, uploaded certificate and
/// all.
fn use_lets_encrypt(h: &Harness<Sim>) {
    execute(
        h,
        Cmd::UseLetsEncrypt {
            app: "shop".into(),
            host: "shop.example.com".into(),
        },
    )
    .unwrap();
}

#[test]
fn a_certificate_uploaded_while_lets_encrypt_is_asked_stays() {
    for (test, answer) in [
        ("cfg-late-issue", Answer::Issue((2027, 3, 19))),
        ("cfg-late-refusal", Answer::Refuse("no".into())),
    ] {
        let (mut h, authority, dns) = secured(test);
        authority.answers(answer);
        dns.points("shop.example.com", PUBLIC);
        add_domain(&h, "shop.example.com");
        while authority.asked().is_empty() {
            h.wait(1);
        }
        // Asked, and what came of it not taken in yet.
        assert_eq!(domain(&h, "shop.example.com").cert, Cert::None);
        let own = certificate(&["shop.example.com"], "Example Trust CA", (2027, 6, 1));
        execute(&h, upload("shop.example.com", &own)).unwrap();
        h.wait(3);
        assert!(matches!(
            domain(&h, "shop.example.com").cert,
            Cert::Own { .. }
        ));
        assert_eq!(served(&h), [("shop.example.com".to_owned(), own.key)]);
        assert!(
            h.world
                .data()
                .audit
                .iter()
                .all(|entry| entry.action != "issue_certificate"),
            "nothing came of the asking"
        );
    }
}

#[test]
fn a_takeover_that_fails_says_why_and_can_be_tried_again() {
    let (mut h, authority, dns) = secured("cfg-takeover");
    dns.points("shop.example.com", PUBLIC);
    add_domain(&h, "shop.example.com");
    let own = certificate(&["shop.example.com"], "Example Trust CA", (2027, 1, 5));
    execute(&h, upload("shop.example.com", &own)).unwrap();
    h.open(Route::App("shop".into(), AppTab::Domains)).wait(2);
    assert_eq!(domain(&h, "shop.example.com").state, DomainState::Serving);

    authority.answers(Answer::Refuse("CAA forbids Let's Encrypt".into()));
    use_lets_encrypt(&h);
    h.wait(1);
    assert!(
        h.sees("Let's Encrypt was asked to take over") && h.sees("Certificate ends in 16 days"),
        "the end is near, takeover or not: {}",
        h.text()
    );
    sound(&h);
    h.wait(1);
    let failing = domain(&h, "shop.example.com").switch_failing.unwrap();
    assert_eq!(failing.reason, "CAA forbids Let's Encrypt");
    assert!(
        h.sees("Takeover failing")
            && h.sees("The last attempt failed: CAA forbids Let's Encrypt.")
            && h.sees("it ends in 16 days"),
        "{}",
        h.text()
    );
    assert_eq!(served(&h)[0].1, own.key, "the uploaded one stays in use");
    sound(&h);

    authority.answers(Answer::Issue((2027, 3, 19)));
    h.press("Try now").wait(2);
    let taken = domain(&h, "shop.example.com");
    assert!(matches!(taken.cert, Cert::LetsEncrypt { .. }));
    assert_eq!(taken.switch_failing, None);
    assert!(!h.sees("Takeover failing"), "{}", h.text());
    sound(&h);
}

#[test]
fn an_upload_ends_a_takeover_that_fails() {
    let (mut h, authority, dns) = secured("cfg-takeover-ended");
    dns.points("shop.example.com", PUBLIC);
    add_domain(&h, "shop.example.com");
    let own = certificate(&["shop.example.com"], "Example Trust CA", (2027, 6, 1));
    execute(&h, upload("shop.example.com", &own)).unwrap();
    h.open(Route::App("shop".into(), AppTab::Domains)).wait(2);
    authority.answers(Answer::Refuse("no".into()));
    use_lets_encrypt(&h);
    h.wait(2);
    assert!(h.sees("Takeover failing"), "{}", h.text());
    execute(&h, upload("shop.example.com", &own)).unwrap();
    h.wait(1);
    assert_eq!(domain(&h, "shop.example.com").switch_failing, None);
    assert!(!h.sees("Takeover failing"), "{}", h.text());
}

#[test]
fn plain_http_is_sent_to_https_unless_switched_off() {
    let (mut h, _, _) = secured("cfg-to-https");
    add_domain(&h, "shop.example.com");
    let table = || h.world.engine.routes().borrow().clone();
    let shop = |table: &havn_types::routing::RoutingTable| {
        table
            .apps
            .iter()
            .find(|routes| routes.app == "shop")
            .unwrap()
            .to_https
            .clone()
    };
    assert_eq!(shop(&table()), ["shop.example.com"]);
    h.open(Route::App("shop".into(), AppTab::Domains))
        .wait(1)
        .press("Send http to https for shop.example.com")
        .wait(1);
    assert!(!domain(&h, "shop.example.com").to_https);
    assert!(shop(&h.world.engine.routes().borrow()).is_empty());
    sound(&h);
}

#[test]
fn every_settings_page_reads_honestly_after_all_of_that() {
    let mut h = shop_live("cfg-pages");
    add(&mut h, "LOG_LEVEL", "info", false);
    add(&mut h, "TOKEN", "t", true);
    execute(
        &h,
        Cmd::AddDomain {
            app: "shop".into(),
            host: "shop.example.com".into(),
        },
    )
    .unwrap();
    for tab in [AppTab::Variables, AppTab::Domains, AppTab::Runtime] {
        h.open(Route::App("shop".into(), tab));
        assert!(!h.frame().page.missing);
        sound(&h);
    }
    release(&mut h, 2);
    h.wait(12);
    for tab in [AppTab::Variables, AppTab::Domains, AppTab::Runtime] {
        h.open(Route::App("shop".into(), tab));
        sound(&h);
    }
}

#[test]
fn a_shown_secret_is_shown_only_to_the_one_who_asked() {
    let mut h = shop_live("cfg-reveal-one");
    add(&mut h, "MAIL_TOKEN", "s3cr3t-value", true);
    release(&mut h, 1);
    h.wait(12);
    h.press_in("MAIL_TOKEN", "Show").wait(1);
    assert!(h.sees("s3cr3t-value"), "{}", h.text());
    let (_, theirs) = h.world.engine.view(&marin());
    assert!(
        theirs.config.revealed.is_none(),
        "someone else is not shown it"
    );
    assert!(!format!("{theirs:?}").contains("s3cr3t-value"));
    let (_, shared) = h.world.engine.snapshot();
    assert!(!format!("{shared:?}").contains("s3cr3t-value"));
}

#[test]
fn a_key_change_locks_secrets_again_and_they_still_open() {
    let mut h = shop_live("cfg-key-change");
    add(&mut h, "MAIL_TOKEN", "s3cr3t-value", true);
    release(&mut h, 1);
    h.wait(12);
    let before = std::fs::read_to_string(h.world.dir.join("havn.key")).unwrap();
    h.world
        .engine
        .execute(
            &admin(),
            Command::System(havn_ui_contract::data::system::Cmd::ChangeKey),
        )
        .unwrap();
    assert_ne!(
        std::fs::read_to_string(h.world.dir.join("havn.key")).unwrap(),
        before
    );
    let Harness { world, .. } = h;
    // Started again from the files: only the new key is current.
    let mut h = world
        .restart(false)
        .harness(Route::App("shop".into(), AppTab::Variables));
    h.wait(3);
    assert_eq!(
        env_of(&h, "shop-web-r2-0")
            .get("MAIL_TOKEN")
            .map(String::as_str),
        Some("s3cr3t-value")
    );
    h.press_in("MAIL_TOKEN", "Show").wait(1);
    assert!(h.sees("s3cr3t-value"), "{}", h.text());
}

//! An app's settings: variables, domains, and how it runs. Every flow of
//! those three pages, and the things that go wrong on the way.

#![allow(clippy::unwrap_used)]

use std::time::Duration;

use havn_ui_core::Route;
use havn_ui_core::data::apps;
use havn_ui_core::data::config::{
    Access, AppConfig, Cert, Change, Cmd, DnsCredential, DomainState,
};
use havn_ui_core::data::deploys::{self, DeployState};
use havn_ui_core::data::system::{Freeze, When};
use havn_ui_core::data::{Backend, Command, Why};
use havn_ui_core::kit::{Field, FieldKind, Part};
use havn_ui_core::route::AppTab;
use havn_ui_core::screens::variables;
use havn_ui_demo::{Harness, Plan, Report, Scenario, World};

const PEM: &str = "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----";
const KEY: &str = "-----BEGIN PRIVATE KEY-----\nMIIE\n-----END PRIVATE KEY-----";
const MARIN: &str = "Marin changes LOG_LEVEL of booking-api";

fn at(app: &str, tab: AppTab) -> Harness {
    Harness::at(Route::App(app.into(), tab))
}

fn config<'a>(h: &'a Harness, app: &str) -> &'a AppConfig {
    h.world.data.config.of(app).unwrap()
}

fn value(h: &Harness, app: &str, name: &str) -> Option<String> {
    config(h, app)
        .variable(name)
        .map(|variable| variable.value.clone())
}

fn pending(h: &Harness, app: &str) -> Vec<String> {
    config(h, app)
        .staged
        .iter()
        .map(|staged| staged.change.name().to_owned())
        .collect()
}

fn reason(h: &Harness, label: &str) -> String {
    format!(
        "{:?}",
        h.button(label)
            .unwrap_or_else(|| panic!("no button {label}: {}", h.text()))
            .ready
    )
}

/// The field with this label, to look at its help or its value.
fn field(h: &Harness, label: &str) -> Field {
    let frame = h.frame();
    let mut found = None;
    frame.walk(&mut |part| {
        if let Part::Field(field) = part
            && field.label == label
        {
            found = Some(field.clone());
        }
    });
    found.unwrap_or_else(|| panic!("no field {label}: {}", h.text()))
}

fn help(h: &Harness, label: &str) -> String {
    field(h, label).help.unwrap_or_default()
}

fn sound(h: &Harness) {
    let problems = h.problems();
    assert!(
        problems.is_empty(),
        "{}",
        problems
            .iter()
            .map(|p| p.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// Saves a change of one variable as pending, through the form.
fn stage(h: &mut Harness, name: &str, value: &str) {
    h.press_in(name, "Edit")
        .type_into("Value", value)
        .press("Save as pending")
        .wait(1);
}

/// Deploys are frozen from now until Monday morning.
fn freeze(h: &mut Harness) {
    h.world.data.system.freezes.push(Freeze {
        id: 9,
        name: "Weekend".into(),
        when: When::Weekly {
            from_day: 4,
            from_hour: 16,
            to_day: 0,
            to_hour: 7,
        },
    });
    h.wait(1);
}

// ---- variables ----

#[test]
fn a_new_variable_is_pending_until_it_is_released() {
    let mut h = at("booking-api", AppTab::Variables);
    sound(&h);
    h.press("Add a variable")
        .type_into("Name", "FEATURE_WAITLIST")
        .type_into("Value", "on")
        .press("Save as pending");
    assert_eq!(
        h.sent(),
        vec![Command::Config(Cmd::Stage {
            app: "booking-api".into(),
            changes: vec![Change::Set {
                name: "FEATURE_WAITLIST".into(),
                value: "on".into(),
                secret: false
            }]
        })]
    );
    h.wait(1);
    assert!(
        h.sees("Pending changes") && h.sees("new: on"),
        "{}",
        h.text()
    );
    assert_eq!(
        value(&h, "booking-api", "FEATURE_WAITLIST"),
        None,
        "saving changes nothing that runs"
    );
    sound(&h);

    h.press("Release 1 change");
    assert!(h.sent().is_empty(), "asking sends nothing");
    assert!(
        h.sees("Release 1 change to booking-api?") && h.sees("A new release, v15"),
        "{}",
        h.text()
    );
    sound(&h);
    h.press("Release 1 change").wait(1);
    assert!(h.sees("1 change is being released as v15"), "{}", h.text());
    assert_eq!(
        value(&h, "booking-api", "FEATURE_WAITLIST"),
        None,
        "not live before the release is"
    );
    sound(&h);

    h.wait(30);
    assert_eq!(
        value(&h, "booking-api", "FEATURE_WAITLIST").as_deref(),
        Some("on")
    );
    assert_eq!(h.world.data.app("booking-api").unwrap().live, Some(15));
    assert!(!h.sees("Pending changes") && !h.sees("being released"));
    // Nothing was built and no release command ran: it is the same image.
    let deploy = &h.world.data.deploys[0];
    assert!(deploy.source.starts_with("config: FEATURE_WAITLIST"));
    assert_eq!(deploy.state, DeployState::Succeeded);
}

#[test]
fn a_bad_name_is_called_out_at_the_field_and_cannot_be_saved() {
    let mut h = at("booking-api", AppTab::Variables);
    h.press("Add a variable");
    assert!(reason(&h, "Save as pending").contains("Give it a name first"));
    for (name, says) in [
        ("1UP", "cannot start with a digit"),
        ("WITH SPACE", "Letters, digits and underscores only"),
        ("PORT", "PORT is set by Havn itself"),
        ("HAVN_RELEASE", "set by Havn itself"),
        ("LOG_LEVEL", "LOG_LEVEL already exists. Change it with Edit"),
        ("DATABASE_URL", "DATABASE_URL cannot be set here"),
    ] {
        h.type_into("Name", name).type_into("Value", "x");
        assert!(h.sees(says), "{name}: {}", h.text());
        assert!(!h.button("Save as pending").unwrap().is_enabled(), "{name}");
    }
    assert!(h.sent().is_empty());
    h.type_into("Name", "  http_proxy ");
    assert!(
        h.button("Save as pending").unwrap().is_enabled(),
        "lower case is a fine name, and spaces around it are dropped"
    );
}

#[test]
fn an_empty_value_is_fine_for_a_variable_and_refused_for_a_secret() {
    let mut h = at("booking-api", AppTab::Variables);
    h.press("Add a variable").type_into("Name", "BANNER_TEXT");
    assert!(h.button("Save as pending").unwrap().is_enabled());
    assert!(help(&h, "Value").contains("An empty value is allowed"));
    h.type_into("Keep it secret", "true");
    assert!(reason(&h, "Save as pending").contains("A secret needs a value"));
    h.type_into("Keep it secret", "false")
        .press("Save as pending")
        .wait(1);
    assert!(h.sees("new: (empty)"), "{}", h.text());
}

#[test]
fn editing_starts_from_the_value_it_has_and_shows_the_change() {
    let mut h = at("booking-api", AppTab::Variables);
    h.press_in("LOG_LEVEL", "Edit");
    assert!(reason(&h, "Save as pending").contains("That is the value it has now"));
    h.type_into("Value", "debug ");
    assert!(
        help(&h, "Value").contains("starts or ends with a space"),
        "a stray space is pointed out, and kept if meant"
    );
    h.type_into("Value", "debug")
        .press("Save as pending")
        .wait(1);
    assert!(h.sees("info becomes debug"), "{}", h.text());
    assert!(
        h.sees("pending: info becomes debug"),
        "the table shows it against the live value"
    );
    assert_eq!(
        value(&h, "booking-api", "LOG_LEVEL").as_deref(),
        Some("info")
    );

    // Editing again carries on from the pending value, and setting it back
    // to what is live leaves nothing pending.
    h.press_in("LOG_LEVEL", "Edit")
        .type_into("Value", "info")
        .press("Save as pending")
        .wait(1);
    assert!(pending(&h, "booking-api").is_empty(), "{}", h.text());
    assert!(!h.sees("Pending changes"));
}

#[test]
fn removing_is_pending_too_and_can_be_taken_back() {
    let mut h = at("booking-api", AppTab::Variables);
    stage(&mut h, "QUEUE_CONCURRENCY", "8");
    // Removing a variable that is pending as edited leaves one change: the removal.
    h.press_in("QUEUE_CONCURRENCY", "Remove").wait(1);
    assert_eq!(pending(&h, "booking-api"), ["QUEUE_CONCURRENCY"]);
    assert!(h.sees("pending: removed"), "{}", h.text());
    assert!(
        reason(&h, "Remove").contains("already pending")
            || !h.button("Remove").unwrap().is_enabled()
    );
    sound(&h);

    h.press_in("QUEUE_CONCURRENCY", "Take back").wait(1);
    assert!(pending(&h, "booking-api").is_empty());
    assert_eq!(
        value(&h, "booking-api", "QUEUE_CONCURRENCY").as_deref(),
        Some("4")
    );
}

#[test]
fn what_havn_sets_itself_cannot_be_changed_here() {
    let mut h = at("shop", AppTab::Variables);
    assert!(h.sees("set by Havn"));
    h.press_in("NODE_ENV", "Edit");
    let frame = h.frame();
    let mut off = Vec::new();
    frame.walk(&mut |part| {
        if let havn_ui_core::kit::Part::Table(table) = part {
            for row in table.rows.iter().filter(|row| row.key == "DATABASE_URL") {
                for cell in &row.cells {
                    if let havn_ui_core::kit::Cell::Buttons(buttons) = cell {
                        off.extend(
                            buttons.iter().map(|button| {
                                (button.label.clone(), format!("{:?}", button.ready))
                            }),
                        );
                    }
                }
            }
        }
    });
    assert_eq!(off.len(), 2, "{off:?}");
    assert!(
        off.iter()
            .all(|(_, ready)| ready.contains("linked database pg-shop")),
        "{off:?}"
    );

    // And the server refuses it from anywhere else.
    h.act(
        variables::Msg::Remove {
            app: "shop".into(),
            name: "DATABASE_URL".into(),
        }
        .into(),
    )
    .wait(1);
    assert!(
        h.sees("DATABASE_URL cannot be changed here"),
        "{}",
        h.text()
    );
    assert!(pending(&h, "shop").is_empty());
}

#[test]
fn showing_a_secret_is_audited_and_does_not_last() {
    let mut h = at("booking-api", AppTab::Variables);
    assert!(!h.sees("pk_live"), "secrets are not on the page");
    assert!(
        h.world
            .data
            .config
            .of("booking-api")
            .unwrap()
            .variable("PAYMENT_API_KEY")
            .unwrap()
            .value
            .is_empty()
    );
    h.press_in("PAYMENT_API_KEY", "Show").wait(1);
    assert!(
        h.sees("pk_live_51Jx8tRkQ2mVb7") && h.sees("hidden again at 15:58:31"),
        "{}",
        h.text()
    );
    let entry = &h.world.data.audit[0];
    assert_eq!(
        (entry.action.as_str(), entry.target.as_str()),
        ("reveal_secret", "booking-api: PAYMENT_API_KEY")
    );
    assert!(
        !h.sees("https://4f1e@sentry"),
        "one secret shown is one secret shown"
    );
    sound(&h);
    h.wait(31);
    assert!(!h.sees("pk_live"), "{}", h.text());
}

#[test]
fn pasted_env_text_is_read_line_by_line_and_saved_together() {
    let mut h = at("booking-api", AppTab::Variables);
    h.press("Import from .env");
    assert!(reason(&h, "Save 0 as pending").contains("Nothing to save yet"));
    h.type_into(
        "Paste the text",
        "# from staging\nLOG_LEVEL=debug\nexport MAIL_API_KEY=\"abc 123\"\nQUEUE_CONCURRENCY=4\nnonsense\n9LIVES=1\nDATABASE_URL=postgres://x\nNEW_FLAG=\n",
    );
    let text = h.text();
    for says in [
        "replaces the value",
        "new, kept secret: the name looks like one",
        "left out: It already has this value.",
        "left out: There is no = between a name and a value.",
        "left out: A name cannot start with a digit.",
        "left out: DATABASE_URL is set by Havn itself.",
    ] {
        assert!(text.contains(says), "{says}: {text}");
    }
    assert!(
        !text.contains("abc 123"),
        "a value taken for a secret is not echoed"
    );
    sound(&h);
    h.press("Save 3 as pending").wait(1);
    assert_eq!(
        pending(&h, "booking-api"),
        ["LOG_LEVEL", "MAIL_API_KEY", "NEW_FLAG"]
    );
    assert!(
        h.frame().page.title.contains("variables") && !h.sees("Paste the text"),
        "the form closes once saved"
    );

    // A value over several lines keeps them, also when it is changed later.
    h.press("Import from .env")
        .type_into("Paste the text", "QUEUE_CONCURRENCY='4\n5'\nTAIL=1\n");
    h.press("Save 2 as pending").wait(1);
    h.press_in("QUEUE_CONCURRENCY", "Edit");
    let value = field(&h, "Value");
    assert_eq!(
        (value.value.as_str(), value.kind),
        ("4\n5", FieldKind::Area)
    );
    h.press("Cancel");

    // More than fits is refused before it is read.
    h.press("Import from .env")
        .type_into("Paste the text", &"A=1\n".repeat(20_000));
    assert!(h.sees("more than 64 KiB"));
    assert!(!h.button("Save 0 as pending").unwrap().is_enabled());
}

#[test]
fn someone_elses_change_is_seen_before_anything_is_released() {
    let mut h = at("booking-api", AppTab::Variables);
    stage(&mut h, "QUEUE_CONCURRENCY", "8");
    h.sent();
    h.happen(Scenario::Named(MARIN)).wait(20);
    let text = h.text();
    assert!(
        text.contains("Marin J. changed LOG_LEVEL 20 seconds ago"),
        "{text}"
    );
    assert!(text.contains("Your changes are still pending"), "{text}");
    assert!(
        h.button("Release 2 changes").is_none(),
        "no plain release while the other change has not been looked at"
    );
    sound(&h);

    h.press("Show Marin's change");
    assert!(h.sees("info becomes debug, by Marin J."), "{}", h.text());
    h.press("Hide Marin's change");

    h.press("Release both");
    assert!(h.sent().is_empty());
    assert!(
        h.sees("This releases LOG_LEVEL by Marin J. as well"),
        "{}",
        h.text()
    );
    h.press("Release 2 changes").wait(40);
    assert_eq!(
        value(&h, "booking-api", "LOG_LEVEL").as_deref(),
        Some("debug")
    );
    assert_eq!(
        value(&h, "booking-api", "QUEUE_CONCURRENCY").as_deref(),
        Some("8")
    );
    let level = config(&h, "booking-api").variable("LOG_LEVEL").unwrap();
    assert_eq!(level.changed_by, "Marin J.", "each change keeps its author");
}

#[test]
fn a_change_that_lands_while_the_question_is_open_gets_the_release_refused() {
    let mut h = at("booking-api", AppTab::Variables);
    stage(&mut h, "QUEUE_CONCURRENCY", "8");
    h.sent();
    h.press("Release 1 change");
    // Marin saves a change after the question was put, before it is answered.
    h.world.apply(Scenario::Named(MARIN));
    h.press("Release 1 change");
    let sent = h.sent();
    assert!(
        matches!(sent.as_slice(), [Command::Config(Cmd::Release { .. })]),
        "{sent:?}"
    );
    h.wait(1);
    assert!(
        h.sees("Nothing was released"),
        "the server says no: {}",
        h.text()
    );
    assert_eq!(pending(&h, "booking-api").len(), 2);
    assert_eq!(h.world.data.app("booking-api").unwrap().live, Some(14));
    for label in ["Release both", "Show Marin's change", "Drop mine"] {
        assert!(
            h.button(label).is_some_and(|button| button.is_enabled()),
            "{label}: {}",
            h.text()
        );
    }
    sound(&h);

    h.press("Drop mine").wait(1);
    assert_eq!(
        pending(&h, "booking-api"),
        ["LOG_LEVEL"],
        "Marin's change stays pending"
    );
    assert!(
        h.button("Drop mine").is_none() && h.button("Release 1 change").is_some(),
        "{}",
        h.text()
    );
}

#[test]
fn a_pending_change_replaced_by_someone_else_is_said_so() {
    let mut h = at("booking-api", AppTab::Variables);
    stage(&mut h, "LOG_LEVEL", "warn");
    h.happen(Scenario::Named(MARIN)).wait(6);
    let text = h.text();
    assert!(
        text.contains(
            "Marin J. changed LOG_LEVEL 6 seconds ago, replacing your pending change to it"
        ),
        "{text}"
    );
    assert!(
        h.button("Release them").is_some(),
        "there is no \"both\" when nothing pending is mine any more"
    );
    assert!(reason(&h, "Drop mine").contains("None of the pending changes are yours"));
}

#[test]
fn the_question_is_withdrawn_when_the_list_changes_under_it() {
    let mut h = at("booking-api", AppTab::Variables);
    stage(&mut h, "QUEUE_CONCURRENCY", "8");
    h.press("Release 1 change");
    assert!(h.frame().page.dialog.is_some());
    h.happen(Scenario::Named(MARIN));
    assert!(
        h.frame().page.dialog.is_none(),
        "it asked about one change; there are two now"
    );
    assert!(
        h.sees("Marin J. changed LOG_LEVEL just now"),
        "{}",
        h.text()
    );
    // And it does not come back by itself once the list is dealt with.
    h.press("Drop mine").wait(1);
    assert!(h.frame().page.dialog.is_none());
    sound(&h);
}

#[test]
fn replacing_someone_elses_pending_change_is_said_before_and_after() {
    let mut h = at("booking-api", AppTab::Variables);
    h.happen(Scenario::Named(MARIN)).wait(1);
    h.press_in("LOG_LEVEL", "Edit");
    assert_eq!(
        field(&h, "Value").value,
        "debug",
        "editing carries on from what is pending"
    );
    assert!(
        h.sees("Marin J. has a pending change to LOG_LEVEL: info becomes debug. Saving yours takes its place."),
        "{}",
        h.text()
    );
    sound(&h);
    h.type_into("Value", "warn")
        .press("Save as pending")
        .wait(1);
    assert!(
        h.sees("Saved. It took the place of Marin J.'s pending change to LOG_LEVEL."),
        "{}",
        h.text()
    );
    assert_eq!(config(&h, "booking-api").staged[0].by, "Tóra S.");
}

#[test]
fn a_variable_removed_while_its_form_is_open_is_said_so() {
    let mut h = at("booking-api", AppTab::Variables);
    h.press_in("QUEUE_CONCURRENCY", "Edit")
        .type_into("Value", "8");
    let booking = h
        .world
        .data
        .config
        .apps
        .iter_mut()
        .find(|config| config.app == "booking-api")
        .unwrap();
    booking
        .variables
        .retain(|variable| variable.name != "QUEUE_CONCURRENCY");
    h.wait(1);
    assert!(
        h.sees("QUEUE_CONCURRENCY was removed while this form was open. Saving adds it again."),
        "{}",
        h.text()
    );
    sound(&h);
    h.press("Save as pending").wait(1);
    assert!(h.sees("new: 8"), "{}", h.text());
}

#[test]
fn the_value_of_a_pending_secret_stays_with_the_server() {
    let mut h = at("booking-api", AppTab::Variables);
    h.press("Add a variable")
        .type_into("Name", "MAIL_TOKEN")
        .type_into("Keep it secret", "true")
        .type_into("Value", "s3cr3t-value")
        .press("Save as pending")
        .wait(1);
    // What every browser is sent says there is a new secret, not what it is.
    assert!(!format!("{:?}", h.ui.data.config.apps).contains("s3cr3t-value"));
    assert!(
        h.sees("new secret") && !h.sees("s3cr3t-value"),
        "{}",
        h.text()
    );
    assert!(!format!("{:?}", h.ui.data.audit).contains("s3cr3t-value"));

    // Taken back, the server forgets it.
    h.press_in("MAIL_TOKEN", "Take back").wait(1);
    assert!(!h.world.holds_secret("s3cr3t-value"));

    h.press("Add a variable")
        .type_into("Name", "MAIL_TOKEN")
        .type_into("Keep it secret", "true")
        .type_into("Value", "s3cr3t-value")
        .press("Save as pending")
        .wait(1);
    h.press("Release 1 change")
        .press("Release 1 change")
        .wait(30);
    assert!(!format!("{:?}", h.ui.data.config.apps).contains("s3cr3t-value"));
    h.press_in("MAIL_TOKEN", "Show").wait(1);
    assert!(
        h.sees("s3cr3t-value"),
        "released, it can be shown on request: {}",
        h.text()
    );
}

#[test]
fn a_variable_that_is_becoming_a_secret_is_edited_as_one() {
    let mut h = at("shop", AppTab::Variables);
    h.press_in("CURRENCY", "Edit")
        .type_into("Keep it secret", "true")
        .type_into("Value", "EUR")
        .press("Save as pending")
        .wait(1);
    h.press("Release 1 change")
        .press("Release 1 change")
        .wait(1);
    assert!(config(&h, "shop").releasing.is_some(), "{}", h.text());
    h.press_in("CURRENCY", "Edit");
    let shown = |label: &str| field(&h, label).value;
    assert_eq!(shown("Keep it secret"), "true");
    assert_eq!(shown("Value"), "", "not the one that is live in the open");
}

#[test]
fn changes_cannot_be_released_while_a_deploy_runs() {
    let mut h = at("booking-api", AppTab::Variables);
    stage(&mut h, "QUEUE_CONCURRENCY", "8");
    h.happen(Scenario::ColleaguePushes("booking-api".into()))
        .wait(1);
    assert!(reason(&h, "Release 1 change").contains("A deploy of booking-api is running"));
    // Saving more as pending still works meanwhile.
    stage(&mut h, "LOG_LEVEL", "warn");
    assert_eq!(pending(&h, "booking-api").len(), 2);
    h.wait(40);
    assert!(h.button("Release 2 changes").unwrap().is_enabled());
}

#[test]
fn changes_to_an_app_that_runs_wait_for_the_end_of_a_freeze() {
    let mut h = at("shop", AppTab::Variables);
    stage(&mut h, "CURRENCY", "EUR");
    freeze(&mut h);
    assert!(
        reason(&h, "Release 1 change").contains(
            "Deploys are frozen until Mon 21 Dec, 07:00: Weekend. The changes stay pending."
        ),
        "{}",
        reason(&h, "Release 1 change")
    );
    sound(&h);
    // The same when someone else's change is to be released with it.
    let mut h = at("booking-api", AppTab::Variables);
    stage(&mut h, "QUEUE_CONCURRENCY", "8");
    h.happen(Scenario::Named(MARIN)).wait(1);
    assert!(h.button("Release both").unwrap().is_enabled());
    freeze(&mut h);
    assert!(reason(&h, "Release both").contains("Deploys are frozen until"));

    // Storing values for an app that does not run makes no deploy.
    let mut h = at("legacy-export", AppTab::Variables);
    h.press("Add a variable")
        .type_into("Name", "EXPORT_DIR")
        .type_into("Value", "/out")
        .press("Save as pending");
    freeze(&mut h);
    assert!(h.button("Release 1 change").unwrap().is_enabled());
}

#[test]
fn a_release_of_settings_a_second_admin_denies_does_not_go_live() {
    let mut h = at("docs", AppTab::Runtime);
    h.happen(Scenario::NextDeploy(Plan::NeedsApproval));
    h.press_in("web", "Change")
        .type_into("Memory for each replica, in MiB", "256")
        .press("Save")
        .wait(5);
    deny_newest(&mut h);
    assert!(
        h.sees("The new limits of web did not go live"),
        "{}",
        h.text()
    );
    assert!(h.sees("0.25 cores, 128 MiB"), "{}", h.text());

    let mut h = at("shop", AppTab::Variables);
    stage(&mut h, "CURRENCY", "EUR");
    h.happen(Scenario::NextDeploy(Plan::NeedsApproval));
    h.press("Release 1 change")
        .press("Release 1 change")
        .wait(5);
    deny_newest(&mut h);
    assert_eq!(pending(&h, "shop"), ["CURRENCY"]);
    assert!(config(&h, "shop").releasing.is_none());
    assert!(h.sees("It was denied by"), "{}", h.text());
}

/// Says no to the newest deploy, which waits for a second admin.
fn deny_newest(h: &mut Harness) {
    let newest = &h.world.data.deploys[0];
    assert_eq!(newest.state, DeployState::WaitingForApproval);
    let deny = deploys::Cmd::Deny { id: newest.id };
    h.world.submit(9_000, deny.into());
    h.wait(2);
}

#[test]
fn a_release_that_fails_leaves_the_old_values_and_the_changes_pending() {
    let mut h = at("shop", AppTab::Variables);
    stage(&mut h, "CURRENCY", "EUR");
    h.happen(Scenario::NextDeploy(Plan::HealthCheckFails));
    h.press("Release 1 change")
        .press("Release 1 change")
        .wait(30);
    assert_eq!(value(&h, "shop", "CURRENCY").as_deref(), Some("DKK"));
    assert_eq!(pending(&h, "shop"), ["CURRENCY"]);
    assert_eq!(h.world.data.app("shop").unwrap().live, Some(31));
    let text = h.text();
    assert!(
        text.contains("The last release of changes did not go live"),
        "{text}"
    );
    assert!(
        text.contains(
            "shop runs with the old values. What is still wanted of the changes is pending again."
        ),
        "{text}"
    );
    assert!(h.button("See the deploy").is_some());
    sound(&h);
    // Trying again works, and clears the note.
    h.press("Release 1 change")
        .press("Release 1 change")
        .wait(30);
    assert_eq!(value(&h, "shop", "CURRENCY").as_deref(), Some("EUR"));
    assert!(!h.sees("did not go live"));
}

#[test]
fn an_app_too_large_to_run_twice_cannot_take_a_release_of_variables() {
    // reports needs 28 GiB a replica; no server can hold a second one beside
    // the first, and a release starts the new before it stops the old.
    let mut h = at("reports", AppTab::Variables);
    stage(&mut h, "REPORT_LOCALE", "da_DK");
    h.press("Release 1 change")
        .press("Release 1 change")
        .wait(10);
    assert_eq!(
        value(&h, "reports", "REPORT_LOCALE").as_deref(),
        Some("fo_FO")
    );
    assert_eq!(pending(&h, "reports"), ["REPORT_LOCALE"]);
    assert!(h.sees("No server has room for web"), "{}", h.text());
    assert!(
        h.world
            .data
            .cluster
            .of_app("reports")
            .any(|c| c.release == 12),
        "what ran keeps running"
    );
}

#[test]
fn an_app_that_does_not_run_stores_the_values_without_a_release() {
    for (app, when) in [
        ("legacy-export", "is started"),
        ("status-page", "is first deployed"),
    ] {
        let mut h = at(app, AppTab::Variables);
        assert!(
            h.sees(&format!(
                "Changes you release are stored, and used when it {when}"
            )),
            "{}",
            h.text()
        );
        sound(&h);
        h.press("Add a variable")
            .type_into("Name", "EXPORT_DIR")
            .type_into("Value", "/out")
            .press("Save as pending")
            .wait(1);
        h.press("Release 1 change");
        assert!(h.sees("No release is made"), "{}", h.text());
        let deploys = h.world.data.deploys.len();
        h.press("Release 1 change").wait(1);
        assert_eq!(value(&h, app, "EXPORT_DIR").as_deref(), Some("/out"));
        assert_eq!(h.world.data.deploys.len(), deploys);
        assert!(
            h.world.data.app(app).unwrap().stopped || h.world.data.app(app).unwrap().live.is_none()
        );
    }
}

#[test]
fn rolling_back_brings_back_the_variables_of_that_release() {
    let mut h = Harness::at(Route::app("booking-api"));
    h.press_in("13", "Roll back")
        .press("Roll back to v13")
        .wait(30);
    assert_eq!(h.world.data.app("booking-api").unwrap().live, Some(15));
    assert_eq!(
        value(&h, "booking-api", "LOG_LEVEL").as_deref(),
        Some("warn")
    );
    assert_eq!(value(&h, "booking-api", "BOOKING_WINDOW_DAYS"), None);
    assert!(
        value(&h, "booking-api", "DATABASE_URL").is_some(),
        "what Havn sets stays as it is now"
    );

    // Every release is remembered, the rollback too.
    for (version, level) in [(14, "info"), (15, "warn")] {
        h.press_in(&version.to_string(), "Roll back")
            .press(&format!("Roll back to v{version}"))
            .wait(30);
        assert_eq!(
            value(&h, "booking-api", "LOG_LEVEL").as_deref(),
            Some(level),
            "v{version}"
        );
    }
}

#[test]
fn the_server_refuses_what_the_page_would_not_send() {
    let mut h = at("booking-api", AppTab::Variables);
    let refused = |h: &mut Harness, command: Cmd| {
        let before = h.world.data.config.of("booking-api").unwrap().staged.len();
        h.world.data.audit.clear();
        let id = 9_000 + h.world.data.audit.len() as u64;
        havn_ui_core::data::Backend::submit(&mut h.world, id, command.into());
        let events = havn_ui_core::data::Backend::advance(&mut h.world, 1_000);
        assert_eq!(
            h.world.data.config.of("booking-api").unwrap().staged.len(),
            before
        );
        events
            .into_iter()
            .find_map(|event| match event {
                havn_ui_core::data::Event::Done {
                    outcome: Err(refusal),
                    ..
                } => Some(refusal),
                _ => None,
            })
            .expect("a refusal")
    };
    let app = || "booking-api".to_owned();
    let set = |name: &str, value: &str, secret| Change::Set {
        name: name.into(),
        value: value.into(),
        secret,
    };
    assert_eq!(
        refused(
            &mut h,
            Cmd::Release {
                app: app(),
                seen: 0
            }
        )
        .why,
        Why::Invalid,
        "nothing is pending"
    );
    assert_eq!(
        refused(
            &mut h,
            Cmd::Stage {
                app: app(),
                changes: vec![]
            }
        )
        .why,
        Why::Invalid
    );
    assert_eq!(
        refused(
            &mut h,
            Cmd::Stage {
                app: app(),
                changes: vec![set("9X", "1", false)]
            }
        )
        .why,
        Why::Invalid
    );
    assert_eq!(
        refused(
            &mut h,
            Cmd::Stage {
                app: app(),
                changes: vec![set("TOKEN", "", true)]
            }
        )
        .why,
        Why::Invalid
    );
    assert_eq!(
        refused(
            &mut h,
            Cmd::Stage {
                app: app(),
                changes: vec![Change::Remove {
                    name: "NOPE".into()
                }]
            }
        )
        .why,
        Why::Missing
    );
    // One bad line refuses the whole lot: half an import is worse than none.
    assert_eq!(
        refused(
            &mut h,
            Cmd::Stage {
                app: app(),
                changes: vec![set("GOOD", "1", false), set("DATABASE_URL", "x", false)]
            }
        )
        .why,
        Why::Refused
    );
    assert_eq!(
        refused(
            &mut h,
            Cmd::Unstage {
                app: app(),
                name: "LOG_LEVEL".into()
            }
        )
        .why,
        Why::Missing
    );
    assert_eq!(
        refused(&mut h, Cmd::DropMine { app: app() }).why,
        Why::Missing
    );
    assert_eq!(
        refused(
            &mut h,
            Cmd::Reveal {
                app: app(),
                name: "LOG_LEVEL".into()
            }
        )
        .why,
        Why::Invalid
    );
    assert_eq!(
        refused(
            &mut h,
            Cmd::Stage {
                app: "ghost".into(),
                changes: vec![set("A", "1", false)]
            }
        )
        .why,
        Why::Missing
    );
}

// ---- domains ----

#[test]
fn every_state_a_domain_can_be_in_is_on_the_page() {
    let h = at("booking-api", AppTab::Domains);
    let text = h.text();
    for says in [
        "booking-api.apps.example.com",
        "always there",
        "Serving",
        "Points elsewhere",
        "www.booking.example.com answers with 203.0.113.9 (looked",
        "Every address it has must be this server's, 198.51.100.20",
        "Renewal failing",
        "legacy.booking.example.com: its certificate cannot be renewed, for 3 d now. It ends in 12 days, on 31 Dec",
        "only allows another certificate authority",
        "next at 21:40",
        "until 18 Feb (in 61 days)",
    ] {
        assert!(text.contains(says), "{says}:\n{text}");
    }
    sound(&h);
    let reports = at("reports", AppTab::Domains);
    assert!(
        reports.sees("Certificate ends in 21 days") && reports.sees("Yours, from Example Trust CA"),
        "{}",
        reports.text()
    );
    assert!(reports.sees("Havn does not renew it"));
    sound(&reports);
    let shop = at("shop", AppTab::Domains);
    assert!(
        shop.sees("Redirects to shop.example.com"),
        "{}",
        shop.text()
    );
    sound(&shop);
}

#[test]
fn a_new_domain_is_checked_gets_a_certificate_and_serves() {
    let mut h = at("docs", AppTab::Domains);
    h.press("Add a domain");
    assert!(reason(&h, "Add domain").contains("Type a domain name first"));
    h.type_into("Domain", "  Handbook.Example.com ")
        .press("Add domain");
    assert_eq!(
        h.sent(),
        vec![Command::Config(Cmd::AddDomain {
            app: "docs".into(),
            host: "handbook.example.com".into()
        })]
    );
    h.wait(1);
    assert!(
        h.sees("Checking DNS") && h.sees("looking whether it points here"),
        "{}",
        h.text()
    );
    assert!(
        h.button("Add domain").is_none(),
        "the form closes once the domain is added"
    );
    sound(&h);
    h.wait(6);
    assert!(h.sees("Getting a certificate"), "{}", h.text());
    h.wait(5);
    let domain = config(&h, "docs").domain("handbook.example.com").unwrap();
    assert_eq!(domain.state, DomainState::Serving);
    assert!(matches!(
        domain.cert,
        Cert::LetsEncrypt { failing: None, .. }
    ));
    assert!(
        h.sees("until 19 Mar (in 89 days)") || h.sees("in 90 days"),
        "{}",
        h.text()
    );
    sound(&h);
}

#[test]
fn a_domain_that_points_elsewhere_says_so_and_can_be_checked_again() {
    let mut h = at("docs", AppTab::Domains);
    h.happen(Scenario::Named(
        "The next DNS check finds the wrong address",
    ));
    h.press("Add a domain")
        .type_into("Domain", "handbook.example.com")
        .press("Add domain")
        .wait(8);
    assert!(
        h.sees("Points elsewhere") && h.sees("it gets no certificate"),
        "{}",
        h.text()
    );
    assert_eq!(
        config(&h, "docs")
            .domain("handbook.example.com")
            .unwrap()
            .cert,
        Cert::None
    );
    h.press("Check now").wait(1);
    assert!(h.sees("Checking DNS"));
    h.wait(12);
    assert_eq!(
        config(&h, "docs")
            .domain("handbook.example.com")
            .unwrap()
            .state,
        DomainState::Serving
    );
    // The check is a look, not a change: it is not in the audit log.
    assert!(
        !h.world
            .data
            .audit
            .iter()
            .any(|entry| entry.action == "check_domain")
    );
}

/// A CDN answers for the name, or its record is changed later: with a
/// certificate of one's own Havn has nothing left to look up.
#[test]
fn a_certificate_of_ones_own_ends_the_wait_for_a_name_that_points_elsewhere() {
    let mut h = at("docs", AppTab::Domains);
    h.happen(Scenario::Named(
        "The next DNS check finds the wrong address",
    ));
    h.press("Add a domain")
        .type_into("Domain", "handbook.example.com")
        .press("Add domain")
        .wait(8);
    assert!(h.sees("Points elsewhere"), "{}", h.text());
    h.press("Upload a certificate")
        .type_into("For the domain", "handbook.example.com")
        .type_into("Certificate", PEM)
        .type_into("Private key", KEY)
        .press("Store certificate")
        .wait(1);
    assert!(h.sees("Yours, from Example Trust CA"), "{}", h.text());
    assert!(!h.sees("Points elsewhere"), "{}", h.text());
    assert!(!h.sees("it gets no certificate"), "{}", h.text());
    sound(&h);
}

#[test]
fn a_name_that_cannot_be_added_is_refused_at_the_field() {
    let mut h = at("docs", AppTab::Domains);
    h.press("Add a domain");
    for (typed, says) in [
        ("https://handbook.example.com", "leave out https://"),
        ("handbook", "at least two parts"),
        ("hand book.example.com", "letters, digits or dashes"),
        ("192.168.1.10", "That is an address, not a name"),
        ("x.apps.example.com", "are given out by Havn"),
        (
            "docs.example.com",
            "docs.example.com is already a domain of this app",
        ),
        (
            "shop.example.com",
            "shop.example.com belongs to shop. Remove it there first",
        ),
        ("a.*.example.com", "A wildcard can only be the first part"),
    ] {
        h.type_into("Domain", typed);
        assert!(h.sees(says), "{typed}: {}", h.text());
        assert!(
            reason(&h, "Add domain").contains("Fix the name first"),
            "{typed}"
        );
    }
    assert!(h.sent().is_empty());

    // Taken by another app between typing and sending: the server says so, at the field.
    h.type_into("Domain", "handbook.example.com");
    let theirs = Cmd::AddDomain {
        app: "shop".into(),
        host: "handbook.example.com".into(),
    };
    havn_ui_core::data::Backend::submit(&mut h.world, 9_001, theirs.into());
    h.press("Add domain").wait(1);
    assert!(
        h.sees("handbook.example.com belongs to shop"),
        "{}",
        h.text()
    );
    assert!(config(&h, "docs").domain("handbook.example.com").is_none());
}

#[test]
fn removing_a_domain_asks_and_says_what_goes_with_it() {
    let mut h = at("shop", AppTab::Domains);
    h.press_in("shop.example.com", "Remove");
    assert!(h.sent().is_empty());
    let text = h.text();
    assert!(
        text.contains("Remove shop.example.com from shop?"),
        "{text}"
    );
    assert!(
        text.contains("Visitors of shop.example.com get an error"),
        "{text}"
    );
    assert!(
        text.contains("Removed with it: www.shop.example.com to shop.example.com"),
        "{text}"
    );
    assert!(
        text.contains("Kept until it ends on 5 Feb, and no longer renewed"),
        "{text}"
    );
    sound(&h);
    h.press("Cancel");
    assert!(config(&h, "shop").domain("shop.example.com").is_some());

    h.press_in("shop.example.com", "Remove")
        .press("Remove domain")
        .wait(1);
    assert!(config(&h, "shop").domain("shop.example.com").is_none());
    assert!(
        config(&h, "shop").redirects.is_empty(),
        "a redirect to a name that is gone goes with it"
    );

    // The last one: the default address stays, and the question says so.
    h.press_in("www.shop.example.com", "Remove");
    assert!(
        h.sees("It is the last name of your own") && h.sees("shop.apps.example.com"),
        "{}",
        h.text()
    );
    h.press("Remove domain").wait(1);
    assert!(config(&h, "shop").domains.is_empty());
    assert!(h.sees("shop.apps.example.com") && h.sees("Only the address Havn gives every app"));
    assert!(reason(&h, "Upload a certificate").contains("add a domain first"));
    assert!(reason(&h, "Add a redirect").contains("no domain of your own"));
    sound(&h);
}

#[test]
fn a_freed_domain_can_go_to_another_app() {
    let mut h = at("docs", AppTab::Domains);
    h.happen(Scenario::ColleagueDeletes("shop".into())).wait(2);
    h.press("Add a domain")
        .type_into("Domain", "shop.example.com");
    assert!(h.button("Add domain").unwrap().is_enabled(), "{}", h.text());
}

#[test]
fn redirects_send_one_name_to_another_and_never_in_a_chain() {
    let mut h = at("booking-api", AppTab::Domains);
    h.press("Add a redirect")
        .type_into("From", "legacy.booking.example.com")
        .type_into("To", "booking.example.com");
    sound(&h);
    h.press("Add redirect").wait(1);
    assert!(
        h.sees("Visitors of legacy.booking.example.com are now sent to booking.example.com"),
        "{}",
        h.text()
    );
    assert_eq!(config(&h, "booking-api").redirects.len(), 1);
    assert!(
        h.button("Add redirect").is_none(),
        "the form closes once the redirect is added"
    );

    // What is redirected to cannot itself redirect, so it is not offered.
    h.press("Add a redirect");
    let frame = h.frame();
    let mut froms = Vec::new();
    frame.walk(&mut |part| {
        if let havn_ui_core::kit::Part::Field(field) = part
            && field.label == "From"
            && let havn_ui_core::kit::FieldKind::Select(options) = &field.kind
        {
            froms = options.iter().map(|(value, _)| value.clone()).collect();
        }
    });
    assert_eq!(froms, ["www.booking.example.com"]);
    // And the server holds the same line for a request that gets past the page.
    let chain = Cmd::AddRedirect {
        app: "booking-api".into(),
        from: "booking.example.com".into(),
        to: "www.booking.example.com".into(),
    };
    havn_ui_core::data::Backend::submit(&mut h.world, 9_002, chain.into());
    let refused = havn_ui_core::data::Backend::advance(&mut h.world, 1_000).into_iter().any(
        |event| matches!(event, havn_ui_core::data::Event::Done { outcome: Err(refusal), .. } if refusal.why == Why::Refused),
    );
    assert!(
        refused,
        "a redirect to a name that redirects, or from one that is redirected to, makes a chain"
    );
    assert_eq!(config(&h, "booking-api").redirects.len(), 1);
}

#[test]
fn a_wildcard_is_not_offered_to_redirect_to_and_refused() {
    let mut h = at("docs", AppTab::Domains);
    h.press("Add a domain")
        .type_into("Domain", "*.docs.example.com")
        .press("Add domain")
        .wait(1)
        .press("Add a redirect");
    let FieldKind::Select(offered) = field(&h, "To").kind else {
        panic!("not a choice");
    };
    let offered: Vec<String> = offered.into_iter().map(|(value, _)| value).collect();
    assert_eq!(offered, ["docs.apps.example.com"]);
    // And the server refuses it for a request that gets past the page.
    let to_wildcard = Cmd::AddRedirect {
        app: "docs".into(),
        from: "docs.example.com".into(),
        to: "*.docs.example.com".into(),
    };
    havn_ui_core::data::Backend::submit(&mut h.world, 9_002, to_wildcard.into());
    let refused = havn_ui_core::data::Backend::advance(&mut h.world, 1_000).into_iter().any(
        |event| matches!(event, havn_ui_core::data::Event::Done { outcome: Err(refusal), .. } if refusal.message == "*.docs.example.com is a wildcard, not one address visitors can be sent to."),
    );
    assert!(refused);
}

#[test]
fn a_wildcard_needs_a_dns_credential_that_the_provider_accepts() {
    let mut h = at("booking-api", AppTab::Domains);
    h.press("Add a domain")
        .type_into("Domain", "*.booking.example.com");
    assert!(help(&h, "Domain").contains("A wildcard covers every name under it"));
    h.press("Add domain").wait(1);
    assert!(
        h.sees("Needs a DNS credential") && h.sees("cannot be proven by a web request"),
        "{}",
        h.text()
    );
    sound(&h);

    h.happen(Scenario::Named(
        "The DNS provider rejects the next credential",
    ));
    h.press("Set the credential");
    assert!(reason(&h, "Save credential").contains("Paste the provider's API token first"));
    h.type_into("DNS provider", "deSEC")
        .type_into("API token", "tok_bad")
        .press("Save credential")
        .wait(1);
    assert!(h.sees("deSEC: being tried"), "{}", h.text());
    sound(&h);
    h.wait(2);
    let text = h.text();
    assert!(text.contains("DNS credential rejected"), "{text}");
    assert!(text.contains("deSEC: rejected. it answered 403"), "{text}");
    assert!(
        !h.world
            .data
            .audit
            .iter()
            .any(|entry| entry.target.contains("tok_bad")),
        "the token is in no log"
    );
    sound(&h);

    h.press("Replace the credential")
        .type_into("API token", "tok_good")
        .press("Save credential")
        .wait(3);
    assert!(matches!(
        config(&h, "booking-api").dns,
        DnsCredential::Accepted { .. }
    ));
    assert!(h.sees("deSEC: accepted"));
    h.wait(5);
    assert_eq!(
        config(&h, "booking-api")
            .domain("*.booking.example.com")
            .unwrap()
            .state,
        DomainState::Serving
    );
    // The next wildcard needs nothing more.
    h.press("Add a domain")
        .type_into("Domain", "*.partners.example.com")
        .press("Add domain")
        .wait(6);
    assert_eq!(
        config(&h, "booking-api")
            .domain("*.partners.example.com")
            .unwrap()
            .state,
        DomainState::Serving
    );
}

#[test]
fn a_certificate_of_ones_own_is_checked_before_it_is_stored() {
    let mut h = at("docs", AppTab::Domains);
    h.press("Upload a certificate");
    assert!(
        reason(&h, "Store certificate").contains("Paste the certificate and its private key first")
    );
    h.type_into("Certificate", "hello")
        .type_into("Private key", KEY);
    assert!(h.sees("This does not look like a certificate in PEM form"));
    assert!(reason(&h, "Store certificate").contains("Fix what is marked above first"));
    h.type_into("Certificate", PEM);

    for (fault, says) in [
        (
            "The next uploaded certificate has the wrong key",
            "The private key does not belong to this certificate. Nothing was changed.",
        ),
        (
            "The next uploaded certificate is for another domain",
            "does not cover docs.example.com. Nothing was changed.",
        ),
    ] {
        h.happen(Scenario::Named(fault))
            .press("Store certificate")
            .wait(1);
        assert!(h.sees(says), "{}", h.text());
        assert!(matches!(
            config(&h, "docs").domain("docs.example.com").unwrap().cert,
            Cert::LetsEncrypt { .. }
        ));
        sound(&h);
    }

    h.happen(Scenario::Named(
        "The next uploaded certificate ends in 12 days",
    ))
    .press("Store certificate")
    .wait(1);
    let text = h.text();
    assert!(text.contains("Yours, from Example Trust CA"), "{text}");
    assert!(text.contains("Certificate ends in 12 days"), "{text}");
    assert!(text.contains("That is soon"), "{text}");
    assert!(
        !text.contains("Private key"),
        "the form closes, and the key is never shown again"
    );
    assert!(
        !h.world
            .data
            .audit
            .iter()
            .any(|entry| entry.target.contains("BEGIN"))
    );
    sound(&h);
}

#[test]
fn lets_encrypt_can_take_over_from_an_uploaded_certificate() {
    let mut h = at("reports", AppTab::Domains);
    h.press("Let Let's Encrypt take over");
    assert!(h.sent().is_empty());
    assert!(
        h.sees("Your certificate, until the new one has arrived") && h.sees("Havn keeps no copy"),
        "{}",
        h.text()
    );
    h.press("Use Let's Encrypt").wait(1);
    assert!(h.sees("Let's Encrypt is taking over"), "{}", h.text());
    assert!(
        matches!(
            config(&h, "reports")
                .domain("reports.example.com")
                .unwrap()
                .cert,
            Cert::Own { .. }
        ),
        "still in use"
    );
    sound(&h);
    h.wait(5);
    assert!(matches!(
        config(&h, "reports")
            .domain("reports.example.com")
            .unwrap()
            .cert,
        Cert::LetsEncrypt { .. }
    ));
    assert!(!h.sees("Certificate ends in 21 days"));
}

#[test]
fn lets_encrypt_takes_over_a_name_that_was_still_being_looked_up() {
    let mut h = at("docs", AppTab::Domains);
    let (app, host) = ("docs".to_owned(), "new.docs.example.com".to_owned());
    for command in [
        Cmd::AddDomain {
            app: app.clone(),
            host: host.clone(),
        },
        Cmd::UploadCertificate {
            app: app.clone(),
            host: host.clone(),
            certificate: PEM.into(),
            key: KEY.into(),
        },
        Cmd::UseLetsEncrypt { app, host },
    ] {
        havn_ui_core::data::Backend::submit(&mut h.world, 9_003, command.into());
    }
    h.wait(15);
    let domain = config(&h, "docs").domain("new.docs.example.com").unwrap();
    assert!(matches!(domain.cert, Cert::LetsEncrypt { .. }));
    assert!(!domain.switching);
}

#[test]
fn a_good_certificate_is_replaced_only_after_a_word_on_the_limits() {
    let mut h = at("docs", AppTab::Domains);
    let days = |h: &Harness| match config(h, "docs").domain("docs.example.com").unwrap().cert {
        Cert::LetsEncrypt { expires, .. } => {
            (expires.as_millis() - h.world.now().as_millis()) / 86_400_000
        }
        _ => panic!("{}", h.text()),
    };
    let before = days(&h);
    h.press_in("docs.example.com", "Get a new certificate");
    assert!(h.sent().is_empty());
    assert!(
        h.sees("Get a new certificate for docs.example.com?")
            && h.sees("at most 5 certificates a week for the same name"),
        "{}",
        h.text()
    );
    sound(&h);
    h.press("Get a new certificate").wait(1);
    assert_eq!(
        h.sent(),
        vec![Command::Config(Cmd::Renew {
            app: "docs".into(),
            host: "docs.example.com".into()
        })]
    );
    assert!(days(&h) > before, "{before} days before");

    h.happen(Scenario::Named(
        "Let's Encrypt stops issuing for 37 minutes",
    ))
    .wait(1);
    assert!(
        reason(&h, "Get a new certificate").contains("Let's Encrypt is not issuing"),
        "{}",
        h.text()
    );

    // Where one fails already, its notice has "Try now".
    let booking = at("booking-api", AppTab::Domains);
    let rows = booking.text();
    let row = rows
        .lines()
        .find(|line| line.contains("legacy.booking.example.com") && line.contains("Remove"));
    assert!(
        !row.unwrap_or_default().contains("Get a new certificate"),
        "{rows}"
    );
}

#[test]
fn a_failing_renewal_can_be_tried_again_and_stops_failing_once_the_cause_is_gone() {
    let mut h = at("booking-api", AppTab::Domains);
    h.press("Try now").wait(1);
    assert!(h.sees("Let's Encrypt refused again"), "{}", h.text());
    assert!(
        h.sees("Renewal failing") && h.sees("next at 20 Dec, 03:58"),
        "the next try moves on: {}",
        h.text()
    );

    h.happen(Scenario::Named(
        "The CAA record of legacy.booking is corrected",
    ))
    .press("Try now")
    .wait(1);
    assert!(
        h.sees("Renewed. legacy.booking.example.com is good until 19 Mar"),
        "{}",
        h.text()
    );
    assert!(!h.sees("Renewal failing"));
    sound(&h);
}

#[test]
fn a_certificate_that_ran_out_is_called_expired() {
    let mut h = at("booking-api", AppTab::Domains);
    let past = h.world.now().minus(Duration::from_secs(3_600));
    let booking = h
        .world
        .data
        .config
        .apps
        .iter_mut()
        .find(|config| config.app == "booking-api")
        .unwrap();
    if let Cert::LetsEncrypt { expires, .. } = &mut booking.domains[1].cert {
        *expires = past;
    }
    h.wait(1);
    assert!(
        h.sees("Certificate expired")
            && h.sees("Browsers show visitors a warning instead of the page"),
        "{}",
        h.text()
    );
    assert!(
        h.sees("only allows another certificate authority") && h.sees("next at 21:40"),
        "why it was not renewed is still said: {}",
        h.text()
    );
    sound(&h);

    h.happen(Scenario::Named(
        "The CAA record of legacy.booking is corrected",
    ))
    .press("Try now")
    .wait(1);
    assert!(!h.sees("Certificate expired"), "{}", h.text());
    sound(&h);
}

#[test]
fn when_lets_encrypt_stops_issuing_new_names_wait_and_serving_ones_are_untouched() {
    let mut h = at("docs", AppTab::Domains);
    h.happen(Scenario::Named(
        "Let's Encrypt stops issuing for 37 minutes",
    ))
    .wait(1);
    assert!(
        h.sees("Let's Encrypt is not issuing certificates until 16:35"),
        "{}",
        h.text()
    );
    assert!(h.sees("Names that already serve are not affected"));
    h.press("Add a domain")
        .type_into("Domain", "handbook.example.com")
        .press("Add domain")
        .wait(15);
    assert!(
        h.sees("Waiting for Let's Encrypt") && h.sees("Havn asks again then"),
        "{}",
        h.text()
    );
    assert_eq!(
        config(&h, "docs").domain("docs.example.com").unwrap().state,
        DomainState::Serving
    );
    sound(&h);
    h.wait(37 * 60);
    assert_eq!(
        config(&h, "docs")
            .domain("handbook.example.com")
            .unwrap()
            .state,
        DomainState::Serving
    );
    assert!(!h.sees("is not issuing"));
}

// ---- how it runs ----

#[test]
fn the_bounds_are_what_the_stepper_on_the_overview_obeys() {
    let mut h = at("shop", AppTab::Runtime);
    sound(&h);
    h.press_in("web", "Change");
    assert!(reason(&h, "Save").contains("Nothing is changed yet"));
    h.type_into("Most replicas", "2");
    // It runs three: a most of two stops one, so the page asks first.
    h.press("Save");
    assert!(h.sent().is_empty());
    assert!(h.sees("1 of its 3 replicas stop at once"), "{}", h.text());
    sound(&h);
    h.press("Save").wait(6);
    let web = &h.world.data.app("shop").unwrap().processes[0];
    assert_eq!((web.min, web.max, web.replicas), (1, 2, 2));
    assert_eq!(h.world.data.cluster.of_app("shop").count(), 2);
    assert!(
        h.world
            .data
            .deploys
            .iter()
            .all(|deploy| deploy.app != "shop" || !deploy.source.starts_with("config")),
        "bounds alone need no release"
    );

    h.open(Route::app("shop"));
    assert!(reason(&h, "More").contains("2 is the most allowed"));
}

#[test]
fn bounds_that_make_no_sense_cannot_be_saved() {
    let mut h = at("shop", AppTab::Runtime);
    h.press_in("web", "Change");
    for (field, typed, says) in [
        (
            "Fewest replicas",
            "0",
            "At least 1. To run nothing, stop the app.",
        ),
        ("Fewest replicas", "9", "Not below the fewest, 9."),
        ("Fewest replicas", "two", "A whole number."),
        ("Most replicas", "51", "At most 50."),
        (
            "CPU for each replica, in cores",
            "0",
            "A number of cores from 0.05 to 16",
        ),
        (
            "CPU for each replica, in cores",
            "NaN",
            "A number of cores from 0.05 to 16",
        ),
        (
            "Memory for each replica, in MiB",
            "8",
            "A whole number of MiB from 32 to 65536",
        ),
        (
            "Memory for each replica, in MiB",
            "99999999999999999999",
            "A whole number of MiB from 32 to 65536",
        ),
    ] {
        h.press("Cancel")
            .press_in("web", "Change")
            .type_into(field, typed);
        assert!(h.sees(says), "{field} = {typed}: {}", h.text());
        assert!(
            reason(&h, "Save").contains("Fix what is marked above first"),
            "{field} = {typed}"
        );
        sound(&h);
    }
    assert!(h.sent().is_empty());
}

#[test]
fn raising_the_fewest_above_what_runs_starts_replicas_after_asking() {
    let mut h = at("docs", AppTab::Runtime);
    h.press_in("web", "Change")
        .type_into("Fewest replicas", "2")
        .press("Save");
    assert!(
        h.sees("1 more replica is started at once: web runs 1 now, and the fewest becomes 2"),
        "{}",
        h.text()
    );
    h.press("Save").wait(6);
    assert_eq!(h.world.data.cluster.of_app("docs").count(), 2);
}

#[test]
fn a_memory_limit_below_what_it_uses_is_asked_about_first() {
    let mut h = at("booking-api", AppTab::Runtime);
    h.press_in("worker", "Change")
        .type_into("Memory for each replica, in MiB", "64")
        .press("Save");
    assert!(h.sent().is_empty());
    assert!(
        h.sees("worker uses up to") && h.sees("killed as soon as they reach it"),
        "{}",
        h.text()
    );
    h.press("Cancel");
    assert_eq!(
        h.world.data.app("booking-api").unwrap().processes[1]
            .memory
            .bytes(),
        256 * 1024 * 1024
    );
}

#[test]
fn new_limits_come_with_new_replicas_as_a_release() {
    let mut h = at("docs", AppTab::Runtime);
    h.press_in("web", "Change")
        .type_into("Memory for each replica, in MiB", "256")
        .type_into("CPU for each replica, in cores", "0.5")
        .press("Save");
    assert!(matches!(
        h.sent().as_slice(),
        [Command::Config(Cmd::SetProcess {
            cpu_millis: 500,
            memory_mib: 256,
            ..
        })]
    ));
    h.wait(1);
    assert!(h.sees("0.50 cores, 256 MiB"), "{}", h.text());
    assert!(h.world.data.deploys[0].source == "config: limits of web");
    h.wait(30);
    let containers: Vec<_> = h.world.data.cluster.of_app("docs").collect();
    assert_eq!(containers.len(), 1);
    assert_eq!(containers[0].memory_limit.bytes(), 256 * 1024 * 1024);
    assert_eq!(containers[0].release, 23);
}

/// The processes of `app`, and what each runs.
fn processes(h: &Harness, app: &str) -> Vec<(String, String)> {
    let found = h.world.data.app(app).unwrap();
    let pair = |p: &apps::Process| (p.name.clone(), p.command.clone());
    found.processes.iter().map(pair).collect()
}

#[test]
fn a_process_is_added_changed_and_removed_on_the_page() {
    let mut h = at("docs", AppTab::Runtime);
    let before = processes(&h, "docs");
    h.press("Add a process");
    assert!(reason(&h, "Add").contains("Give it a name first."));
    h.type_into("Name", "Mail Worker");
    assert!(!h.button("Add").unwrap().is_enabled());
    h.type_into("Name", "web");
    assert!(reason(&h, "Add").contains("docs already has a process called web."));
    h.type_into("Name", "worker");
    assert!(reason(&h, "Add").contains("Say what worker runs, such as bin/worker."));
    h.type_into("Runs", "bin/worker").press("Add");
    let app = || "docs".to_owned();
    assert_eq!(
        h.sent(),
        [Command::Config(Cmd::AddProcess {
            app: app(),
            process: "worker".into(),
            command: "bin/worker".into(),
        })]
    );
    h.wait(1);
    assert!(h.button("Add").is_none(), "the form is closed");
    assert!(reason(&h, "Remove").contains("A deploy of docs is running."));
    h.wait(30);
    let on = |h: &Harness, process: &str| h.world.data.cluster.of_process("docs", process).count();
    assert_eq!((on(&h, "web"), on(&h, "worker")), (1, 1));
    sound(&h);

    h.press_in("worker", "Change command");
    assert!(reason(&h, "Save").contains("Nothing is changed yet."));
    h.type_into("Runs", "bin/other").press("Save").wait(30);
    let worker = h.world.data.cluster.of_process("docs", "worker").next();
    assert_eq!(worker.unwrap().command, "bin/other");

    h.press_in("worker", "Remove");
    assert!(h.sees("Remove worker from docs?"), "{}", h.text());
    h.press("Remove the process").wait(30);
    assert_eq!((on(&h, "web"), on(&h, "worker")), (1, 0));
    assert_eq!(processes(&h, "docs"), before);
    sound(&h);
}

#[test]
fn a_new_process_whose_release_fails_is_taken_away_again() {
    let mut h = at("docs", AppTab::Runtime);
    let before = processes(&h, "docs");
    h.happen(Scenario::NextDeploy(Plan::HealthCheckFails));
    h.press("Add a process")
        .type_into("Name", "worker")
        .type_into("Runs", "bin/worker")
        .press("Add")
        .wait(20);
    assert!(
        h.sees("The new process worker did not go live. It is taken away again"),
        "{}",
        h.text()
    );
    assert_eq!(processes(&h, "docs"), before);
    assert_eq!(h.world.data.cluster.of_process("docs", "worker").count(), 0);
    sound(&h);
}

#[test]
fn a_new_app_shows_what_its_first_deploy_will_run() {
    let mut h = Harness::at(Route::Apps);
    h.press("New app")
        .type_into("Name", "mailer")
        .press("Create app")
        .wait(1)
        .open(Route::App("mailer".into(), AppTab::Runtime));
    assert!(h.sees("the image's own command"), "{}", h.text());
    h.press_in("web", "Change command")
        .type_into("Runs", "bin/mailer")
        .press("Save")
        .wait(1);
    assert!(
        h.sees("Saved. mailer is not running, so the command applies when it next starts."),
        "{}",
        h.text()
    );
    assert!(
        h.world
            .data
            .deploys
            .iter()
            .all(|deploy| deploy.app != "mailer")
    );
    sound(&h);
}

#[test]
fn more_memory_than_any_server_has_free_is_refused_and_nothing_changes() {
    let mut h = at("reports", AppTab::Runtime);
    h.press_in("web", "Change")
        .type_into("Memory for each replica, in MiB", "40960")
        .press("Save")
        .wait(1);
    let text = h.text();
    assert!(
        text.contains("No server has room for a web replica of 40 GiB beside the ones that run"),
        "{text}"
    );
    assert!(text.contains("Nothing was changed"), "{text}");
    assert!(
        h.sees("Most replicas"),
        "the form stays open with what was typed"
    );
    assert_eq!(
        h.world.data.app("reports").unwrap().processes[0]
            .memory
            .bytes(),
        28 * 1024 * 1024 * 1024
    );
    sound(&h);
}

#[test]
fn limits_whose_release_fails_go_back_to_what_runs() {
    let mut h = at("docs", AppTab::Runtime);
    h.happen(Scenario::NextDeploy(Plan::HealthCheckFails));
    h.press_in("web", "Change")
        .type_into("Memory for each replica, in MiB", "256")
        .press("Save")
        .wait(1);
    assert!(h.sees("0.25 cores, 256 MiB"), "{}", h.text());
    h.wait(20);
    let text = h.text();
    assert!(
        text.contains("The new limits of web did not go live"),
        "{text}"
    );
    assert!(
        text.contains("0.25 cores, 128 MiB"),
        "the table does not show limits no replica has: {text}"
    );
    assert!(
        h.world
            .data
            .cluster
            .of_app("docs")
            .all(|c| c.memory_limit.bytes() == 128 * 1024 * 1024)
    );
    assert!(h.button("See the deploy").is_some());
    sound(&h);
    // Saving again clears the note and, this time, goes through.
    h.press_in("web", "Change")
        .type_into("Memory for each replica, in MiB", "256")
        .press("Save")
        .wait(30);
    assert!(!h.sees("did not go live"));
    assert!(
        h.world
            .data
            .cluster
            .of_app("docs")
            .all(|c| c.memory_limit.bytes() == 256 * 1024 * 1024)
    );
}

#[test]
fn a_deploy_behind_cancelled_limits_does_not_get_them() {
    let mut h = at("docs", AppTab::Runtime);
    h.press_in("web", "Change")
        .type_into("Memory for each replica, in MiB", "256")
        .press("Save")
        .wait(1);
    let cancel = deploys::Cmd::Cancel {
        id: h.world.data.deploys[0].id,
    };
    let live = h.world.data.app("docs").unwrap().live.unwrap();
    let back = apps::Cmd::Rollback {
        app: "docs".into(),
        to: live - 1,
    };
    // Both arrive in the same moment, and going back starts at once.
    h.world.submit(9_000, Command::Deploys(cancel));
    h.world.submit(9_001, Command::Apps(back));
    h.wait(30);
    let deploy = &h.world.data.deploys[0];
    assert_eq!(deploy.state, DeployState::Succeeded);
    let mut containers = h.world.data.cluster.of_app("docs");
    assert!(containers.all(|c| c.memory_limit.bytes() == 128 * 1024 * 1024));
}

#[test]
fn settings_changed_by_someone_else_while_a_form_is_open_are_pointed_out() {
    let mut h = at("shop", AppTab::Runtime);
    h.press_in("web", "Change").type_into("Most replicas", "8");
    h.world
        .data
        .apps
        .iter_mut()
        .find(|app| app.name == "shop")
        .unwrap()
        .processes[0]
        .max = 4;
    h.wait(1);
    assert!(
        h.sees(
            "web was changed by someone else while this form was open. It is now 1 to 4 replicas"
        ),
        "{}",
        h.text()
    );
    sound(&h);

    let mut h = at("shop", AppTab::Runtime);
    h.press("Change checks").type_into("Path to ask", "/up");
    h.world
        .data
        .config
        .apps
        .iter_mut()
        .find(|config| config.app == "shop")
        .unwrap()
        .health
        .interval = 20;
    h.wait(1);
    assert!(h.sees("The checks were changed by someone else while this form was open. They now ask / every 20 s"), "{}", h.text());
    sound(&h);
}

#[test]
fn limits_wait_for_a_running_deploy_and_bounds_do_not() {
    let mut h = at("shop", AppTab::Runtime);
    h.happen(Scenario::ColleaguePushes("shop".into())).wait(1);
    h.press_in("web", "Change")
        .type_into("Memory for each replica, in MiB", "1024");
    assert!(
        reason(&h, "Save")
            .contains("A deploy of shop is running. Limits can change once it is done")
    );
    h.type_into("Memory for each replica, in MiB", "768")
        .type_into("Most replicas", "8");
    assert!(h.button("Save").unwrap().is_enabled());
    assert!(reason(&h, "Delete shop").contains("A deploy of shop is running. Cancel it first"));
}

#[test]
fn limits_wait_for_the_end_of_a_freeze_and_bounds_do_not() {
    let mut h = at("shop", AppTab::Runtime);
    freeze(&mut h);
    h.press_in("web", "Change")
        .type_into("Memory for each replica, in MiB", "1024");
    assert!(
        reason(&h, "Save").contains(
            "Deploys are frozen until Mon 21 Dec, 07:00: Weekend. The bounds can change now."
        ),
        "{}",
        reason(&h, "Save")
    );
    sound(&h);
    h.type_into("Memory for each replica, in MiB", "768")
        .type_into("Most replicas", "8");
    assert!(h.button("Save").unwrap().is_enabled());
}

#[test]
fn the_advisor_applies_by_itself_only_where_switched_on() {
    let mut h = at("booking-api", AppTab::Runtime);
    assert_eq!(config(&h, "booking-api").advisor_applies, ["web"]);
    assert!(h.sees("It changes replicas between 1 and 6"));
    h.press("worker: the advisor applies its advice by itself")
        .wait(1);
    assert_eq!(config(&h, "booking-api").advisor_applies, ["web", "worker"]);
    h.press("web: the advisor applies its advice by itself")
        .wait(1);
    assert_eq!(config(&h, "booking-api").advisor_applies, ["worker"]);
    sound(&h);
}

#[test]
fn health_checks_are_changed_as_a_whole_and_checked_as_typed() {
    let mut h = at("shop", AppTab::Runtime);
    h.press("Change checks");
    assert!(reason(&h, "Save").contains("Nothing is changed yet"));
    h.type_into("Seconds to answer", "10");
    assert!(h.sees("Shorter than the time between checks"));
    h.type_into("Seconds to answer", "soon");
    assert!(h.sees("A whole number."));
    h.type_into("Seconds to answer", "2")
        .type_into("Path to ask", "health");
    assert!(h.sees("A path starts with /."));
    assert!(reason(&h, "Save").contains("Fix what is marked above first"));
    h.type_into("Path to ask", "/up")
        .type_into("Seconds to finish requests when stopped", "0");
    assert!(
        help(&h, "Seconds to finish requests when stopped").contains("0 stops a replica at once")
    );
    sound(&h);
    h.press("Save").wait(1);
    let health = &config(&h, "shop").health;
    assert_eq!(
        (health.path.as_str(), health.timeout, health.grace),
        ("/up", 2, 0)
    );
    assert!(
        h.sees("A replica is stopped at once, cutting off requests that are under way"),
        "{}",
        h.text()
    );
}

#[test]
fn a_volume_ties_its_process_to_one_server_and_deleting_it_loses_the_data() {
    let mut h = at("docs", AppTab::Runtime);
    assert!(h.sees("No volumes"));
    h.press("Add a volume");
    assert!(reason(&h, "Add volume").contains("Say where it appears and how large it is first"));
    h.type_into("Appears at", "data");
    assert!(h.sees("A full path, starting with /."));
    h.type_into("Appears at", "/srv/site")
        .type_into("Size in GiB", "5000");
    assert!(h.sees("A whole number of GiB, from 1 to 1000."));
    h.type_into("Size in GiB", "400")
        .press("Add volume")
        .wait(1);
    assert!(
        h.sees("tor-1 has 238 GiB of disk free, less than 400 GiB"),
        "{}",
        h.text()
    );
    assert!(h.button("Add volume").is_some(), "the form stays open");
    h.type_into("Size in GiB", "5").press("Add volume").wait(1);
    let text = h.text();
    assert!(text.contains("docs / web can only run on tor-1"), "{text}");
    let volume = |h: &Harness| config(h, "docs").volumes[0].name.clone();
    let name = volume(&h);
    assert!(name.starts_with("docs-srv-site-"), "{name}");
    assert!(text.contains(&name), "{text}");
    sound(&h);

    h.press("Add a volume").type_into("Appears at", "/srv/site");
    assert!(h.sees("web already has a volume at /srv/site."));
    h.press("Cancel");

    h.sent();
    h.press_in(&name, "Delete");
    assert!(h.sent().is_empty());
    assert!(
        h.sees("it has no finished backup to restore from"),
        "{}",
        h.text()
    );
    sound(&h);
    h.press("Delete the volume and its data").wait(1);
    assert!(config(&h, "docs").volumes.is_empty());
    assert!(h.world.data.config.deleted_volumes.is_empty());

    // One a container has open waits for that container.
    h.press("Add a volume")
        .type_into("Appears at", "/srv/site")
        .press("Add volume")
        .wait(1);
    let restart = |h: &mut Harness| {
        h.press("Restart it from the overview")
            .press_in("web", "Restart")
            .press_in_dialog("Restart")
            .wait(10)
            .open(Route::App("docs".into(), AppTab::Runtime));
    };
    restart(&mut h);
    assert!(h.sees("4 MiB of 10 GiB"), "{}", h.text());
    let name = volume(&h);
    h.press_in(&name, "Delete")
        .press("Delete the volume and its data")
        .wait(3);
    assert!(
        h.sees(&format!(
            "{name} goes with what is on it once no container has it open"
        )),
        "{}",
        h.text()
    );
    restart(&mut h);
    assert!(h.world.data.config.deleted_volumes.is_empty());
    sound(&h);

    // Nothing runs, so there is no server to put it on.
    let mut stopped = at("legacy-export", AppTab::Runtime);
    stopped
        .press("Add a volume")
        .type_into("Appears at", "/out")
        .press("Add volume")
        .wait(1);
    assert!(
        stopped.sees("web is not running anywhere"),
        "{}",
        stopped.text()
    );
    let reports = at("reports", AppTab::Runtime);
    assert!(reports.sees("reports / web can only run on tor-2"));
    sound(&reports);
}

#[test]
fn who_can_reach_the_app_changes_only_after_asking() {
    let mut h = at("shop", AppTab::Runtime);
    assert!(h.sees("Anyone on the internet."));
    h.press("Change access");
    assert!(reason(&h, "Save").contains("That is how it is now"));
    h.press("Listed addresses");
    assert!(reason(&h, "Save").contains("nobody could reach the app"));
    h.type_into("Addresses and ranges", "10.0.0.0/8\nnot an address");
    assert!(h.sees("\"not an address\" is not an address like 203.0.113.7 or 2001:db8::7."));
    h.type_into(
        "Addresses and ranges",
        "10.0.0.0/8\n203.0.113.7, 10.0.0.0/8",
    );
    sound(&h);
    h.press("Save");
    assert!(h.sent().is_empty());
    assert!(h.sees("Requests from any address not on the list are refused with 403. 2 addresses or ranges stay allowed"), "{}", h.text());
    sound(&h);
    h.press("Change access").wait(1);
    assert_eq!(
        config(&h, "shop").access,
        Access::Addresses(vec!["10.0.0.0/8".into(), "203.0.113.7".into()])
    );
    assert!(h.sees("Only these addresses: 10.0.0.0/8, 203.0.113.7"));
    assert!(!h.sees("Reachable by"), "the choices close once saved");

    // An app with nothing to reach says so and does not offer the choice.
    let worker = at("crm-sync", AppTab::Runtime);
    assert!(worker.sees("Nobody: no process of this app receives web requests"));
    assert!(reason(&worker, "Change access").contains("nothing to reach"));
    sound(&worker);
}

#[test]
fn maintenance_asks_before_it_goes_on_and_not_before_it_goes_off() {
    let mut h = at("shop", AppTab::Runtime);
    h.press("Maintenance page");
    assert!(h.sent().is_empty());
    assert!(h.sees("Put shop in maintenance?") && h.sees("It does not end by itself"));
    h.press("Switch maintenance on").wait(1);
    h.sent();
    assert!(h.world.data.app("shop").unwrap().maintenance);
    assert!(h.sees("On. Every visitor gets the maintenance page"));
    sound(&h);
    h.press("Maintenance page");
    assert_eq!(
        h.sent(),
        vec![Command::Apps(apps::Cmd::Maintenance {
            app: "shop".into(),
            on: false
        })]
    );
    h.wait(1);
    assert!(!h.world.data.app("shop").unwrap().maintenance);

    let never = at("status-page", AppTab::Runtime);
    assert!(reason(&never, "Maintenance page").contains("Nothing is deployed"));
    assert!(never.sees("the image's own command"), "{}", never.text());
    sound(&never);
}

#[test]
fn deleting_an_app_needs_its_name_typed_and_ends_on_the_list() {
    let mut h = at("shop", AppTab::Runtime);
    h.press("Delete shop");
    assert!(h.sent().is_empty());
    let text = h.text();
    assert!(text.contains("Delete shop?"), "{text}");
    assert!(
        text.contains("shop-pr-212 is a preview of it. It is not deleted with it"),
        "{text}"
    );
    assert!(
        text.contains("Databases linked to it, and their backups"),
        "{text}"
    );
    assert!(reason(&h, "Delete shop for good").contains("Type the app's name exactly"));
    h.type_into("Type shop to confirm", "Shop");
    assert!(
        !h.button("Delete shop for good").unwrap().is_enabled(),
        "nearly the name is not the name"
    );
    sound(&h);
    // Leaving and coming back does not keep what was typed, or the question.
    h.type_into("Type shop to confirm", "shop")
        .open(Route::Apps)
        .open(Route::App("shop".into(), AppTab::Runtime));
    assert!(h.frame().page.dialog.is_none());
    h.press("Delete shop");
    assert!(!h.button("Delete shop for good").unwrap().is_enabled());

    h.type_into("Type shop to confirm", " shop ")
        .press("Delete shop for good");
    assert_eq!(
        h.sent(),
        vec![Command::Apps(apps::Cmd::Delete { app: "shop".into() })]
    );
    h.wait(1);
    assert_eq!(h.ui.route, Route::Apps);
    assert!(h.world.data.app("shop").is_none());
    h.wait(2);
    assert!(
        h.world.data.config.of("shop").is_none(),
        "its settings go with it"
    );
    assert!(
        h.world.data.config.owner_of("shop.example.com").is_none(),
        "and its domains are free again"
    );
    sound(&h);

    let mut preview = at("shop-pr-212", AppTab::Runtime);
    assert!(preview.sees("This is a preview of shop"));
    preview.press("Delete shop-pr-212");
    assert!(
        preview.sees("Deleting it does not touch shop"),
        "{}",
        preview.text()
    );
}

#[test]
fn every_page_says_so_when_its_app_is_deleted_by_someone_else() {
    for tab in [AppTab::Variables, AppTab::Domains, AppTab::Runtime] {
        let mut h = at("docs", tab);
        h.happen(Scenario::ColleagueDeletes("docs".into())).wait(1);
        assert!(
            h.frame().page.missing && h.sees("There is no app called docs"),
            "{tab:?}"
        );
        sound(&h);
    }
}

#[test]
fn every_app_has_three_sound_pages_on_any_day() {
    let mut worlds = vec![
        ("a normal day", World::seeded()),
        ("the first day", World::first_run()),
    ];
    for scenario in [
        Scenario::NodeStopsReporting("tor-2".into()),
        Scenario::ConnectionLost,
        Scenario::SessionEnds,
        Scenario::Named(MARIN),
        Scenario::Named("Let's Encrypt stops issuing for 37 minutes"),
    ] {
        let mut harness = Harness::new();
        harness.happen(scenario.clone()).wait(2);
        worlds.push(("a bad day", harness.world));
    }
    for (day, world) in worlds {
        let mut apps: Vec<String> = world.data.apps.iter().map(|app| app.name.clone()).collect();
        apps.push("ghost".into());
        for app in apps {
            for tab in [AppTab::Variables, AppTab::Domains, AppTab::Runtime] {
                let h = Harness::with(world.clone(), Route::App(app.clone(), tab));
                let problems = h.problems();
                assert!(problems.is_empty(), "{day}, {app}, {tab:?}: {problems:?}");
            }
        }
    }
}

// ---- pressing everything ----

fn clean(name: &str, harness: &Harness, states: usize, depth: usize) -> Report {
    let report = harness.explore(states, depth);
    assert!(
        report.problems.is_empty(),
        "{name}: {} problems in {} screens, {} steps:\n{}",
        report.problems.len(),
        report.states,
        report.steps,
        report.list()
    );
    report
}

fn reached(name: &str, report: &Report, commands: &[&str]) {
    for command in commands {
        assert!(
            report.commands.contains(command),
            "{name}: {command} was never sent: {:?}",
            report.commands
        );
    }
}

/// Explores from `harness` and checks that it broke no rule and that each
/// of `commands` was sent on the way. Deep flows are started for the
/// explorer (a question opened, a form filled in) so that a small search
/// reaches their end.
fn reach(name: &str, harness: &Harness, states: usize, depth: usize, commands: &[&str]) {
    let report = clean(name, harness, states, depth);
    reached(name, &report, commands);
}

#[test]
fn pressing_everything_on_the_variables_page() {
    reach(
        "booking-api",
        &at("booking-api", AppTab::Variables),
        120,
        3,
        &["stage_variables", "reveal_secret"],
    );

    // With a change pending, the release and its question are in reach.
    let mut pending = at("booking-api", AppTab::Variables);
    stage(&mut pending, "QUEUE_CONCURRENCY", "8");
    reach(
        "pending",
        &pending,
        90,
        2,
        &["release_variables", "unstage_variable"],
    );

    // With someone else's change beside one's own, so is dropping one's own.
    pending.happen(Scenario::Named(MARIN)).wait(3);
    reach(
        "conflict",
        &pending,
        90,
        2,
        &["unstage_variables", "release_variables"],
    );

    // The forms, opened and filled in the way the explorer cannot know to.
    let mut adding = at("shop", AppTab::Variables);
    adding
        .press("Add a variable")
        .type_into("Name", "FEATURE_FLAG");
    reach("adding", &adding, 60, 2, &["stage_variables"]);
    let mut importing = at("shop", AppTab::Variables);
    importing
        .press("Import from .env")
        .type_into("Paste the text", "A=1\nB_TOKEN=x\nbroken");
    reach("importing", &importing, 60, 2, &["stage_variables"]);

    for app in ["status-page", "legacy-export", "reports"] {
        clean(app, &at(app, AppTab::Variables), 50, 2);
    }
    let mut deploying = at("booking-api", AppTab::Variables);
    stage(&mut deploying, "LOG_LEVEL", "warn");
    deploying
        .happen(Scenario::ColleaguePushes("booking-api".into()))
        .wait(1);
    clean("deploying", &deploying, 60, 2);
}

#[test]
fn pressing_everything_on_the_domains_page() {
    reach(
        "booking-api",
        &at("booking-api", AppTab::Domains),
        120,
        3,
        &[
            "check_domain",
            "renew_certificate",
            "remove_domain",
            "add_redirect",
        ],
    );
    reach(
        "shop",
        &at("shop", AppTab::Domains),
        90,
        2,
        &["remove_redirect", "remove_domain"],
    );
    reach(
        "reports",
        &at("reports", AppTab::Domains),
        90,
        2,
        &["use_lets_encrypt"],
    );
    clean("status-page", &at("status-page", AppTab::Domains), 50, 2);

    // The explorer does not know what a domain, a token or a certificate
    // looks like, so those forms are filled in for it.
    let mut adding = at("docs", AppTab::Domains);
    adding
        .press("Add a domain")
        .type_into("Domain", "*.handbook.example.com");
    reach("adding", &adding, 60, 2, &["add_domain"]);
    let mut credential = at("docs", AppTab::Domains);
    credential
        .press("Set the credential")
        .type_into("API token", "tok_1");
    reach("credential", &credential, 60, 2, &["set_dns_credential"]);
    credential.press("Save credential").wait(4);
    reach("accepted", &credential, 60, 3, &["remove_dns_credential"]);
    let mut uploading = at("docs", AppTab::Domains);
    uploading
        .press("Upload a certificate")
        .type_into("Certificate", PEM)
        .type_into("Private key", KEY);
    reach("uploading", &uploading, 60, 2, &["upload_certificate"]);

    let mut limited = at("booking-api", AppTab::Domains);
    limited
        .happen(Scenario::Named(
            "Let's Encrypt stops issuing for 37 minutes",
        ))
        .wait(1);
    clean("rate limited", &limited, 60, 2);
}

#[test]
fn pressing_everything_on_the_runtime_page() {
    reach(
        "shop",
        &at("shop", AppTab::Runtime),
        120,
        3,
        &["advisor_applies_off", "maintenance_on"],
    );
    reach(
        "reports",
        &at("reports", AppTab::Runtime),
        80,
        2,
        &["remove_volume"],
    );
    for app in ["status-page", "legacy-export", "crm-sync", "shop-pr-212"] {
        clean(app, &at(app, AppTab::Runtime), 50, 2);
    }

    // Questions opened and forms filled in for the explorer.
    let mut deleting = at("shop", AppTab::Runtime);
    deleting.press("Delete shop");
    reach("deleting", &deleting, 40, 2, &["delete_app"]);
    let mut access = at("shop", AppTab::Runtime);
    access
        .press("Change access")
        .press("People signed in to Havn");
    reach("access", &access, 60, 2, &["set_access"]);
    let mut limits = at("shop", AppTab::Runtime);
    limits
        .press_in("web", "Change")
        .type_into("Most replicas", "2")
        .type_into("Memory for each replica, in MiB", "512");
    reach("limits", &limits, 60, 2, &["set_process"]);
    let mut checks = at("shop", AppTab::Runtime);
    checks
        .press("Change checks")
        .type_into("Path to ask", "/up");
    reach("checks", &checks, 60, 2, &["set_health_check"]);
    let mut volume = at("docs", AppTab::Runtime);
    volume
        .press("Add a volume")
        .type_into("Appears at", "/srv/site");
    reach("volume", &volume, 60, 2, &["add_volume"]);
    let mut maintained = at("shop", AppTab::Runtime);
    maintained
        .press("Maintenance page")
        .press("Switch maintenance on")
        .wait(1);
    reach("maintenance", &maintained, 60, 2, &["maintenance_off"]);

    let mut deploying = at("shop", AppTab::Runtime);
    deploying
        .happen(Scenario::ColleaguePushes("shop".into()))
        .wait(1);
    clean("deploying", &deploying, 60, 2);
}

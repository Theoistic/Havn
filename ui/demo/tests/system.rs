//! Havn itself, the rules, your account and signing in: every flow, the
//! ways each goes wrong, and everything the explorer can reach from them.

#![allow(clippy::unwrap_used)]

use havn_ui_core::Route;
use havn_ui_core::clock::Zone;
use havn_ui_core::data::system::{Cmd, Freeze, Rule, Update, When};
use havn_ui_core::data::target;
use havn_ui_core::data::{Command, deploys, session};
use havn_ui_core::kit::{Button, Cell, Part};
use havn_ui_core::route::{AdminTab, AppTab};
use havn_ui_core::screens::system;
use havn_ui_demo::{Harness, Scenario, World};

const SYSTEM: Route = Route::Admin(AdminTab::System);
const RULES: Route = Route::Admin(AdminTab::Rules);

fn sound(h: &Harness) {
    let problems = h.problems();
    assert!(
        problems.is_empty(),
        "{}",
        problems
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// What is wrong with the field labelled `label`, as shown under it.
fn error_at(h: &Harness, label: &str) -> Option<String> {
    let frame = h.frame();
    let mut error = None;
    frame.walk(&mut |part| {
        if let Part::Field(field) = part
            && field.label == label
        {
            error = field.error.clone();
        }
    });
    error
}

/// The button labelled `label` in the table row with the key `row`.
fn row_button(h: &Harness, row: &str, label: &str) -> Button {
    let frame = h.frame();
    let mut found = None;
    frame.walk(&mut |part| {
        if let Part::Table(table) = part {
            for cell in table
                .rows
                .iter()
                .filter(|candidate| candidate.key == row)
                .flat_map(|row| &row.cells)
            {
                if let Cell::Buttons(buttons) = cell {
                    found = found
                        .take()
                        .or_else(|| buttons.iter().find(|button| button.label == label).cloned());
                }
            }
        }
    });
    found.unwrap_or_else(|| panic!("no button {label} in row {row}: {}", h.text()))
}

fn why_off(h: &Harness, label: &str) -> String {
    let button = h
        .button(label)
        .unwrap_or_else(|| panic!("no button {label}: {}", h.text()));
    assert!(!button.is_enabled(), "{label} can be pressed");
    format!("{:?}", button.ready)
}

// ---- Havn itself ----

#[test]
fn the_page_answers_what_would_be_lost_if_the_server_died() {
    let h = Harness::at(SYSTEM);
    let text = h.text();
    assert!(
        text.contains("This one is about the Havn program itself"),
        "{text}"
    );
    assert!(text.contains("If the server that runs Havn (tor-1) died today"));
    assert!(
        text.contains("Yes, every hour. The last one finished at 15:00 (58 min ago)"),
        "{text}"
    );
    assert!(text.contains("the newest backup was unlocked with the key and read back in full"));
    assert!(
        text.contains("havn key:export --data-dir \"/var/lib/havn\" > havn-recovery-key.txt"),
        "the key is copied off the server, never through the page: {text}"
    );
    assert!(text.contains("No. The key is only on tor-1"));
    assert!(text.contains("this would be lost: every stored secret and every backup"));
    assert!(text.contains("Needs a look"));
    sound(&h);
}

#[test]
fn confirming_the_key_copy_turns_the_checklist_good() {
    let mut h = Harness::at(SYSTEM);
    h.press("I have stored a copy elsewhere");
    assert_eq!(h.sent(), vec![Command::System(Cmd::ConfirmKeyCopy)]);
    h.wait(1);
    let text = h.text();
    assert!(
        text.contains("Yes. Confirmed by Tóra S. on 19 Dec. Havn asks again on 19 Dec."),
        "{text}"
    );
    assert!(text.contains("Nothing would be lost for good"));
    assert!(
        h.button("I have stored a copy elsewhere").is_none(),
        "nothing left to confirm"
    );

    // The copy can be reported lost, and then the answer is no again.
    h.press("That copy is lost or out of date").wait(1);
    assert!(h.sees("No. The key is only on tor-1"));
}

#[test]
fn a_copy_confirmed_long_ago_is_asked_about_again() {
    let mut h = Harness::at(SYSTEM);
    h.happen(Scenario::Named(
        "The key copy was confirmed over a year ago",
    ))
    .wait(1);
    assert!(h.sees("Jógvan H. confirmed one on"), "{}", h.text());
    assert!(h.sees("more than a year ago. Is it still where it was put?"));
    assert!(
        !h.sees("this would be lost"),
        "an old confirmation is a doubt, not a loss"
    );
    h.press("Yes, the copy is still there").wait(1);
    assert!(h.sees("Confirmed by Tóra S. on 19 Dec"));
}

#[test]
fn an_update_takes_the_ui_away_and_brings_it_back_by_itself() {
    let mut h = Harness::at(SYSTEM);
    h.press("Update to 0.9.3");
    assert!(h.sent().is_empty(), "asking sends nothing");
    let text = h.text();
    assert!(text.contains("Update Havn from 0.9.2 to 0.9.3?"), "{text}");
    assert!(text.contains("Away for about 20 seconds"));
    assert!(
        text.contains("the apps' addresses that Havn's proxy serves"),
        "{text}"
    );
    assert!(
        text.contains("one server at a time: tor-1, tor-2, win-1"),
        "{text}"
    );
    assert!(text.contains("0.9.2 is put back by itself"));

    h.press("Update now");
    assert_eq!(h.sent(), vec![Command::System(Cmd::Update)]);
    h.wait(1);
    assert!(h.sees("Havn is fetching 0.9.3"), "{}", h.text());
    assert!(h.frame().page.dialog.is_none());

    // The restart is announced before the connection goes.
    h.wait(4);
    assert!(h.sees("Havn is restarting into 0.9.3"), "{}", h.text());
    assert!(h.ui.can_send());
    h.wait(2);
    assert!(h.sees("Connection lost"), "{}", h.text());
    assert!(!h.ui.can_send());
    assert!(
        h.sees("Havn is restarting into 0.9.3"),
        "the page still says why"
    );

    // Nobody presses anything: it comes back.
    h.wait(18);
    assert!(h.ui.can_send(), "the connection is back by itself");
    assert_eq!(h.world.data.system.version, "0.9.3");
    assert!(
        h.sees("Havn runs 0.9.3 now. It stays once it has run for 30 seconds"),
        "{}",
        h.text()
    );
    h.wait(30);
    assert!(
        h.sees("Agents follow, one server at a time: tor-1 is being updated now"),
        "{}",
        h.text()
    );
    assert!(why_off(&h, "Back up now").contains("updating"));
    h.press("Change where it goes");
    assert!(why_off(&h, "Save target").contains("Havn is updating"));
    h.press("Cancel");

    h.wait(13);
    assert_eq!(h.world.data.system.update, Update::Idle);
    for node in &h.world.data.cluster.nodes {
        assert_eq!(node.agent_version, "0.9.3", "{}", node.name);
    }
    let text = h.text();
    assert!(
        text.contains("Updated to 0.9.3 at 15:59, started by Tóra S."),
        "{text}"
    );
    assert!(text.contains("Up to date."));
    assert!(!text.contains("behind, still works"), "{text}");
    assert!(h.ui.pending.is_empty());
    sound(&h);
}

#[test]
fn something_asked_just_before_the_ui_goes_away_is_still_answered() {
    let mut h = Harness::at(SYSTEM);
    h.press("Update to 0.9.3").press("Update now").wait(5);
    // The restart is announced; the connection is about to go.
    h.open(Route::Account).press("UTC").wait(1);
    assert!(
        h.ui.pending.is_empty(),
        "answered before the connection went"
    );
    assert!(
        h.ui.can_send(),
        "the connection waited a second for the answer"
    );
    h.wait(2);
    assert!(!h.ui.can_send(), "and then it went");
    h.wait(30);
    assert!(h.ui.can_send());
    assert_eq!(h.world.data.session.clock.zone, Zone::Utc);
    assert_eq!(h.world.data.system.version, "0.9.3");
}

#[test]
fn apps_keep_running_through_an_update() {
    let mut h = Harness::at(SYSTEM);
    let before = h.world.data.cluster.containers.len();
    h.press("Update to 0.9.3").press("Update now").wait(45);
    assert_eq!(h.world.data.cluster.containers.len(), before);
    assert!(
        h.world
            .data
            .cluster
            .nodes
            .iter()
            .all(|node| node.state.is_reporting())
    );
}

#[test]
fn a_failed_update_puts_the_old_version_back_and_says_why() {
    let mut h = Harness::at(SYSTEM);
    h.happen(Scenario::Named("The next update of Havn fails"));
    h.press("Update to 0.9.3").press("Update now").wait(30);
    assert!(h.ui.can_send());
    assert_eq!(h.world.data.system.version, "0.9.2");
    let text = h.text();
    assert!(text.contains("The update to 0.9.3 at"), "{text}");
    assert!(text.contains("0.9.2 was put back and runs as before"));
    assert!(text.contains("Nothing else changed"));
    assert!(
        h.world
            .data
            .cluster
            .nodes
            .iter()
            .all(|node| node.agent_version != "0.9.3"),
        "no agent ran ahead"
    );
    // It can be tried again, and then works.
    h.press("Update to 0.9.3").press("Update now").wait(45);
    assert_eq!(h.world.data.system.version, "0.9.3");
    assert!(!h.sees("was not completed"));
}

#[test]
fn havn_is_not_updated_while_a_deploy_runs() {
    let mut h = Harness::at(SYSTEM);
    h.press("Update to 0.9.3");
    h.happen(Scenario::ColleaguePushes("shop".into())).wait(1);
    // The question was open when the deploy began: its answer is switched off.
    assert!(why_off(&h, "Update now").contains("Deploy 42 of shop is running"));
    h.press("Not now");
    assert!(why_off(&h, "Update to 0.9.3").contains("update once it is done"));

    // And the server says no to a request that was already on its way.
    h.act(system::Msg::Ask(system::Asking::Update("0.9.3".into())).into())
        .act(system::Msg::Yes.into())
        .wait(1);
    assert!(
        h.sees("Deploy 42 of shop is running. Updating would cut it off"),
        "{}",
        h.text()
    );
    assert_eq!(h.world.data.system.update, Update::Idle);

    h.wait(40);
    assert!(
        h.button("Update to 0.9.3").unwrap().is_enabled(),
        "once the deploy is done"
    );
}

#[test]
fn an_update_started_twice_runs_once() {
    let mut mine = Harness::at(SYSTEM);
    mine.press("Update to 0.9.3");
    // A colleague is quicker.
    let mut theirs = Harness::with(mine.world.clone(), SYSTEM);
    theirs.press("Update to 0.9.3").press("Update now").wait(1);
    mine.world = theirs.world.clone();
    mine.press("Update now").wait(1);
    assert!(
        mine.sees("An update is already running, started by Tóra S."),
        "{}",
        mine.text()
    );
    assert!(
        mine.frame().page.dialog.is_none(),
        "the question is gone: it is being done"
    );
    assert!(mine.button("Update to 0.9.3").is_none());
    assert!(mine.sees("An update is running"));
}

#[test]
fn a_question_about_a_version_goes_away_when_the_version_does() {
    let mut h = Harness::at(SYSTEM);
    h.press("Update to 0.9.3");
    h.world.data.system.available = None;
    h.wait(1);
    assert!(h.frame().page.dialog.is_none());
    assert!(h.sees("Up to date"));
}

#[test]
fn an_agent_of_an_old_series_is_refused_until_it_is_updated() {
    let mut h = Harness::at(SYSTEM);
    h.happen(Scenario::Named("The agent on tor-2 is of an old series"))
        .wait(2);
    let text = h.text();
    assert!(
        text.contains("too old: Havn refuses what it reports until it is updated"),
        "{text}"
    );
    assert!(
        text.contains("tor-2 has not reported for"),
        "the fleet treats it as silent: {text}"
    );
    assert_eq!(h.world.data.system.refused_agents, vec!["tor-2".to_owned()]);

    // Unlike a server that is truly silent, this one can be reached to update.
    h.press_in("tor-2", "Update agent").wait(1);
    assert!(
        h.sees("updating; its containers keep running"),
        "{}",
        h.text()
    );
    h.wait(5);
    let tor2 = h.world.data.node("tor-2").unwrap();
    assert_eq!(tor2.agent_version, "0.9.2");
    assert!(tor2.state.is_reporting());
    assert!(h.world.data.system.refused_agents.is_empty());
    assert!(!h.sees("has not reported"));
    sound(&h);
}

#[test]
fn a_silent_server_is_skipped_by_an_update_and_still_works_when_it_returns() {
    let mut h = Harness::at(SYSTEM);
    h.happen(Scenario::NodeStopsReporting("tor-2".into()))
        .wait(1)
        .press("Update to 0.9.3");
    assert!(
        h.sees("After this update it is behind, and still works."),
        "{}",
        h.text()
    );
    h.press("Update now").wait(70);
    assert_eq!(h.world.data.system.version, "0.9.3");

    // It comes back with an agent two versions older, of the same series.
    h.happen(Scenario::NodeReturns("tor-2".into())).wait(2);
    let tor2 = h.world.data.node("tor-2").unwrap();
    assert_eq!(tor2.agent_version, "0.9.1");
    assert!(tor2.state.is_reporting());
    assert!(h.world.data.system.refused_agents.is_empty());
    assert!(h.sees("behind, still works"), "{}", h.text());
}

#[test]
fn a_silent_server_is_skipped_by_an_update_to_a_new_series_and_refused_when_it_returns() {
    let mut h = Harness::at(SYSTEM);
    h.world.data.system.available.as_mut().unwrap().version = "0.10.0".to_owned();
    let mut nodes = h.world.data.cluster.nodes.iter_mut();
    let tor2 = nodes.find(|node| node.name == "tor-2").unwrap();
    tor2.agent_version = "0.8.9".to_owned();
    h.happen(Scenario::NodeStopsReporting("tor-2".into()))
        .wait(1);
    assert!(
        why_off(&h, "Update agent").contains("Run the installer of 0.9.2 on the server itself")
    );

    h.press("Update to 0.10.0");
    assert!(
        h.sees("tor-2 is not reporting, so its agent cannot be updated now. After this update it is too old, and Havn refuses"),
        "{}",
        h.text()
    );
    assert!(h.sees("one server at a time: tor-1, win-1."));
    h.press("Update now").wait(70);
    assert_eq!(h.world.data.system.version, "0.10.0");
    assert_eq!(h.world.data.node("tor-2").unwrap().agent_version, "0.8.9");
    assert!(
        h.sees("tor-2 was not reporting, so its agent could not be reached"),
        "{}",
        h.text()
    );

    // It comes back with the old agent: too old to be listened to.
    h.happen(Scenario::NodeReturns("tor-2".into())).wait(2);
    assert!(
        h.sees("Havn refuses what it reports until it is updated"),
        "{}",
        h.text()
    );
    h.press_in("tor-2", "Update agent").wait(6);
    assert!(h.world.data.node("tor-2").unwrap().state.is_reporting());
    assert_eq!(h.world.data.node("tor-2").unwrap().agent_version, "0.10.0");
}

#[test]
fn backing_up_now_shows_it_running_and_then_done() {
    let mut h = Harness::at(SYSTEM);
    h.press("Back up now").wait(1);
    assert!(h.sees("running now"), "{}", h.text());
    assert!(h.button("Back up now").unwrap().busy);
    h.wait(3);
    assert!(h.sees("just now"), "{}", h.text());
    assert!(!h.sees("running now"));
}

#[test]
fn the_hourly_backup_runs_on_the_hour() {
    let mut h = Harness::at(SYSTEM);
    h.wait(125);
    assert!(h.sees("The last one finished at 16:00"), "{}", h.text());
}

const RESTORED: Scenario = Scenario::Named("This Havn is one restored from a backup");

#[test]
fn a_restored_havn_holds_back_until_a_person_has_it_take_over() {
    let mut h = Harness::at(Route::Databases);
    h.happen(RESTORED).wait(1);
    let backups = |h: &Harness| h.world.data.databases.list[0].backups.len();
    let before = backups(&h);
    h.happen(Scenario::Named("It is 03:10: the nightly backups run"))
        .wait(1);
    assert_eq!(backups(&h), before);

    h.open(Route::Fleet);
    assert!(h.sees("This Havn was restored from a backup on Sat 19 Dec"));
    h.press("Open Havn itself");
    assert_eq!(h.ui.route, SYSTEM);
    assert!(why_off(&h, "Back up now").contains("has not taken over"));
    assert!(h.sees("makes none of its own until it takes over"));
    h.wait(125);
    let hour = |h: &Harness| h.world.data.system.backup.last.unwrap();
    let last = hour(&h);
    sound(&h);

    h.press("Take over");
    assert!(h.sees("Have this Havn take over?"));
    h.press("Not yet");
    assert!(h.sent().is_empty());
    h.press("Take over").press_in_dialog("Take over").wait(1);
    assert!(h.sees("This Havn has taken over."), "{}", h.text());
    assert!(!h.sees("This Havn was restored"));
    h.press("Back up now").wait(4);
    assert!(hour(&h) > last);
}

#[test]
fn everything_on_a_restored_havn() {
    for route in [SYSTEM, Route::Fleet, Route::Databases, Route::Storage] {
        let mut h = Harness::at(route.clone());
        h.happen(RESTORED).wait(1);
        let name = format!("restored at {}", route.path());
        let report = clean(&name, &h, 80, 3);
        if route == SYSTEM {
            reached(&name, &report, &["take_over"]);
        }
    }
}

#[test]
fn a_backup_target_that_cannot_be_reached_is_said_plainly() {
    let mut h = Harness::at(SYSTEM);
    h.happen(Scenario::Named("The backup target cannot be reached"))
        .wait(1);
    let text = h.text();
    assert!(
        text.contains("Not right now. Backups fail since 15:58"),
        "{text}"
    );
    assert!(text.contains("The last good one is from 15:00"));
    assert!(
        text.contains("this would be lost: what changed since the last good backup"),
        "{text}"
    );

    h.press("Back up now").wait(1);
    assert!(h.sees("The backup target did not answer: s3://havn-backups/control-plane. Nothing was copied. Havn tries again every hour."), "{}", h.text());

    h.happen(Scenario::Named("The backup target can be reached again"))
        .wait(4);
    assert!(!h.sees("Backups fail"), "{}", h.text());
    assert!(
        h.sees("Yes, every hour. The last one finished at 15:58"),
        "caught up at once: {}",
        h.text()
    );
}

#[test]
fn the_first_day_has_no_backup_and_says_how_to_get_one() {
    let mut h = Harness::with(World::first_run(), SYSTEM);
    let text = h.text();
    assert!(
        text.contains("No. Nothing copies Havn's own data anywhere: it exists only on tor-1"),
        "{text}"
    );
    assert!(text.contains("Not yet. The first test runs on Sunday"));
    assert!(text.contains("There is no backup to rebuild from yet"));
    assert!(text.contains("Up to date."));
    assert!(why_off(&h, "Back up now").contains("Set a backup target first"));
    sound(&h);

    // Somewhere that is not a full path is no place to back up to.
    assert_eq!(
        error_at(&h, "Backup target"),
        None,
        "nothing is called out before anything is typed"
    );
    h.press("Save target");
    assert!(h.sent().is_empty());
    assert!(
        error_at(&h, "Backup target")
            .unwrap()
            .contains("Give the place")
    );
    h.type_into("Backup target", "backups/havn")
        .press("Save target");
    assert!(h.sent().is_empty());
    assert!(
        error_at(&h, "Backup target")
            .unwrap()
            .contains("Give a full path to a folder")
    );

    // Another server asks who comes in.
    h.type_into("Backup target", " s3://havn-backups/control-plane ");
    assert_eq!(
        error_at(&h, "Access key"),
        Some("Give the access key.".into()),
        "save was pressed before, so what is missing is called out"
    );
    h.press("Save target")
        .type_into("Access key", "HAVNKEY")
        .press("Save target");
    assert!(h.sent().is_empty());
    assert!(
        error_at(&h, "Secret key")
            .unwrap()
            .contains("Give the secret")
    );
    h.type_into("Secret key", "not for the page")
        .press("Save target");
    assert_eq!(
        h.sent(),
        vec![Command::System(Cmd::SetBackupTarget {
            address: "s3://havn-backups/control-plane".into(),
            login: Some(target::Login {
                user: "HAVNKEY".into(),
                secret: "not for the page".into(),
                ..target::Login::default()
            }),
        })]
    );
    h.wait(4);
    let text = h.text();
    assert!(
        text.contains("Yes, every hour. The last one finished at"),
        "{text}"
    );
    assert!(
        h.button("Save target").is_none(),
        "the form closes once it is saved"
    );
    sound(&h);

    h.press("Check for updates").wait(1);
    assert!(
        h.sees("Havn is up to date: 0.9.2 is the newest version."),
        "{}",
        h.text()
    );
    assert!(
        h.world
            .data
            .audit
            .iter()
            .all(|entry| entry.action != "check_updates"),
        "looking is not audited"
    );
}

#[test]
fn changing_the_backup_target_can_be_cancelled_and_keeps_old_backups() {
    let mut h = Harness::at(SYSTEM);
    h.press("Change where it goes");
    assert!(h.button("Change where it goes").is_none());
    h.press("Cancel");
    assert!(h.button("Save target").is_none());
    h.press("Change where it goes")
        .type_into("Backup target", "sftp://backup.example.com/havn")
        .type_into("User", "havn")
        .type_into("Password", "secret 1")
        .press("Save target")
        .wait(1);
    assert!(
        h.sees("Earlier backups stay where they were"),
        "{}",
        h.text()
    );
    assert!(h.sees("sftp://backup.example.com/havn"));
    assert!(
        h.sees("Not yet. The first backup to sftp://backup.example.com/havn is being made")
            && !h.sees("read back in full"),
        "the old target's backups say nothing about the new one: {}",
        h.text()
    );
    // What a person may see of the way in: the user, and the server's key.
    assert!(
        h.sees("Signed in as havn. The server's key is SHA256:"),
        "{}",
        h.text()
    );
    assert!(!h.sees("secret 1"));

    // Opened again, everything is there but the secret, which is given anew.
    h.press("Change where it goes").press("Save target");
    assert!(
        error_at(&h, "Password")
            .unwrap()
            .contains("Give a password")
    );
    h.type_into("Sign in with", "key").type_into(
        "Private key",
        "-----BEGIN OPENSSH PRIVATE KEY-----\nb3Bl\n-----END OPENSSH PRIVATE KEY-----",
    );
    h.press("Save target").wait(1);
    assert!(
        h.sees("Havn signs in at sftp://backup.example.com/havn with this from now on"),
        "{}",
        h.text()
    );
    sound(&h);
}

#[test]
fn changing_the_key_asks_first_and_makes_the_old_copy_not_enough() {
    let mut h = Harness::at(SYSTEM);
    h.press("I have stored a copy elsewhere").wait(1);
    h.sent();
    h.press("Change the key");
    assert!(h.sent().is_empty(), "asking sends nothing");
    assert!(h.sees("Change the encryption key?"));
    assert!(h.sees("It opens nothing made from now on"));
    h.press("Keep the key");
    assert!(h.frame().page.dialog.is_none());

    h.press("Change the key")
        .press_in_dialog("Change the key")
        .wait(1);
    let text = h.text();
    assert!(
        text.contains("No. The key is only on tor-1"),
        "the confirmation does not carry over: {text}"
    );
    assert!(text.contains("1 kept by Havn, so backups made with them can still be opened"));
    assert!(text.contains("Store a copy of the new key"));
}

#[test]
fn a_question_about_the_key_goes_away_if_someone_else_changed_it() {
    let mut h = Harness::at(SYSTEM);
    h.press("Change the key");
    let mut theirs = Harness::with(h.world.clone(), SYSTEM);
    theirs
        .press("Change the key")
        .press_in_dialog("Change the key")
        .wait(1);
    h.world = theirs.world;
    h.wait(1);
    assert!(h.frame().page.dialog.is_none());
}

#[test]
fn a_filling_metrics_disk_warns_and_never_stops_recording() {
    let mut h = Harness::at(SYSTEM);
    assert!(h.sees("212 of 350 GiB"));
    h.happen(Scenario::Named("The metrics disk is nearly full"))
        .wait(1);
    assert!(
        h.sees("Over 90% full. At 95% Havn starts deleting"),
        "{}",
        h.text()
    );
    assert!(h.sees("Recording never stops"));
    sound(&h);
}

// ---- rules ----

#[test]
fn without_a_registry_the_rules_page_says_what_can_still_be_pulled() {
    let mut world = World::first_run();
    world.data.system.registries.clear();
    let said = |world: World| Harness::with(world, RULES).text();
    world.data.system.rules_on = vec![Rule::AllowedRegistries];
    assert!(said(world.clone()).contains("none can be deployed until its registry is added"));
    world.data.system.rules_on.clear();
    assert!(said(world).contains("Public images are pulled without one."));
}

#[test]
fn the_rules_page_shows_registries_rules_and_freeze_windows() {
    let h = Harness::at(RULES);
    let text = h.text();
    assert!(
        !text.contains("Deploys are frozen"),
        "the window is over on a Saturday afternoon: {text}"
    );
    assert!(text.contains("Every week, Friday 20:00 to Saturday 06:00"));
    assert!(text.contains("In Atlantic/Faroe time"));
    assert!(text.contains("token ends in 12 days"));
    assert!(text.contains("37 of 100 pulls used in these 6 hours"));
    assert!(text.contains("Running containers never depend on a registry"));
    assert!(
        text.contains("intranet"),
        "the app pulled from ghcr.io/acme is named: {text}"
    );
    assert!(text.contains("not now"));
    sound(&h);
}

#[test]
fn a_registry_address_is_checked_before_anything_is_sent() {
    let mut h = Harness::at(RULES);
    h.press("Add a registry");
    assert_eq!(error_at(&h, "Address"), None);
    h.type_into("Address", "https://Quay.io/Acme");
    assert!(
        error_at(&h, "Address")
            .unwrap()
            .contains("Leave out https://")
    );

    h.type_into("Address", "ghcr.io/acme");
    assert!(
        error_at(&h, "Address")
            .unwrap()
            .contains("already in the list")
    );

    // A capital is lowered, not refused. A user without a token is called
    // out only once Add is pressed.
    h.type_into("Address", " Quay.io/Acme ")
        .type_into("User", "acme-bot");
    assert_eq!(error_at(&h, "Address"), None);
    assert_eq!(error_at(&h, "Token"), None);
    h.press("Add registry");
    assert!(h.sent().is_empty());
    assert!(
        error_at(&h, "Token")
            .unwrap()
            .contains("A user needs a token")
    );

    h.type_into("Token", "s3cret-t0ken").press("Add registry");
    assert_eq!(
        h.sent(),
        vec![Command::System(Cmd::AddRegistry {
            address: "quay.io/acme".into(),
            user: "acme-bot".into(),
            token: "s3cret-t0ken".into(),
            expires: None,
        })]
    );
    h.wait(1);
    assert!(
        h.sees("Added quay.io/acme. Havn signed in to check the token works."),
        "{}",
        h.text()
    );
    assert!(h.button("Add registry").is_none(), "the form closes");
    // The token is nowhere a person can read it afterwards.
    assert!(!h.text().contains("s3cret"));
    for entry in &h.world.data.audit {
        assert!(!format!("{entry:?}").contains("s3cret"), "{entry:?}");
    }
    sound(&h);
}

#[test]
fn a_registry_without_an_account_is_added_with_its_limit() {
    let mut h = Harness::at(RULES);
    h.press("Add a registry")
        .type_into("Address", "registry.example.com:5000")
        .press("Add registry")
        .wait(1);
    assert!(
        h.sees("without an account. Pulls from it are limited"),
        "{}",
        h.text()
    );
    let rotate = row_button(&h, "registry.example.com:5000", "Rotate");
    assert!(format!("{:?}", rotate.ready).contains("no token to replace"));
}

#[test]
fn a_token_is_rotated_in_place() {
    let mut h = Harness::at(RULES);
    h.happen(Scenario::Named("The ghcr.io token expires"))
        .wait(1);
    let text = h.text();
    assert!(
        text.contains("The token for ghcr.io/acme has expired."),
        "{text}"
    );
    assert!(text.contains("Containers that run are not affected"));
    assert!(text.contains("token expired"));

    h.press_in("ghcr.io/acme", "Rotate");
    h.press("Save token");
    assert!(h.sent().is_empty());
    assert_eq!(
        error_at(&h, "New token for ghcr.io/acme").as_deref(),
        Some("Give the new token.")
    );
    h.type_into("New token for ghcr.io/acme", "n3w")
        .press("Save token")
        .wait(1);
    let text = h.text();
    assert!(
        text.contains("has a new token. The old one is forgotten."),
        "{text}"
    );
    assert!(!text.contains("has expired"));
    assert!(h.button("Save token").is_none());
    sound(&h);
}

#[test]
fn a_registry_that_cannot_be_reached_says_what_still_works() {
    let mut h = Harness::at(RULES);
    h.happen(Scenario::Named("ghcr.io cannot be reached"))
        .wait(1);
    assert!(
        h.sees("ghcr.io/acme cannot be reached since 15:58."),
        "{}",
        h.text()
    );
    assert!(h.sees("Havn keeps trying. Containers that run are not affected."));
    h.happen(Scenario::Named("ghcr.io can be reached again"))
        .wait(1);
    assert!(!h.sees("cannot be reached since"));
}

#[test]
fn removing_a_registry_live_apps_came_from_names_them_and_stops_nothing() {
    let mut h = Harness::at(RULES);
    let running = h.world.data.cluster.of_app("intranet").count();
    h.press_in("ghcr.io/acme", "Remove");
    assert!(h.sent().is_empty());
    let text = h.text();
    assert!(text.contains("Remove the registry ghcr.io/acme?"), "{text}");
    assert!(text.contains("intranet runs an image from it."));
    assert!(text.contains("cannot be started on another server, scaled up or rolled back"));
    assert!(text.contains("so images from it are then refused outright"));
    h.press("Keep it");
    assert!(h.frame().page.dialog.is_none());

    h.press_in("ghcr.io/acme", "Remove").press("Remove anyway");
    assert_eq!(
        h.sent(),
        vec![Command::System(Cmd::RemoveRegistry {
            address: "ghcr.io/acme".into()
        })]
    );
    h.wait(5);
    assert!(h.world.data.system.registry("ghcr.io/acme").is_none());
    assert_eq!(
        h.world.data.cluster.of_app("intranet").count(),
        running,
        "nothing stopped"
    );
    assert!(h.sees("intranet keeps running"), "{}", h.text());

    // A registry nothing came from is removed with a plainer question.
    h.press_in("docker.io", "Remove");
    assert!(h.sees("Deploying an image from it, until it is added again."));
    h.press("Remove registry").wait(1);
    assert!(h.world.data.system.registry("docker.io").is_none());
}

#[test]
fn havns_own_registry_cannot_be_removed_or_rotated() {
    let h = Harness::at(RULES);
    let rotate = row_button(&h, "registry.havn.internal", "Rotate");
    let remove = row_button(&h, "registry.havn.internal", "Remove");
    assert!(format!("{:?}", rotate.ready).contains("no token to replace"));
    assert!(format!("{:?}", remove.ready).contains("cannot be removed"));
}

#[test]
fn a_question_about_a_registry_goes_away_when_someone_else_removes_it() {
    let mut h = Harness::at(RULES);
    h.press_in("docker.io", "Remove");
    h.world
        .data
        .system
        .registries
        .retain(|registry| registry.address != "docker.io");
    h.wait(1);
    assert!(h.frame().page.dialog.is_none());

    // The same for a token being typed.
    h.press_in("ghcr.io/acme", "Rotate")
        .type_into("New token for ghcr.io/acme", "n3w");
    h.world
        .data
        .system
        .registries
        .retain(|registry| registry.address != "ghcr.io/acme");
    h.press("Save token").wait(1);
    assert!(
        h.sees("ghcr.io/acme is no longer in the list"),
        "{}",
        h.text()
    );
    assert!(h.button("Save token").is_none());
    sound(&h);
}

#[test]
fn switching_a_rule_off_asks_and_says_what_it_means() {
    let mut h = Harness::at(RULES);
    h.press(Rule::SecretScan.label());
    assert!(h.sent().is_empty());
    let text = h.text();
    assert!(
        text.contains("Switch off \"A secret in the image blocks the deploy\"?"),
        "{text}"
    );
    assert!(
        text.contains(
            "A key put in the image by mistake would then be deployed, for whoever has the image to read."
        )
    );
    assert!(text.contains("written to the audit log with your name"));
    h.press("Leave it on");
    assert!(h.world.data.system.rule_on(Rule::SecretScan));

    h.press(Rule::SecretScan.label()).press("Switch off");
    assert_eq!(
        h.sent(),
        vec![Command::System(Cmd::SetRule {
            rule: Rule::SecretScan,
            on: false
        })]
    );
    h.wait(1);
    assert!(!h.world.data.system.rule_on(Rule::SecretScan));
    assert!(h.sees("Off. A key put in the image"), "{}", h.text());
    assert!(
        !h.sees("about 1.8 GB"),
        "images are scanned for the other rule"
    );
    assert_eq!(h.world.data.audit[0].action, "rule_off");
    assert_eq!(h.world.data.audit[0].target, "secret_scan");

    // Switching on needs no question.
    h.press(Rule::SecretScan.label());
    assert_eq!(h.sent().len(), 1);
    h.wait(1);
    assert!(h.world.data.system.rule_on(Rule::SecretScan));
    sound(&h);
}

#[test]
fn what_scanning_costs_is_said_before_it_is_switched_on() {
    let mut h = Harness::at(RULES);
    for rule in [Rule::SecretScan, Rule::CriticalFindings] {
        assert!(!h.sees("about 1.8 GB on the server's disk"));
        h.press(rule.label()).press("Switch off").wait(1);
    }
    let text = h.text();
    assert_eq!(text.matches("about 1.8 GB on the server's disk").count(), 2);
    h.press(Rule::CriticalFindings.label()).wait(1);
    assert!(h.sees("The next deploy scans its image."), "{}", h.text());
    sound(&h);
}

#[test]
fn the_last_rule_is_given_up_knowingly() {
    let mut h = Harness::at(RULES);
    for rule in &Rule::ALL[..4] {
        h.press(rule.label());
        assert!(!h.sees("This is the last rule that is on"));
        h.press("Switch off").wait(1);
    }
    h.press(Rule::ALL[4].label());
    assert!(
        h.sees("This is the last rule that is on. With none, Havn deploys whatever anyone"),
        "{}",
        h.text()
    );
    h.press("Switch off").wait(1);
    assert!(h.sees("No rule is on."), "{}", h.text());
    assert!(h.world.data.system.rules_on.is_empty());
    sound(&h);
}

#[test]
fn a_rule_someone_else_already_switched_is_said_so() {
    let mut h = Harness::at(RULES);
    h.press(Rule::SecondAdmin.label());
    let mut theirs = Harness::with(h.world.clone(), RULES);
    theirs
        .press(Rule::SecondAdmin.label())
        .press("Switch off")
        .wait(1);
    h.world = theirs.world;
    h.press("Switch off").wait(1);
    assert!(
        h.sees("was already off. Someone else may have switched it."),
        "{}",
        h.text()
    );
    assert!(h.frame().page.dialog.is_none());
}

#[test]
fn a_weekly_window_is_added_and_its_overlap_is_pointed_out() {
    let mut h = Harness::at(RULES);
    h.press("Add a window");
    assert_eq!(error_at(&h, "Name"), None);
    h.press("Add window");
    assert!(h.sent().is_empty());
    assert!(error_at(&h, "Name").unwrap().contains("Give it a name"));

    h.type_into("Name", "friday night");
    assert!(
        error_at(&h, "Name")
            .unwrap()
            .contains("already a window called friday night")
    );

    // Starting and ending at the same moment is never or always.
    h.type_into("Name", "Friday evening")
        .type_into("Starts on", "4")
        .type_into("Starts at", "18")
        .type_into("Ends on", "4")
        .type_into("Ends at", "18");
    assert!(error_at(&h, "Ends at").unwrap().contains("same moment"));
    h.press("Add window");
    assert!(h.sent().is_empty());

    h.type_into("Ends at", "22");
    assert!(
        h.sees("Overlaps with Friday night. That is allowed"),
        "{}",
        h.text()
    );
    h.press("Add window");
    assert_eq!(
        h.sent(),
        vec![Command::System(Cmd::SaveFreeze {
            id: None,
            name: "Friday evening".into(),
            when: When::Weekly {
                from_day: 4,
                from_hour: 18,
                to_day: 4,
                to_hour: 22
            }
        })]
    );
    h.wait(1);
    let text = h.text();
    assert!(
        text.contains("Every week, Friday 18:00 to Friday 22:00"),
        "{text}"
    );
    assert!(
        text.contains("Overlaps with Friday night: deploys are frozen whenever either applies.")
    );
    assert!(text.contains("Overlaps with Friday evening"));
    assert!(h.button("Add window").is_none());
    sound(&h);
}

#[test]
fn a_one_off_window_must_end_after_it_starts_and_not_be_over() {
    let mut h = Harness::at(RULES);
    h.press("Add a window")
        .type_into("Name", "Christmas")
        .type_into("Repeats", "once");
    h.type_into("Starts", "2026-12-24T16:00")
        .type_into("Ends", "2026-12-23T16:00");
    assert!(
        error_at(&h, "Ends")
            .unwrap()
            .contains("It ends before it starts")
    );
    h.press("Add window");
    assert!(h.sent().is_empty());

    h.type_into("Starts", "2026-12-01T00:00")
        .type_into("Ends", "2026-12-02T00:00");
    assert!(error_at(&h, "Ends").unwrap().contains("already over"));
    h.type_into("Starts", "next week");
    assert!(
        error_at(&h, "Starts")
            .unwrap()
            .contains("Give a date and a time")
    );

    h.type_into("Starts", "2026-12-23T16:00")
        .type_into("Ends", "2027-01-02T07:00")
        .press("Add window")
        .wait(1);
    assert!(
        h.sees("Once, Wed 23 Dec, 16:00 to Sat 2 Jan, 07:00"),
        "{}",
        h.text()
    );
    sound(&h);
}

#[test]
fn a_window_is_changed_and_removed_and_the_freeze_lifts() {
    let mut h = Harness::at(RULES);
    h.press_in("1", "Edit");
    h.type_into("Name", "Weekends")
        .type_into("Ends on", "0")
        .type_into("Ends at", "8")
        .press("Save changes")
        .wait(1);
    let text = h.text();
    assert!(
        text.contains("Every week, Friday 20:00 to Monday 08:00"),
        "{text}"
    );
    assert!(text.contains("Deploys are frozen until Mon 21 Dec, 08:00: Weekends."));
    assert!(text.contains("Saved Weekends. It applies now"));

    h.press_in("1", "Remove");
    assert!(
        h.sees("It applies right now, so deploys are allowed again at once."),
        "{}",
        h.text()
    );
    h.press("Remove window").wait(1);
    let text = h.text();
    assert!(
        text.contains("Removed Weekends. Deploys are allowed again from now."),
        "{text}"
    );
    assert!(!text.contains("Deploys are frozen"));
    assert!(text.contains("No freeze windows"));
    assert!(h.world.data.system.frozen(h.world.now()).is_none());
    sound(&h);
}

#[test]
fn a_window_removed_by_someone_else_while_being_changed_says_so() {
    let mut h = Harness::at(RULES);
    h.press_in("1", "Edit").type_into("Name", "Weekends");
    h.world.data.system.freezes.clear();
    h.press("Save changes").wait(1);
    assert!(
        h.sees("That window was removed while you were changing it"),
        "{}",
        h.text()
    );
    assert!(
        h.button("Save changes").is_none(),
        "the form does not offer to save what is gone"
    );
}

#[test]
fn during_a_freeze_the_deploy_page_offers_to_deploy_anyway_and_asks_first() {
    let mut h = Harness::at(Route::App("shop".into(), AppTab::Deploy));
    assert!(h.button("Deploy now").unwrap().is_enabled());
    assert!(h.button("Deploy anyway").is_none());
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
    assert!(
        h.sees("Deploys are frozen until Mon 21 Dec, 07:00: Weekend."),
        "{}",
        h.text()
    );
    assert!(why_off(&h, "Deploy now").contains("Deploys are frozen"));
    sound(&h);

    h.press("Deploy anyway");
    assert!(h.sees("Deploy shop during the freeze?"), "{}", h.text());
    assert!(h.sees("The audit log records that you deployed anyway, with your name."));
    h.press("Wait for the window to end");
    assert!(h.sent().is_empty());

    h.press("Deploy anyway").press_in_dialog("Deploy anyway");
    let source = h.world.data.work.setup("shop").source_line();
    assert_eq!(
        h.sent(),
        vec![Command::Deploys(deploys::Cmd::Start {
            app: "shop".into(),
            source,
            anyway: true,
        })]
    );
    h.wait(1);
    assert!(
        matches!(h.ui.route, Route::Deploy(ref app, _) if app == "shop"),
        "the run opens as for any deploy"
    );
}

#[test]
fn a_question_about_deploying_anyway_goes_away_with_the_freeze() {
    let mut h = Harness::at(Route::App("shop".into(), AppTab::Deploy));
    h.world.data.system.freezes.push(Freeze {
        id: 9,
        name: "Now".into(),
        when: When::Weekly {
            from_day: 5,
            from_hour: 15,
            to_day: 5,
            to_hour: 17,
        },
    });
    h.wait(1).press("Deploy anyway");
    assert!(h.frame().page.dialog.is_some());
    h.world.data.system.freezes.clear();
    h.wait(1);
    assert!(h.frame().page.dialog.is_none());
    assert!(h.button("Deploy now").unwrap().is_enabled());
}

#[test]
fn a_registry_token_can_be_given_the_day_it_ends() {
    let mut h = Harness::at(RULES);
    h.press("Add a registry")
        .type_into("Address", "quay.io/acme")
        .type_into("User", "bot")
        .type_into("Token", "t0ken")
        .type_into("Token ends", "soon")
        .press("Add registry");
    assert!(h.sent().is_empty());
    assert!(
        error_at(&h, "Token ends")
            .unwrap()
            .contains("Give the day the token ends")
    );
    h.type_into("Token ends", "2027-01-01T00:00")
        .press("Add registry")
        .wait(1);
    assert!(h.sees("token ends in 12 days"), "{}", h.text());
    sound(&h);
}

// ---- your account ----

#[test]
fn the_time_zone_changes_every_time_on_screen() {
    let mut h = Harness::at(Route::Account);
    assert!(
        h.sees("Sat 19 Dec, 15:58 in Atlantic/Faroe"),
        "{}",
        h.text()
    );
    assert!(h.sees("1 July at 12:00 UTC reads as 13:00 here"));
    assert!(h.sees("The API and the CLI always use UTC"));

    // What is already chosen asks the server for nothing.
    h.press("Atlantic/Faroe").press("24-hour");
    assert!(h.sent().is_empty());

    h.press("UTC");
    assert_eq!(
        h.sent(),
        vec![Command::Session(session::Cmd::SetZone(Zone::Utc))]
    );
    h.wait(1);
    assert_eq!(h.frame().zone, "Times in UTC");
    assert!(
        h.sees("1 July at 12:00 UTC reads as 12:00 here"),
        "{}",
        h.text()
    );

    h.press("12-hour").wait(1);
    assert!(h.sees("Sat 19 Dec, 3:58 pm in UTC"), "{}", h.text());
    sound(&h);
}

#[test]
fn this_browsers_zone_is_offered_and_its_drift_is_noticed() {
    let mut h = Harness::at(Route::Account);
    h.ui.browser_offset = 120;
    h.press("This browser (UTC+02:00)").wait(1);
    assert!(
        h.sees("Sat 19 Dec, 17:58 in this browser (UTC+02:00)"),
        "{}",
        h.text()
    );
    assert!(!h.sees("The browser is now at"));

    // The browser travels, or its summer time ends.
    h.ui.browser_offset = 60;
    assert!(h.sees("Times are shown for UTC+02:00, as this browser was when you chose it. The browser is now at UTC+01:00."), "{}", h.text());
    h.press("Use the browser's time now").wait(1);
    assert!(
        h.sees("Sat 19 Dec, 16:58 in this browser (UTC+01:00)"),
        "{}",
        h.text()
    );
    assert!(!h.sees("The browser is now at"));
    sound(&h);
}

#[test]
fn a_passkey_is_added_by_name_and_the_last_one_cannot_go() {
    let mut h = Harness::at(Route::Account);
    h.press("Add a passkey");
    assert_eq!(error_at(&h, "Name"), None);
    h.press("Add passkey");
    assert!(h.sent().is_empty());
    assert!(error_at(&h, "Name").unwrap().contains("Give it a name"));
    h.type_into("Name", "macbook, touch id");
    assert!(
        error_at(&h, "Name")
            .unwrap()
            .contains("already have a passkey called")
    );
    h.type_into("Name", "  Phone  ").press("Add passkey");
    assert_eq!(
        h.sent(),
        vec![Command::System(Cmd::AddPasskey {
            name: "Phone".into()
        })]
    );
    h.wait(1);
    assert!(
        h.sees("Added Phone. You can sign in with it from now on."),
        "{}",
        h.text()
    );
    assert_eq!(h.world.data.system.passkeys.len(), 3);

    for id in ["1", "2"] {
        h.press_in(id, "Remove");
        assert!(h.sees("It cannot be brought back"));
        h.press("Remove passkey").wait(1);
    }
    assert_eq!(h.world.data.system.passkeys.len(), 1);
    assert!(why_off(&h, "Remove").contains("This is your only passkey"));
    sound(&h);
}

#[test]
fn other_sessions_are_signed_out_after_asking() {
    let mut h = Harness::at(Route::Account);
    h.press_in("2", "Sign out");
    assert!(h.sent().is_empty());
    assert!(h.sees("Sign out Safari on iPhone?"));
    h.press("Cancel");
    h.press("Sign out everywhere else");
    assert!(
        h.sees("Safari on iPhone. Each has to sign in again"),
        "{}",
        h.text()
    );
    h.press("Sign the others out");
    assert_eq!(h.sent(), vec![Command::System(Cmd::SignOutOthers)]);
    h.wait(1);
    assert_eq!(h.world.data.system.logins.len(), 1);
    assert!(h.sees("This browser stays signed in"));
    assert!(why_off(&h, "Sign out everywhere else").contains("nowhere else"));
    assert!(
        h.world.data.session.signed_in(),
        "this browser was not signed out"
    );
    sound(&h);
}

#[test]
fn a_session_that_ended_by_itself_is_not_asked_about() {
    let mut h = Harness::at(Route::Account);
    h.press_in("2", "Sign out");
    h.world.data.system.logins.retain(|login| login.current);
    h.wait(1);
    assert!(h.frame().page.dialog.is_none());
}

#[test]
fn being_told_nothing_is_allowed_and_said() {
    let mut h = Harness::at(Route::Account);
    h.press("Email");
    assert_eq!(
        h.sent(),
        vec![Command::System(Cmd::SetNotify {
            email: false,
            chat: true
        })]
    );
    h.wait(1).press("Chat message").wait(1);
    assert!(
        h.sees("With both off you are told nothing, except by a phone call"),
        "{}",
        h.text()
    );
    sound(&h);
}

#[test]
fn quiet_hours_need_two_different_hours() {
    let mut h = Harness::at(Route::Account);
    assert!(why_off(&h, "Save quiet hours").contains("These are the hours that are saved"));
    h.type_into("Quiet from", "7");
    assert!(
        error_at(&h, "Quiet until")
            .unwrap()
            .contains("never or always")
    );
    assert!(why_off(&h, "Save quiet hours").contains("two different hours"));

    h.type_into("Quiet from", "23")
        .type_into("Quiet until", "6")
        .press("Save quiet hours");
    assert_eq!(
        h.sent(),
        vec![Command::System(Cmd::SetQuietHours {
            on: false,
            from: 23,
            to: 6
        })]
    );
    h.wait(1).press("Quiet hours").wait(1);
    assert!(
        h.sees("Nothing between 23:00 and 06:00, in your own time zone."),
        "{}",
        h.text()
    );
    assert!(h.sees("A critical alert while you are on call ignores them"));
    sound(&h);
}

#[test]
fn the_cli_is_signed_out_after_asking() {
    let mut h = Harness::at(Route::Account);
    assert!(h.sees("tora-laptop"));
    h.press("Sign the CLI out");
    assert!(h.sees("Scripts on that machine that use your login fail"));
    h.press_in_dialog("Sign the CLI out").wait(1);
    assert!(
        h.sees("The CLI is not signed in on any machine."),
        "{}",
        h.text()
    );
    assert!(h.button("Sign the CLI out").is_none());
}

// ---- signing in ----

#[test]
fn signing_out_shows_the_sign_in_page_and_signing_in_returns_to_the_same_place() {
    let mut h = Harness::at(Route::Account);
    h.press("Sign out of Havn");
    assert_eq!(h.sent(), vec![Command::Session(session::Cmd::SignOut)]);
    h.wait(1);
    let frame = h.frame();
    assert!(!frame.chrome, "no menu while nobody is signed in");
    assert_eq!(frame.page.title, "Sign in to Havn");
    assert_eq!(h.ui.route, Route::Account, "the address is kept");
    sound(&h);

    h.press("Sign in with a passkey");
    assert_eq!(h.sent(), vec![Command::System(Cmd::Attempt)]);
    h.wait(2);
    assert!(h.world.data.session.signed_in());
    assert_eq!(h.frame().page.title, "Your account");
    assert!(h.ui.pending.is_empty());
}

#[test]
fn every_address_shows_the_sign_in_page_while_signed_out() {
    for route in [
        Route::Fleet,
        Route::app("shop"),
        SYSTEM,
        Route::App("shop".into(), AppTab::Logs),
    ] {
        let mut h = Harness::at(route.clone());
        h.happen(Scenario::Named("Someone signs you out")).wait(1);
        assert_eq!(h.frame().page.title, "Sign in to Havn", "{}", route.path());
        h.press("Sign in with a passkey").wait(2);
        assert_eq!(h.ui.route, route);
        assert_ne!(h.frame().page.title, "Sign in to Havn");
    }
}

#[test]
fn a_passkey_havn_does_not_know_is_refused_and_guessing_is_stopped() {
    let mut h = Harness::new();
    h.happen(Scenario::Named("Someone signs you out"));
    h.happen(Scenario::Named("Sign-in: the passkey is not recognised"))
        .wait(1);

    for _ in 0..4 {
        h.press("Sign in with a passkey").wait(1);
        assert!(!h.world.data.session.signed_in());
    }
    assert!(h.sees("Havn does not know this passkey"), "{}", h.text());
    assert!(h.sees("ask another admin to invite you again"));
    assert_eq!(h.world.data.system.locked_until, None);
    h.press("Sign in with a passkey").wait(1);
    let text = h.text();
    assert!(text.contains("that was the fifth failed attempt"), "{text}");
    assert!(
        text.contains("Too many failed attempts. Nothing is tried until 16:03, in "),
        "{text}"
    );
    assert!(why_off(&h, "Sign in with a passkey").contains("Try again at 16:03"));
    sound(&h);

    // The wait ends by itself, and the right passkey gets in.
    h.wait(300);
    h.happen(Scenario::Named("Sign-in works again"));
    assert!(
        !h.sees("Too many failed attempts. Nothing is tried"),
        "{}",
        h.text()
    );
    h.press("Sign in with a passkey").wait(2);
    assert!(h.world.data.session.signed_in());
}

#[test]
fn too_many_attempts_shows_the_wait_and_refuses_even_a_request_on_its_way() {
    let mut h = Harness::new();
    h.happen(Scenario::Named("Someone signs you out")).wait(1);
    // The page has not heard yet: the button can still be pressed.
    h.world
        .apply(Scenario::Named("Sign-in: too many failed attempts"));
    h.press("Sign in with a passkey").wait(1);
    assert!(
        h.sees("Too many failed attempts. Nothing is tried until 16:03."),
        "{}",
        h.text()
    );
    assert!(!h.world.data.session.signed_in());
    assert!(h.sees("in 4 min") || h.sees("in 5 min"), "{}", h.text());
    h.happen(Scenario::Named("Sign-in works again")).wait(1);
    h.press("Sign in with a passkey").wait(2);
    assert!(h.world.data.session.signed_in());
}

#[test]
fn the_sign_in_address_says_so_when_someone_is_already_signed_in() {
    let h = Harness::at(Route::SignIn);
    assert!(h.sees("You are signed in as Tóra S."), "{}", h.text());
    assert!(h.button("Sign in with a passkey").is_none());
    sound(&h);
}

#[test]
fn a_session_that_ends_keeps_what_was_typed_on_these_pages() {
    let mut h = Harness::at(Route::Account);
    h.press("Add a passkey").type_into("Name", "Phone");
    h.happen(Scenario::SessionEnds);
    assert!(h.sees("Your session ended"));
    assert!(why_off(&h, "Add passkey").contains("Sign in again first"));
    h.press("Sign in again").wait(1);
    assert!(!h.sees("Your session ended"));
    h.press("Add passkey").wait(1);
    assert!(
        h.world
            .data
            .system
            .passkeys
            .iter()
            .any(|passkey| passkey.name == "Phone")
    );
}

/// What should hold, and does not yet: it needs the two changes to shared
/// files that the report describes.
#[test]
fn the_time_zone_setting_survives_signing_in_again() {
    let mut h = Harness::at(Route::Account);
    h.press("UTC").wait(1);
    h.happen(Scenario::SessionEnds)
        .press("Sign in again")
        .wait(1);
    assert_eq!(
        h.world.data.session.clock.zone,
        Zone::Utc,
        "a setting belongs to the account, not the session"
    );
}

#[test]
fn the_sign_in_page_can_be_used_after_a_session_ended() {
    let mut h = Harness::at(Route::Account);
    h.happen(Scenario::SessionEnds)
        .press("Go to the sign-in page");
    assert!(
        h.frame().page.dialog.is_none(),
        "the page asked for is shown, not the same question again"
    );
    h.press("Sign in with a passkey").wait(2);
    assert!(h.ui.can_send());
}

// ---- pressing everything ----

fn clean(name: &str, harness: &Harness, states: usize, depth: usize) -> havn_ui_demo::Report {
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

fn reached(name: &str, report: &havn_ui_demo::Report, commands: &[&str]) {
    for command in commands {
        assert!(
            report.commands.contains(command),
            "{name}: {command} was never sent: {:?}",
            report.commands
        );
    }
}

#[test]
fn everything_on_the_system_page() {
    let report = clean("system", &Harness::at(SYSTEM), 300, 4);
    reached(
        "system",
        &report,
        &[
            "update_havn",
            "update_agent",
            "back_up_havn",
            "confirm_key_copy",
            "forget_key_copy",
            "change_key",
        ],
    );
}

#[test]
fn everything_on_the_rules_page() {
    let report = clean("rules", &Harness::at(RULES), 400, 4);
    reached(
        "rules",
        &report,
        &[
            "rotate_registry_token",
            "remove_registry",
            "rule_off",
            "rule_on",
            "save_freeze_window",
            "remove_freeze_window",
        ],
    );
}

#[test]
fn everything_on_the_account_page() {
    let report = clean("account", &Harness::at(Route::Account), 400, 4);
    reached(
        "account",
        &report,
        &[
            "set_time_zone",
            "set_clock",
            "add_passkey",
            "remove_passkey",
            "sign_out_session",
            "sign_out_other_sessions",
            "set_notifications",
            "set_quiet_hours",
            "sign_out_cli",
            "sign_out",
        ],
    );
}

#[test]
fn everything_on_the_sign_in_page() {
    let mut signed_out = Harness::at(Route::Account);
    signed_out
        .happen(Scenario::Named("Someone signs you out"))
        .wait(1);
    let report = clean("signed out", &signed_out, 200, 4);
    reached("signed out", &report, &["sign_in_attempt", "sign_in"]);
    clean("signed in", &Harness::at(Route::SignIn), 100, 3);

    for trouble in [
        "Sign-in: the passkey is not recognised",
        "Sign-in: too many failed attempts",
    ] {
        let mut h = Harness::new();
        h.happen(Scenario::Named("Someone signs you out"));
        h.happen(Scenario::Named(trouble)).wait(1);
        clean(trouble, &h, 150, 6);
    }
}

#[test]
fn everything_on_the_first_day() {
    for route in [SYSTEM, RULES, Route::Account, Route::SignIn] {
        clean(
            &format!("first run at {}", route.path()),
            &Harness::with(World::first_run(), route),
            150,
            4,
        );
    }
}

/// Everything that can be done from `route` on days when something is
/// wrong with Havn or around it.
fn everything_on_a_bad_day(route: &Route) {
    let named = |label| Scenario::Named(label);
    let days: Vec<(&str, Vec<Scenario>)> = vec![
        (
            "a silent server",
            vec![Scenario::NodeStopsReporting("tor-2".into())],
        ),
        ("no connection", vec![Scenario::ConnectionLost]),
        ("an ended session", vec![Scenario::SessionEnds]),
        (
            "a deploy running",
            vec![Scenario::ColleaguePushes("shop".into())],
        ),
        (
            "the backup target down",
            vec![named("The backup target cannot be reached")],
        ),
        (
            "an old agent",
            vec![named("The agent on tor-2 is of an old series")],
        ),
        (
            "an update that fails",
            vec![named("The next update of Havn fails")],
        ),
        (
            "registries in trouble",
            vec![
                named("The ghcr.io token expires"),
                named("ghcr.io cannot be reached"),
            ],
        ),
        (
            "a full metrics disk",
            vec![named("The metrics disk is nearly full")],
        ),
    ];
    for (name, scenarios) in days {
        let mut h = Harness::at(route.clone());
        for scenario in &scenarios {
            h.happen(scenario.clone());
        }
        h.wait(2);
        clean(&format!("{name} at {}", route.path()), &h, 80, 3);
    }
}

#[test]
fn everything_about_havn_on_a_bad_day() {
    everything_on_a_bad_day(&SYSTEM);
}

#[test]
fn everything_about_the_rules_on_a_bad_day() {
    everything_on_a_bad_day(&RULES);
}

#[test]
fn everything_about_an_account_on_a_bad_day() {
    everything_on_a_bad_day(&Route::Account);
}

#[test]
fn everything_while_havn_updates() {
    // At each stage of an update: fetching, away, agents following.
    for seconds in [1, 5, 8, 26, 30] {
        let mut h = Harness::at(SYSTEM);
        h.press("Update to 0.9.3").press("Update now").wait(seconds);
        clean(&format!("{seconds} s into an update"), &h, 120, 3);
    }
}

//! Flows around the backups of apps' volumes, the things that go wrong on
//! the way, and a press-everything pass over their page.

#![allow(clippy::unwrap_used)]

use havn_ui_core::Route;
use havn_ui_core::data::databases::{BackupKind, BackupState};
use havn_ui_core::data::volumes::{Backups, Cmd};
use havn_ui_core::data::{Command, databases};
use havn_ui_core::route::AppTab;
use havn_ui_demo::{Harness, Scenario, World};

/// The volume of reports, whose web has it.
const CACHE: &str = "reports-var-cache-reports";

fn page() -> Harness {
    Harness::at(Route::Volume(CACHE.into()))
}

fn held(h: &Harness) -> &Backups {
    h.world.data.volumes.get(CACHE).unwrap()
}

fn newest(h: &Harness) -> u32 {
    held(h).backups[0].id
}

fn stopped(h: &Harness) -> bool {
    h.world.data.app("reports").unwrap().stopped
}

fn sound(h: &Harness) {
    let problems = h.problems();
    let problems: Vec<String> = problems.iter().map(ToString::to_string).collect();
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

fn why_off(h: &Harness, label: &str) -> String {
    let button = h.button(label).unwrap();
    assert!(!button.is_enabled(), "{label} can be pressed");
    format!("{:?}", button.ready)
}

#[test]
fn a_volume_is_found_from_its_app_and_from_the_databases_page() {
    let mut h = Harness::at(Route::App("reports".into(), AppTab::Runtime));
    assert!(h.sees("Every night it is backed up"), "{}", h.text());
    h.press_in(CACHE, "Backups");
    assert_eq!(h.ui.route, Route::Volume(CACHE.into()));
    let text = h.text();
    for said in [
        "web has it at /var/cache/reports",
        "The newest 7 of 14",
        "s3://havn-backups/databases",
        "every night at 03:10",
    ] {
        assert!(text.contains(said), "{said}: {text}");
    }
    sound(&h);
    let list = Harness::at(Route::Databases);
    assert!(list.sees("Volumes of apps") && list.sees(CACHE));
    sound(&list);
    let gone = Harness::at(Route::Volume("ghost".into()));
    assert!(gone.sees("ghost"));
    sound(&gone);
}

#[test]
fn a_backup_is_taken_now_and_every_night() {
    let mut h = page();
    h.press("Back up now").wait(1);
    assert!(h.sees("is being backed up"), "{}", h.text());
    assert!(why_off(&h, "Back up now").contains("Wait for that to finish"));
    h.wait(4);
    let backup = held(&h).backups[0].clone();
    assert_eq!(
        (backup.kind, &backup.state),
        (BackupKind::Manual, &BackupState::Done)
    );
    assert!(h.sees(&format!("Backup {} is done.", backup.id)));
    assert!(!stopped(&h));
    h.press("Dismiss").wait(1);
    assert!(!h.sees("is done."));

    h.press("Nightly backups")
        .press_in_dialog("Stop nightly backups")
        .wait(1);
    let nights = Scenario::Named("It is 03:10: the nightly backups run");
    h.happen(nights.clone()).wait(6);
    assert_eq!(newest(&h), backup.id, "none that night");
    assert!(h.sees("Only backups made by hand protect it."));
    h.press("Nightly backups").wait(1).happen(nights).wait(6);
    assert_eq!(held(&h).backups[0].kind, BackupKind::Nightly);
    sound(&h);
}

#[test]
fn an_app_that_cannot_stand_it_is_stopped_meanwhile() {
    let mut h = page();
    assert!(h.sees("an SQLite database"), "{}", h.text());
    h.press("Pause the app while copying").wait(1);
    h.press("Back up now").wait(2);
    assert!(stopped(&h));
    assert!(h.sees("Stop reports") && h.sees("Let reports run again"));
    sound(&h);
    h.wait(12);
    assert!(!stopped(&h));
    assert!(h.sees("reports was stopped meanwhile and runs again."));
}

#[test]
fn a_restore_over_the_volume_asks_for_its_name() {
    let mut h = page();
    let backup = newest(&h);
    h.press_in(&backup.to_string(), "Restore");
    assert!(h.sees("A file that is not in the backup is gone from it afterwards"));
    h.sent();
    h.press("Restore over it");
    assert!(why_off(&h, "Replace what is on it").contains(CACHE));
    sound(&h);
    h.type_into(&format!("Type {CACHE} to confirm"), CACHE)
        .press("Replace what is on it");
    let over = CACHE.to_owned();
    let volume = over.clone();
    let restore = Cmd::RestoreOver {
        volume,
        backup,
        over,
    };
    assert_eq!(h.sent(), [Command::Volumes(restore)]);
    h.wait(6);
    assert!(stopped(&h), "{:?}", held(&h));
    h.wait(14);
    let safety = &held(&h).backups[0];
    assert_eq!(safety.kind, BackupKind::Safety);
    assert!(
        h.sees(&format!(
            "What was on it before is in backup {}. reports was stopped meanwhile and runs again.",
            safety.id
        )),
        "{}",
        h.text()
    );
    assert!(!stopped(&h));
    sound(&h);
}

#[test]
fn a_restore_that_breaks_off_leaves_things_as_they_were() {
    let mut h = page();
    h.happen(Scenario::Named(
        "The next restore of a volume breaks off half way",
    ));
    h.press_in(&newest(&h).to_string(), "Restore")
        .press("Restore over it")
        .type_into(&format!("Type {CACHE} to confirm"), CACHE)
        .press("Replace what is on it")
        .wait(20);
    assert!(h.sees("The restore broke off: no space left on device."));
    assert!(h.sees("so it holds what it held before"), "{}", h.text());
    assert!(!stopped(&h));

    // Without a safety backup it does not begin.
    h.happen(Scenario::Named("The next backup of a volume fails"));
    h.press_in(&newest(&h).to_string(), "Restore")
        .press("Restore over it")
        .type_into(&format!("Type {CACHE} to confirm"), CACHE)
        .press("Replace what is on it")
        .wait(20);
    assert!(h.sees("The safety backup failed: "), "{}", h.text());
    assert!(h.sees("Nothing was changed."));
    assert!(!stopped(&h));
    let alerts = &h.world.data.alerts.alerts;
    let told = alerts.iter().any(|alert| alert.text.contains(CACHE));
    assert!(told, "{alerts:?}");
    sound(&h);
}

#[test]
fn a_volume_that_is_not_whole_keeps_its_app_from_starting() {
    let mut world = World::seeded();
    let safety = {
        let held = world.data.volumes.get_mut(CACHE).unwrap();
        held.broken = Some(held.backups[0].id);
        held.backups[0].id
    };
    world.data.known_app_mut("reports").unwrap().stopped = true;
    let mut h = Harness::with(world, Route::Volume(CACHE.into()));
    h.wait(5);
    assert!(h.sees("What is on it is not whole."), "{}", h.text());
    assert!(why_off(&h, "Back up now").contains("not whole"));
    sound(&h);
    h.open(Route::app("reports"));
    assert!(why_off(&h, "Start the app").contains("not whole"));
    sound(&h);
    let list = Harness::with(h.world.clone(), Route::Databases);
    assert!(list.sees("not whole"));

    h.open(Route::Volume(CACHE.into()))
        .press_in(&safety.to_string(), "Restore");
    assert!(h.sees("No safety backup"));
    h.press("Restore over it")
        .type_into(&format!("Type {CACHE} to confirm"), CACHE)
        .press("Replace what is on it")
        .wait(20);
    assert_eq!(held(&h).broken, None);
    assert!(h.sees("reports did not run before, and is not started."));
    h.open(Route::app("reports"));
    assert!(h.button("Start the app").unwrap().is_enabled());
}

#[test]
fn a_lost_volume_is_put_back_or_stays_lost() {
    let mut world = World::seeded();
    world
        .data
        .looked_for_data("tor-2", |_| false, |_| false)
        .unwrap();
    let mut h = Harness::with(world, Route::Volume(CACHE.into()));
    let restore = |h: &mut Harness| {
        h.press_in(&newest(h).to_string(), "Restore")
            .press("Restore over it")
            .type_into(&format!("Type {CACHE} to confirm"), CACHE)
            .press("Replace what is on it")
            .wait(20);
    };
    h.happen(Scenario::Named(
        "The next restore of a volume breaks off half way",
    ));
    restore(&mut h);
    assert!(h.sees("no space left on device. Nothing was changed."));
    assert!(held(&h).volume.lost);
    restore(&mut h);
    assert!(!held(&h).volume.lost);
    assert!(!h.sees("What was on it before"), "{}", h.text());
    sound(&h);
}

#[test]
fn a_backup_becomes_a_new_volume_of_an_app() {
    let mut h = page();
    h.press_in(&newest(&h).to_string(), "Restore")
        .press("Into a new volume");
    assert!(why_off(&h, "Make the new volume").contains("Say where it appears first"));
    h.type_into("Appears at", "/var/cache/reports");
    assert!(h.sees("web already has a volume at /var/cache/reports."));
    h.type_into("Appears at", "/var/lib/old");
    sound(&h);
    h.press("Make the new volume").wait(1);
    let made = h.world.data.volumes.list.last().unwrap().name().to_owned();
    assert_ne!(made, CACHE);
    let of_reports = |h: &Harness| h.world.data.config.get("reports").volumes.len();
    assert_eq!(of_reports(&h), 1, "not before it is whole");
    h.open(Route::Volume(made.clone()));
    assert!(h.sees("is being filled with backup"), "{}", h.text());
    sound(&h);
    h.wait(8);
    assert_eq!(of_reports(&h), 2);
    assert!(h.sees("web sees it at /var/lib/old from its next restart."));

    // One that breaks off leaves nothing, and is told of where it began.
    let half = Scenario::Named("The next restore of a volume breaks off half way");
    h.open(Route::Volume(CACHE.into())).happen(half);
    h.press_in(&newest(&h).to_string(), "Restore")
        .press("Into a new volume")
        .type_into("Appears at", "/var/lib/older")
        .press("Make the new volume")
        .wait(10);
    assert_eq!(of_reports(&h), 2);
    assert!(h.sees("The half-made one is removed."), "{}", h.text());
}

#[test]
fn what_is_left_of_a_deleted_volume_fits_another_app() {
    let mut h = Harness::at(Route::App("reports".into(), AppTab::Runtime));
    h.press("Delete reports");
    assert!(h.sees("The backups of its volumes stay for 30 days"));
    h.type_into("Type reports to confirm", "reports")
        .press_in_dialog("Delete reports for good")
        .wait(8)
        .open(Route::Volume(CACHE.into()));
    assert!(h.sees("It was a volume of reports"), "{}", h.text());
    assert!(h.button("Back up now").is_none());
    sound(&h);
    // No app has a volume it could go over, so a new one is all there is.
    h.press_in(&newest(&h).to_string(), "Restore");
    assert!(h.button("Over a volume").is_none());
    h.type_into("App", "docs")
        .type_into("Appears at", "/old-reports")
        .press("Make the new volume")
        .wait(9);
    let docs = h.world.data.config.get("docs").volumes;
    assert_eq!(docs[0].mount, "/old-reports");
    assert!(Harness::with(h.world.clone(), Route::Databases).sees("Deleted"));
}

#[test]
fn another_target_says_which_backups_it_loses() {
    let mut h = Harness::at(Route::Databases);
    h.press("Stop copying");
    assert!(
        h.sees("13 backups of volumes are only there, and not on this server."),
        "{}",
        h.text()
    );
    sound(&h);
    h.press_in_dialog("Stop copying").wait(2);
    assert_eq!(held(&h).backups.len(), 1);
    assert!(h.world.data.databases.elsewhere().is_none());
    h.open(Route::Volume(CACHE.into()));
    assert!(h.sees("On this server only."));
}

#[test]
fn without_a_target_nothing_can_be_backed_up() {
    let mut world = World::seeded();
    world.data.databases = databases::Data::default();
    world.data.volumes.list[0].backups.clear();
    let h = Harness::with(world, Route::Volume(CACHE.into()));
    assert!(h.sees("No backup target is set up."));
    assert!(!h.button("Back up now").unwrap().is_enabled());
    sound(&h);
    let app = Route::App("reports".into(), AppTab::Runtime);
    let runtime = Harness::with(h.world.clone(), app);
    assert!(runtime.sees("nowhere to keep it"), "{}", runtime.text());
}

fn clean(name: &str, harness: &Harness, states: usize, depth: usize, reaches: &[&str]) {
    let report = harness.explore(states, depth);
    assert!(report.problems.is_empty(), "{name}: {}", report.list());
    assert!(report.states > 1, "{name}: nothing could be done");
    for command in reaches {
        assert!(
            report.commands.contains(command),
            "{name}: {command} was never sent: {:?}",
            report.commands
        );
    }
}

#[test]
fn pressing_everything_on_the_page_of_a_volume() {
    clean(
        "a volume",
        &page(),
        120,
        3,
        &[
            "backup_volume",
            "download_volume_backup",
            "pause_for_volume_backups_on",
            "volume_nightly_backups_off",
        ],
    );
    let mut over = page();
    over.press_in(&newest(&over).to_string(), "Restore")
        .press("Restore over it")
        .type_into(&format!("Type {CACHE} to confirm"), CACHE);
    clean("over it", &over, 40, 2, &["restore_volume_over"]);
    let mut new = page();
    new.press_in(&newest(&new).to_string(), "Restore")
        .press("Into a new volume")
        .type_into("Appears at", "/var/lib/old");
    clean("as new", &new, 40, 2, &["restore_volume_as_new"]);
    let mut busy = page();
    busy.press("Back up now").wait(2);
    clean("while it is backed up", &busy, 40, 2, &[]);
    for scenario in [
        Scenario::NodeStopsReporting("tor-2".into()),
        Scenario::ConnectionLost,
        Scenario::Named("The backup target stops answering"),
        Scenario::ColleagueDeletes("reports".into()),
    ] {
        let mut bad = page();
        bad.happen(scenario.clone()).wait(6);
        clean(&format!("{scenario:?}"), &bad, 30, 2, &[]);
    }
}

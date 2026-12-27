//! Flows around managed databases and object storage, the things that go
//! wrong on the way, and a press-everything pass over each page.

#![allow(clippy::unwrap_used)]

use havn_types::ByteSize;
use havn_ui_core::Route;
use havn_ui_core::data::databases::{BackupKind, BackupState, Cmd, Database, Kind, Work};
use havn_ui_core::data::deploys::{self, DeployState};
use havn_ui_core::data::target::Login;
use havn_ui_core::data::{Backend, Command, audit, storage};
use havn_ui_core::kit::{Button, Cell, Part};
use havn_ui_core::route::AttentionTab;
use havn_ui_core::screens::databases::Msg;
use havn_ui_demo::{Harness, Scenario, World};

fn at(name: &str) -> Harness {
    Harness::at(Route::Database(name.into()))
}

fn db<'a>(h: &'a Harness, name: &str) -> &'a Database {
    h.world.data.databases.get(name).unwrap()
}

/// The password of a database, as it is shown to someone else who asks.
fn password_of(h: &Harness, name: &str) -> String {
    let mut other = Harness::with(h.world.clone(), Route::Database(name.into()));
    other.press("Show the password").wait(1);
    db(&other, name).password.clone().unwrap()
}

/// The button with this label in the table row with this key, pressable or not.
fn row_button(h: &Harness, row: &str, label: &str) -> Option<Button> {
    let frame = h.frame();
    let mut found = None;
    frame.walk(&mut |part| {
        if let Part::Table(table) = part {
            for candidate in table.rows.iter().filter(|candidate| candidate.key == row) {
                for cell in &candidate.cells {
                    if let Cell::Buttons(buttons) = cell {
                        found = found.take().or_else(|| {
                            buttons.iter().find(|button| button.label == label).cloned()
                        });
                    }
                }
            }
        }
    });
    found
}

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

fn why_off(h: &Harness, label: &str) -> String {
    let button = h
        .button(label)
        .unwrap_or_else(|| panic!("no button {label}: {}", h.text()));
    assert!(!button.is_enabled(), "{label} can be pressed");
    format!("{:?}", button.ready)
}

// ---- the list ----

#[test]
fn the_list_shows_every_database_and_the_failed_restore_test() {
    let h = Harness::at(Route::Databases);
    for name in [
        "pg-shop",
        "pg-booking",
        "redis-cache",
        "mysql-crm",
        "pg-scratch",
    ] {
        assert!(h.sees(name), "{name}: {}", h.text());
    }
    assert!(h.sees("pg-shop: the last restore test failed."));
    assert!(h.sees("A checksum did not match in the restored copy"));
    assert!(h.sees("s3://havn-backups/databases"));
    sound(&h);

    // The night a backup failed is in that database's own list.
    let mut crm = at("mysql-crm");
    assert!(crm.sees("The newest 7 of 14."));
    assert!(
        crm.sees("mysqldump lost its connection to the server"),
        "{}",
        crm.text()
    );
    crm.press("Show all 14");
    assert!(!crm.sees("The newest 7 of 14."));
    sound(&crm);
}

#[test]
fn a_fresh_installation_has_no_databases_and_keeps_backups_on_its_server() {
    let mut h = Harness::with(World::first_run(), Route::Databases);
    assert!(h.sees("No databases yet"));
    assert!(h.sees("nowhere yet"));
    assert!(h.sees("this server, /var/lib/havn/backups"));
    sound(&h);

    h.press("Set where backups go")
        .type_into("Backup target", "ftp://somewhere")
        .press("Save");
    assert!(h.sees("start with s3:// or sftp://"), "{}", h.text());
    assert!(h.sent().is_empty(), "a bad address is not sent");
    h.type_into("Backup target", "s3://backups/databases")
        .press("Save");
    assert!(h.sees("Give the access key."));
    assert!(h.sent().is_empty(), "nor is one Havn cannot get into");
    h.type_into("Access key", "HAVNKEY")
        .type_into("Secret key", "not for the page")
        .press("Save")
        .wait(1);
    assert_eq!(
        h.world.data.databases.target.as_deref(),
        Some("s3://backups/databases")
    );
    assert!(!h.sees("nowhere yet"));
    assert!(h.button("Save").is_none(), "the form closes once saved");
}

// ---- a new one ----

#[test]
fn creating_a_database_walks_through_its_stages_and_ends_on_its_page() {
    let mut h = Harness::at(Route::DatabaseNew(None));
    h.type_into("Name", "pg-billing")
        .type_into("Link to an app", "docs")
        .press("Create database");
    assert_eq!(
        h.sent(),
        vec![Command::Databases(Cmd::Create {
            name: "pg-billing".into(),
            kind: Kind::Postgres,
            version: "18.7".into(),
            node: "tor-1".into(),
            memory_mib: 1024,
            disk_gib: 20,
            nightly: true,
            link: "docs".into(),
        })]
    );
    h.wait(1);
    assert_eq!(h.ui.route, Route::Database("pg-billing".into()));
    assert!(h.sees("pg-billing is being created"), "{}", h.text());
    assert!(h.sees("Give docs its address and restart it"));
    assert!(
        h.sees("pg-billing.db.havn.internal"),
        "connection details are there from the start"
    );
    assert!(why_off(&h, "Show the password").contains("still being created"));
    sound(&h);

    h.wait(17);
    assert!(
        h.sees("pg-billing is ready, and docs is restarting with its address."),
        "{}",
        h.text()
    );
    let made = db(&h, "pg-billing");
    assert_eq!(made.apps, vec!["docs".to_owned()]);
    assert_eq!(made.backups.len(), 1, "the first backup was taken");
    assert!(made.operation.is_none());
    sound(&h);
}

#[test]
fn a_bad_name_or_size_is_called_out_and_nothing_is_sent() {
    let mut h = Harness::at(Route::DatabaseNew(None));
    assert!(
        !h.sees("needs a name"),
        "nothing is called out before anything is typed"
    );
    h.press("Create database");
    assert!(h.sees("A database needs a name."));
    for (name, why) in [
        ("new", "its address would be the address of this page"),
        ("pg-shop", "There is already a database called pg-shop."),
        ("9lives", "start with a lower-case letter"),
        ("has space", "Only lower-case letters"),
    ] {
        h.type_into("Name", name).press("Create database");
        assert!(h.sees(why), "{name}: {}", h.text());
    }
    h.type_into("Name", "pg-ok")
        .type_into("Memory, in MiB", "lots")
        .press("Create database");
    assert!(h.sees("A whole number of MiB, from 256 to 65536."));
    h.type_into("Memory, in MiB", "1024")
        .type_into("Disk, in GiB", "0")
        .press("Create database");
    assert!(h.sees("A whole number of GiB, from 1 to 2000."));
    assert!(h.sent().is_empty());
}

#[test]
fn each_server_that_cannot_take_it_says_why() {
    let mut h = Harness::at(Route::DatabaseNew(None));
    assert!(
        h.sees("runs Windows, and databases need Linux"),
        "{}",
        h.text()
    );
    h.type_into("Name", "pg-big")
        .type_into("Server", "win-1")
        .press("Create database");
    assert!(h.sees("win-1 runs Windows, and databases need Linux."));
    assert!(
        h.sent().is_empty(),
        "a server that cannot take it is not asked"
    );

    // More disk than any server has left.
    h.type_into("Disk, in GiB", "400");
    assert!(
        h.sees("No server can take a database of this size right now."),
        "{}",
        h.text()
    );
    assert!(h.sees("of disk free"));
    h.press("Create database");
    assert!(h.sent().is_empty());
    sound(&h);
}

#[test]
fn what_changed_between_typing_and_sending_is_refused_on_the_form() {
    // Someone else takes the name first.
    let mut h = Harness::at(Route::DatabaseNew(None));
    h.type_into("Name", "pg-billing").press("Create database");
    let mut theirs = db(&h, "pg-scratch").clone();
    theirs.name = "pg-billing".to_owned();
    h.world.data.databases.list.push(theirs);
    h.wait(1);
    assert!(h.ui.pending.is_empty(), "the server answered");
    assert_eq!(h.ui.route, Route::DatabaseNew(None), "the form stays open");
    assert!(
        h.sees("There is already a database called pg-billing."),
        "{}",
        h.text()
    );

    // The server goes quiet first.
    let mut h = Harness::at(Route::DatabaseNew(None));
    h.type_into("Name", "pg-billing").press("Create database");
    h.happen(Scenario::NodeStopsReporting("tor-1".into()))
        .wait(1);
    assert_eq!(h.ui.route, Route::DatabaseNew(None));
    assert!(
        h.sees("tor-1 is not reporting. The database was not created."),
        "{}",
        h.text()
    );
    assert!(h.world.data.databases.get("pg-billing").is_none());
}

#[test]
fn an_app_deleted_while_its_database_is_made_is_simply_not_linked() {
    let mut h = Harness::at(Route::DatabaseNew(None));
    h.type_into("Name", "pg-docs")
        .type_into("Link to an app", "docs")
        .press("Create database")
        .wait(1);
    h.happen(Scenario::ColleagueDeletes("docs".into())).wait(17);
    assert!(
        h.sees("pg-docs is ready. docs was deleted meanwhile, so nothing was linked."),
        "{}",
        h.text()
    );
    assert!(db(&h, "pg-docs").apps.is_empty());
    sound(&h);
}

#[test]
fn a_database_without_nightly_backups_is_made_without_one_and_says_so() {
    let mut h = Harness::with(World::first_run(), Route::DatabaseNew(None));
    assert!(h.sees("To this server, /var/lib/havn/backups"));
    h.type_into("Name", "pg-first")
        .press("Back it up every night at 03:10")
        .press("Create database")
        .wait(1);
    assert!(h.sees("Skip the first backup"), "{}", h.text());
    h.wait(14);
    assert!(
        h.sees("pg-first is ready. It has no backup yet."),
        "{}",
        h.text()
    );
    assert!(h.sees("Nothing to restore from"));
    assert!(h.button("Back up now").unwrap().is_enabled());
    sound(&h);
}

// ---- the password ----

#[test]
fn a_shown_password_is_logged_hides_itself_and_is_shown_to_nobody_else() {
    let mut h = at("pg-shop");
    assert!(h.sees("hidden"));
    h.press("Show the password").wait(1);
    let password = db(&h, "pg-shop").password.clone().unwrap();
    assert!(h.sees(&password), "{}", h.text());
    assert_eq!(h.world.data.audit[0].action, "reveal_database_password");

    // Another visit, by anyone, does not get it for free.
    let other = Harness::with(h.world.clone(), Route::Database("pg-shop".into()));
    assert!(!other.sees(&password));

    h.wait(31);
    assert!(!h.sees(&password), "it hides itself after half a minute");
    assert!(db(&h, "pg-shop").password.is_none());
}

#[test]
fn changing_the_password_asks_first_and_warns_about_what_havn_cannot_tell() {
    let mut h = at("mysql-crm");
    let before = password_of(&h, "mysql-crm");
    h.press("Change the password");
    assert!(h.sent().is_empty());
    assert!(h.sees("Change the password of mysql-crm?"));
    assert!(h.sees("The linked apps restart with the new password: crm-sync."));
    assert!(h.sees("Keeps working for 10 minutes"));
    assert!(h.sees("Something outside Havn uses it: 10.0.9.14"));
    h.press_in_dialog("Change the password").wait(8);
    let after = db(&h, "mysql-crm");
    assert_ne!(password_of(&h, "mysql-crm"), before);
    assert!(after.old_password_until.is_some());
    assert!(
        h.sees("The password was changed and crm-sync restarted with it."),
        "{}",
        h.text()
    );
    assert!(h.sees("Havn could not tell 10.0.9.14"));
    sound(&h);

    h.wait(600);
    assert!(
        db(&h, "mysql-crm").old_password_until.is_none(),
        "the old password stops after ten minutes"
    );
}

#[test]
fn postgres_keeps_no_old_password_and_the_question_says_so() {
    let mut h = at("pg-shop");
    h.press("Change the password");
    assert!(
        h.sees("Stops working at once: PostgreSQL keeps one password per user."),
        "{}",
        h.text()
    );
    h.press_in_dialog("Change the password").wait(8);
    assert_eq!(db(&h, "pg-shop").old_password_until, None);
    assert!(
        h.sees("The old one stopped working at once: PostgreSQL keeps one password per user."),
        "{}",
        h.text()
    );
}

#[test]
fn redis_is_shown_with_its_own_address_and_variable() {
    let mut h = at("redis-cache");
    assert!(
        h.sees("redis://default:••••••••@redis-cache.db.havn.internal:6379/0"),
        "{}",
        h.text()
    );
    assert!(h.sees("Linked apps get the address as REDIS_URL by themselves"));
    let app = db(&h, "redis-cache").apps[0].clone();
    h.press_in(&app, "Unlink");
    assert!(
        h.sees(&format!("{app} loses its REDIS_URL")),
        "{}",
        h.text()
    );
    assert!(!h.sees("DATABASE_URL"));
}

// ---- upgrades ----

#[test]
fn an_upgrade_wants_a_check_first_then_asks_then_takes_a_backup() {
    let mut h = at("pg-shop");
    assert!(why_off(&h, "Upgrade to 15.20").contains("Run the check first."));
    h.press("Check first").wait(1);
    // It starts a server of the new version, which takes a moment.
    assert!(h.sees("pg-shop is being checked for an upgrade to 15.20"));
    assert_eq!(h.frame().page.status.unwrap().label, "Checking an upgrade");
    sound(&h);
    h.wait(8);
    assert!(h.sees("nothing stands in the way"), "{}", h.text());

    h.press("Upgrade to 15.20");
    assert!(h.sees("Upgrade pg-shop to PostgreSQL 15.20?"));
    assert!(
        h.sees("then builds all indexes on it again"),
        "{}",
        h.text()
    );
    assert!(h.sees("shop shows the maintenance page until it is done."));
    assert!(h.sees("cannot be downgraded"));
    h.press_in_dialog("Upgrade to 15.20").wait(1);
    assert!(h.sees("pg-shop is being upgraded to 15.20"));
    // Until its indexes are right for the new version, no app reads by them.
    let mut paused = false;
    while db(&h, "pg-shop").operation.is_some() {
        paused |= h.world.data.app("shop").unwrap().maintenance;
        h.wait(1);
    }
    assert!(paused);
    assert!(!h.world.data.app("shop").unwrap().maintenance);
    let after = db(&h, "pg-shop");
    assert_eq!(after.version, "15.20");
    let backup = &after.backups[0];
    assert_eq!(backup.kind, BackupKind::BeforeUpgrade);
    assert_eq!(backup.version.as_deref(), Some("15.10"));
    assert!(h.sees("taken on 15.10"));
    assert!(h.sees("runs PostgreSQL 15.20 now."), "{}", h.text());
    assert!(!h.sees("are kept in the volume"), "{}", h.text());
    sound(&h);
}

#[test]
fn a_new_major_version_gets_new_files_while_the_apps_are_paused() {
    let mut h = at("pg-shop");
    h.type_into("Upgrade to", "18.7");
    assert!(
        h.sees("18.7 cannot use the files of 15.10, so everything is copied into new ones."),
        "{}",
        h.text()
    );
    h.press("Check first").wait(8);
    h.press("Upgrade to 18.7")
        .press_in_dialog("Upgrade to 18.7")
        .wait(1);
    let mut paused = false;
    while db(&h, "pg-shop").operation.is_some() {
        paused |= h.world.data.app("shop").unwrap().maintenance;
        sound(&h);
        h.wait(1);
    }
    assert!(paused);
    assert!(!h.world.data.app("shop").unwrap().maintenance);
    assert_eq!(db(&h, "pg-shop").version, "18.7");
    let kept = "Its files from before are kept in the volume havn-db-pg-shop until the next nightly backup has worked";
    assert!(h.sees(kept), "{}", h.text());

    // Going back is a copy, and that runs the version from before.
    let backup = db(&h, "pg-shop").backups[0].clone();
    let restore = Cmd::Restore {
        name: "pg-shop".into(),
        to: backup.at,
        backup: None,
        over_live: false,
    };
    h.world.submit(9_002, Command::Databases(restore));
    h.wait(14);
    assert_eq!(db(&h, "pg-shop-restored").version, "15.10");
}

#[test]
fn an_upgrade_that_breaks_off_leaves_the_old_version_as_it_was() {
    let mut h = at("pg-shop");
    h.happen(Scenario::Named("The next database upgrade breaks off"));
    h.type_into("Upgrade to", "17.12")
        .press("Check first")
        .wait(8);
    h.press("Upgrade to 17.12")
        .press_in_dialog("Upgrade to 17.12")
        .wait(30);
    assert!(
        h.sees("The upgrade to 17.12 broke off: it did not answer within 5 minutes."),
        "{}",
        h.text()
    );
    assert!(h.sees("pg-shop runs 15.10 again"), "{}", h.text());
    assert_eq!(db(&h, "pg-shop").version, "15.10");
    assert!(!h.world.data.app("shop").unwrap().maintenance);
    sound(&h);
}

#[test]
fn an_extension_that_the_new_version_does_not_have_blocks_the_upgrade() {
    let mut h = at("pg-booking");
    h.type_into("Upgrade to", "17.12")
        .press("Check first")
        .wait(8);
    let why = "the image of PostgreSQL 17.12 does not have timescaledb, which pg-booking uses";
    assert!(h.sees(why), "{}", h.text());
    assert!(why_off(&h, "Upgrade to 17.12").contains("stands in the way"));
    // Asking the server anyway changes nothing.
    h.world.submit(
        9_001,
        Command::Databases(Cmd::Upgrade {
            name: "pg-booking".into(),
            to: "17.12".into(),
        }),
    );
    h.wait(8);
    let after = db(&h, "pg-booking").clone();
    assert_eq!(after.version, "16.6");
    assert_eq!(
        after.finished.unwrap().text,
        format!("The upgrade to 17.12 did not begin: {why}. Nothing was changed.")
    );
}

#[test]
fn an_upgrade_does_not_start_when_its_backup_cannot_be_taken() {
    let mut h = at("pg-shop");
    h.happen(Scenario::Named("The next database backup fails"));
    h.press("Check first")
        .wait(8)
        .press("Upgrade to 15.20")
        .press_in_dialog("Upgrade to 15.20")
        .wait(8);
    assert!(h.sees("the backup before it failed"), "{}", h.text());
    assert!(h.sees("Nothing was changed."));
    assert_eq!(db(&h, "pg-shop").version, "15.10");
    assert!(db(&h, "pg-shop").operation.is_none());
}

#[test]
fn the_newest_version_has_nothing_to_upgrade_to() {
    let h = at("pg-scratch");
    assert!(h.sees("PostgreSQL 18.7 is the newest version Havn offers."));
    assert!(h.button("Check first").is_none());
}

// ---- restores ----

#[test]
fn a_restore_makes_a_copy_and_the_app_is_pointed_at_it_only_when_asked() {
    let mut h = at("pg-shop");
    assert!(why_off(&h, "Restore as a copy").contains("Pick a moment first."));
    h.press("An hour ago");
    assert!(h.sees("Starts from"));
    h.press("Restore as a copy");
    assert!(matches!(
        h.sent().as_slice(),
        [Command::Databases(Cmd::Restore {
            over_live: false,
            ..
        })]
    ));
    h.wait(1);
    assert!(
        h.sees("Restoring into pg-shop-restored, beside pg-shop. pg-shop itself is not touched."),
        "{}",
        h.text()
    );
    assert!(h.sees("Copies made by a restore"));
    h.wait(13);
    let copy = db(&h, "pg-shop-restored");
    assert!(copy.operation.is_none());
    assert!(
        copy.apps.is_empty(),
        "nothing uses a copy until someone says so"
    );
    assert_eq!(db(&h, "pg-shop").apps, vec!["shop".to_owned()]);

    h.open(Route::Database("pg-shop-restored".into()));
    assert!(
        h.sees("This is a copy of pg-shop as it was on Sat 19 Dec, 14:58"),
        "{}",
        h.text()
    );
    sound(&h);
    h.press("Point shop at this copy");
    assert!(
        h.sees("What it wrote to pg-shop after the moment of the copy is not in pg-shop-restored.")
    );
    h.press("Point shop at it").wait(1);
    assert_eq!(db(&h, "pg-shop-restored").apps, vec!["shop".to_owned()]);
    assert!(db(&h, "pg-shop").apps.is_empty());
    assert!(h.sees("shop now uses pg-shop-restored"));
    sound(&h);
}

#[test]
fn a_moment_before_the_oldest_backup_is_refused_on_the_form_and_by_the_server() {
    let mut h = at("pg-shop");
    h.type_into("Moment", "2026-11-01T10:00");
    assert!(
        h.sees("That is before the oldest backup. The earliest moment is Sun 6 Dec, 03:10."),
        "{}",
        h.text()
    );
    assert!(why_off(&h, "Restore as a copy").contains("before the oldest backup"));
    h.type_into("Moment", "2027-01-01T10:00");
    assert!(h.sees("That moment has not happened yet."));
    h.type_into("Moment", "next tuesday");
    assert!(h.sees("Write it as 2026-12-19T15:40"));
    h.type_into("Moment", "2026-02-31T10:00");
    assert!(h.sees("There is no such date or time."));

    h.world.submit(
        9_001,
        Command::Databases(Cmd::Restore {
            name: "pg-shop".into(),
            to: havn_ui_core::clock::utc(2026, 11, 1, 10, 0, 0),
            backup: None,
            over_live: false,
        }),
    );
    h.wait(2);
    assert!(
        matches!(&h.world.data.audit[0].result, audit::Result::Failed(why) if why.contains("before its oldest backup"))
    );
    assert!(h.world.data.databases.get("pg-shop-restored").is_none());

    h.press("As far back as it goes");
    assert!(
        h.button("Restore as a copy").unwrap().is_enabled(),
        "{}",
        h.text()
    );
}

#[test]
fn a_restore_from_the_backup_that_failed_its_test_warns_and_then_breaks_off_cleanly() {
    let mut h = at("pg-shop");
    h.type_into("Moment", "2026-12-13T12:00");
    assert!(
        h.sees("That backup failed its restore test."),
        "{}",
        h.text()
    );
    assert!(h.sees("Pick a moment before Sun 13 Dec, 03:10 or after Mon 14 Dec, 03:10."));
    h.press("Restore as a copy").wait(1);
    assert!(h.world.data.databases.get("pg-shop-restored").is_some());
    h.wait(10);
    assert!(
        h.world.data.databases.get("pg-shop-restored").is_none(),
        "the half-made copy is removed"
    );
    assert!(
        h.sees("The restore into pg-shop-restored broke off"),
        "{}",
        h.text()
    );
    assert!(h.sees("pg-shop itself was never touched."));
    sound(&h);

    h.press("Dismiss").wait(1);
    assert!(!h.sees("broke off"));
}

#[test]
fn restoring_over_the_live_data_wants_the_name_typed_and_pauses_the_apps() {
    let mut h = at("pg-shop");
    h.press("5 minutes ago").press("Over the live data");
    assert!(h.sees("shop shows the maintenance page until it is done."));
    h.press("Restore over the live data");
    assert!(h.sees("Replace what is in pg-shop?"));
    assert!(why_off(&h, "Replace the data").contains("Type pg-shop to confirm."));
    h.type_into("Type pg-shop to confirm", "pg-shopp");
    assert!(!h.button("Replace the data").unwrap().is_enabled());
    h.type_into("Type pg-shop to confirm", "pg-shop")
        .press("Replace the data");
    assert!(matches!(
        h.sent().as_slice(),
        [Command::Databases(Cmd::Restore {
            over_live: true,
            ..
        })]
    ));

    h.wait(1);
    assert!(
        !h.world.data.app("shop").unwrap().maintenance,
        "shop runs on while the backup is fetched"
    );
    h.wait(7);
    assert!(
        h.world.data.app("shop").unwrap().maintenance,
        "shop is in maintenance while it is put in"
    );
    assert!(why_off(&h, "Back up now").contains("being restored over its live data"));
    h.wait(10);
    assert!(!h.world.data.app("shop").unwrap().maintenance);
    assert!(
        db(&h, "pg-shop")
            .backups
            .iter()
            .any(|backup| backup.kind == BackupKind::Safety)
    );
    assert!(
        h.sees("What was in it before is in safety backup"),
        "{}",
        h.text()
    );
    sound(&h);
}

#[test]
fn an_app_waits_for_the_restore_over_the_database_it_uses() {
    let mut h = at("pg-shop");
    h.press("5 minutes ago").press("Over the live data");
    h.press("Restore over the live data")
        .type_into("Type pg-shop to confirm", "pg-shop")
        .press("Replace the data")
        .wait(2);
    let start = deploys::Cmd::Start {
        app: "shop".into(),
        source: "image shop:2".into(),
        anyway: false,
    };
    h.world.submit(9_000, Command::Deploys(start));
    h.wait(1);
    let id = h.world.data.deploys[0].id;
    let state = |h: &Harness| h.world.data.deploy("shop", id).unwrap().state.clone();
    h.open(Route::Deploy("shop".into(), id));
    while db(&h, "pg-shop").operation.is_some() {
        assert_eq!(state(&h), DeployState::Queued);
        let waits = "shop uses pg-shop, which is being restored over its live data.";
        assert!(h.sees(waits), "{}", h.text());
        sound(&h);
        h.wait(1);
    }
    h.wait(30);
    assert_eq!(state(&h), DeployState::Succeeded);
}

#[test]
fn a_restore_over_live_data_that_breaks_off_is_put_back_from_the_safety_backup() {
    let mut h = at("pg-shop");
    h.happen(Scenario::Named(
        "The next database restore breaks off half way",
    ));
    h.press("5 minutes ago")
        .press("Over the live data")
        .press("Restore over the live data");
    h.type_into("Type pg-shop to confirm", "pg-shop")
        .press("Replace the data")
        .wait(14);
    assert!(
        h.sees("The restore broke off while replaying changes"),
        "{}",
        h.text()
    );
    assert!(h.sees("pg-shop was put back from the safety backup taken just before"));
    assert!(
        !h.world.data.app("shop").unwrap().maintenance,
        "the apps are let out of maintenance"
    );
    assert!(db(&h, "pg-shop").operation.is_none());
}

#[test]
fn an_app_that_was_in_maintenance_before_a_restore_stays_in_it_after() {
    let mut h = at("pg-shop");
    h.world
        .data
        .apps
        .iter_mut()
        .find(|app| app.name == "shop")
        .unwrap()
        .maintenance = true;
    h.wait(1)
        .press("5 minutes ago")
        .press("Over the live data")
        .press("Restore over the live data");
    h.type_into("Type pg-shop to confirm", "pg-shop")
        .press("Replace the data")
        .wait(18);
    assert!(db(&h, "pg-shop").operation.is_none());
    assert!(
        h.world.data.app("shop").unwrap().maintenance,
        "the restore only undoes what it did itself"
    );
}

#[test]
fn a_copy_goes_to_another_server_when_the_one_beside_it_cannot_take_it() {
    let mut h = at("pg-shop");
    h.happen(Scenario::NodeStopsReporting("tor-1".into()))
        .wait(1);
    h.press("An hour ago").press("Restore as a copy").wait(1);
    assert!(
        h.sees("tor-1 cannot take the copy, so pg-shop-restored is being made on tor-2."),
        "{}",
        h.text()
    );
    h.wait(13);
    assert_eq!(db(&h, "pg-shop-restored").node, "tor-2");
    assert!(db(&h, "pg-shop-restored").operation.is_none());
}

// ---- one thing at a time, and a server that goes quiet ----

#[test]
fn a_database_does_one_thing_at_a_time() {
    let mut h = at("pg-scratch");
    h.press("Back up now").wait(1);
    assert!(h.sees("pg-scratch is being backed up"));
    for label in [
        "Change the password",
        "Change limits",
        "Delete this database",
        "Back up now",
    ] {
        assert!(
            why_off(&h, label).contains("pg-scratch is being backed up. Wait for that to finish."),
            "{label}"
        );
    }
    // Asked anyway, the server says the same.
    h.act(
        Msg::BackupNow {
            name: "pg-scratch".into(),
        }
        .into(),
    )
    .wait(1);
    assert!(
        h.sees("pg-scratch is being backed up. Wait for that to finish."),
        "{}",
        h.text()
    );
    h.wait(7);
    assert!(h.button("Back up now").unwrap().is_enabled());
}

#[test]
fn a_database_on_a_silent_server_is_unknown_and_its_backups_are_said_to_be_missed() {
    let mut h = at("pg-shop");
    h.happen(Scenario::NodeStopsReporting("tor-1".into()))
        .wait(1);
    assert_eq!(h.frame().page.status.unwrap().label, "Unknown");
    assert!(
        h.sees("Whether pg-shop answers is not known. It may well be running"),
        "{}",
        h.text()
    );
    for label in [
        "Change the password",
        "Back up now",
        "Change limits",
        "Delete this database",
    ] {
        assert!(
            why_off(&h, label).contains("tor-1 is not reporting, so pg-shop cannot be reached."),
            "{label}"
        );
    }
    sound(&h);

    h.happen(Scenario::Named("It is 03:10: the nightly backups run"))
        .wait(1);
    assert!(
        matches!(&db(&h, "pg-shop").backups[0].state, BackupState::Missed(why) if why == "tor-1 was not reporting")
    );
    assert!(h.sees("Missed"));
    assert!(h.sees("tor-1 was not reporting"));
    // A database elsewhere was backed up as usual.
    assert!(db(&h, "mysql-crm").backups[0].state.is_done());

    h.open(Route::Databases);
    assert!(h.sees("missed"), "{}", h.text());
    sound(&h);
}

#[test]
fn work_under_way_waits_for_a_silent_server_and_carries_on_when_it_is_back() {
    let mut h = at("pg-shop");
    h.press("Back up now").wait(1);
    h.happen(Scenario::NodeStopsReporting("tor-1".into()))
        .wait(30);
    assert!(matches!(
        db(&h, "pg-shop").operation.as_ref().map(|o| &o.work),
        Some(Work::BackingUp)
    ));
    assert!(h.sees("Waiting: tor-1 is not reporting"), "{}", h.text());
    h.happen(Scenario::NodeReturns("tor-1".into())).wait(8);
    assert!(db(&h, "pg-shop").operation.is_none());
    assert!(h.sees("is done. It is copied to s3://havn-backups/databases next."));
}

// ---- the console ----

#[test]
fn the_console_reads_by_default_and_shows_at_most_a_hundred_rows() {
    let mut h = at("pg-shop");
    assert!(why_off(&h, "Run").contains("Type a query first."));
    h.type_into("Query", "select * from orders")
        .press("Run")
        .wait(1);
    assert!(
        h.sees("Showing the first 100 of 48210 rows."),
        "{}",
        h.text()
    );
    assert_eq!(h.world.data.audit[0].action, "query_database");
    assert!(
        h.world.data.audit[0]
            .target
            .contains("select * from orders")
    );
    sound(&h);

    h.type_into("Query", "select count(*) from customers;")
        .press("Run")
        .wait(1);
    assert!(h.sees("9304"));
    h.type_into("Query", "select * from nope")
        .press("Run")
        .wait(1);
    assert!(h.sees("Relation \"nope\" does not exist."));
    h.type_into("Query", "billing").press("Run").wait(1);
    assert!(h.sees("This session only reads. Switch on writing to run BILLING."));
    h.type_into("Query", "select * from orders where state = 'open' limit 3")
        .press("Run")
        .wait(1);
    assert!(
        !h.sees("Showing the first"),
        "three rows need no note: {}",
        h.text()
    );
    sound(&h);
}

#[test]
fn the_console_changes_data_only_after_asking_and_only_while_the_page_is_open() {
    let mut h = at("pg-shop");
    h.type_into("Query", "delete from orders")
        .press("Run")
        .wait(1);
    assert!(
        h.sees("This session only reads. Switch on writing to run DELETE."),
        "{}",
        h.text()
    );

    h.sent();
    h.press("Allow changing data");
    assert!(h.sees("Let the console change data in pg-shop?"));
    assert!(h.sees("There is no undo short of a restore."));
    h.press_in_dialog("Allow changing data");
    assert!(
        h.sent().is_empty(),
        "allowing is a matter of this page, not of the server"
    );
    h.press("Run").wait(1);
    assert!(h.sees("Done. 48210 rows changed."), "{}", h.text());
    assert_eq!(h.world.data.audit[0].action, "query_database_writing");

    // The last one answers, unless one before it fails.
    let several = "update orders set total = 0; select count(*) from customers";
    h.type_into("Query", several).press("Run").wait(1);
    assert!(h.sees("9304"), "{}", h.text());
    let several = "update nothing set total = 0; select count(*) from customers";
    h.type_into("Query", several).press("Run").wait(1);
    assert!(h.sees("Relation \"nothing\" does not exist."));

    h.open(Route::Databases)
        .open(Route::Database("pg-shop".into()));
    h.type_into("Query", "delete from orders")
        .press("Run")
        .wait(1);
    assert!(
        h.sees("This session only reads."),
        "leaving the page ends the permission"
    );
}

#[test]
fn a_database_that_is_away_answers_the_console_with_why() {
    let mut h = at("pg-shop");
    h.happen(Scenario::NodeStopsReporting("tor-1".into()))
        .wait(1);
    h.type_into("Query", "select 1").press("Run").wait(1);
    assert!(
        h.sees("tor-1 is not reporting, so pg-shop cannot be reached."),
        "{}",
        h.text()
    );

    let redis = at("redis-cache");
    assert!(redis.sees("Redis is not a SQL database"));
    assert!(redis.button("Run").is_none());
    sound(&redis);
}

// ---- backups ----

#[test]
fn a_backup_by_hand_and_what_happens_when_the_target_is_away() {
    let mut h = at("pg-scratch");
    h.press("Back up now").wait(8);
    let newest = db(&h, "pg-scratch").backups[0].clone();
    assert_eq!(
        (newest.kind, newest.state.clone()),
        (BackupKind::Manual, BackupState::Done)
    );
    assert!(h.sees(&format!(
        "Backup {} is done. It is copied to s3://havn-backups/databases next.",
        newest.id
    )));

    h.press_in(&newest.id.to_string(), "Download").wait(1);
    assert!(
        h.sees(&format!(
            "A download link for backup {} of pg-scratch was made.",
            newest.id
        )),
        "{}",
        h.text()
    );

    h.happen(Scenario::Named("The next database backup fails"))
        .wait(1);
    h.press("Back up now").wait(8);
    assert!(matches!(
        db(&h, "pg-scratch").backups[0].state,
        BackupState::Failed(_)
    ));
    assert!(
        h.sees("The backup failed: the database closed the connection half way. The database itself is fine."),
        "{}",
        h.text()
    );
    let failed = db(&h, "pg-scratch").backups[0].id.to_string();
    assert!(
        !row_button(&h, &failed, "Download").unwrap().is_enabled(),
        "a failed backup has nothing to download"
    );
    sound(&h);

    // A target that is away keeps no backup from being taken.
    h.happen(Scenario::Named("The backup target stops answering"))
        .press("Back up now")
        .wait(8);
    let newest = db(&h, "pg-scratch").backups[0].clone();
    assert_eq!((newest.state, newest.copied), (BackupState::Done, None));
    assert!(h.sees("not copied yet"), "{}", h.text());
    h.open(Route::Databases);
    assert!(h.sees("Nothing is copied to s3://havn-backups/databases since"));
    assert!(h.sees("it did not answer"));
    sound(&h);
    h.open(Route::Attention(AttentionTab::Now));
    assert!(
        h.sees("Nothing is copied to s3://havn-backups/databases"),
        "{}",
        h.text()
    );
    h.press("Open databases");
    assert_eq!(h.ui.route, Route::Databases);
    h.happen(Scenario::Named("The backup target answers again"))
        .wait(3);
    assert!(!h.sees("Nothing is copied to"), "{}", h.text());

    // Copying stops for good only after asking.
    h.press("Stop copying").press("Keep copying");
    assert!(h.world.data.databases.elsewhere().is_some());
    h.press("Stop copying")
        .press_in_dialog("Stop copying")
        .wait(1);
    assert!(h.world.data.databases.elsewhere().is_none());
    assert!(h.sees("nowhere yet"), "{}", h.text());
    sound(&h);
}

#[test]
fn nightly_backups_are_switched_off_only_after_asking() {
    let mut h = at("pg-scratch");
    h.press("Nightly backups");
    assert!(h.sent().is_empty());
    assert!(h.sees("Stop the nightly backups of pg-scratch?"));
    h.press("Stop nightly backups").wait(1);
    assert!(!db(&h, "pg-scratch").nightly);
    assert!(h.sees("Only backups made by hand protect it."));
    h.happen(Scenario::Named("It is 03:10: the nightly backups run"))
        .wait(1);
    assert_eq!(db(&h, "pg-scratch").backups.len(), 14, "none was added");

    h.press("Nightly backups").wait(1);
    assert!(
        db(&h, "pg-scratch").nightly,
        "switching them back on needs no question"
    );
}

#[test]
fn old_backups_go_at_night_but_never_the_newest() {
    let mut h = at("pg-scratch");
    h.press("Nightly backups")
        .press("Stop nightly backups")
        .wait(1);
    let database = h
        .world
        .data
        .databases
        .list
        .iter_mut()
        .find(|database| database.name == "pg-scratch")
        .unwrap();
    for backup in &mut database.backups {
        backup.at = backup.at.minus(std::time::Duration::from_secs(30 * 86_400));
    }
    let newest = database.backups[0].id;
    h.happen(Scenario::Named("It is 03:10: the nightly backups run"))
        .wait(1);
    let left = &db(&h, "pg-scratch").backups;
    assert_eq!(left.len(), 1, "{left:?}");
    assert_eq!(left[0].id, newest);
}

#[test]
fn a_restore_can_be_tested_before_any_test_failed() {
    let mut h = at("pg-scratch");
    assert!(!db(&h, "pg-scratch").test_failed());
    h.press("Test a restore now").wait(1);
    assert!(h.sees("pg-scratch is having a restore tested"));
    assert!(!why_off(&h, "Test a restore now").is_empty());
}

#[test]
fn a_restore_is_not_tested_on_a_server_that_went_quiet() {
    let mut h = at("pg-shop");
    h.press("Test a restore now");
    h.happen(Scenario::NodeStopsReporting("tor-1".into()))
        .wait(1);
    assert!(
        h.sees("tor-1 is not reporting, so pg-shop cannot be reached. Nothing was changed."),
        "{}",
        h.text()
    );
    assert!(db(&h, "pg-shop").operation.is_none());
}

#[test]
fn testing_the_newest_backup_clears_the_failed_restore_test() {
    let mut h = at("pg-shop");
    assert!(h.sees("The last restore test failed"));
    assert_eq!(h.frame().page.status.unwrap().label, "Restore test failed");
    h.press("Test the newest backup now").wait(1);
    assert!(h.sees("pg-shop is having a restore tested"));
    h.wait(10);
    assert!(
        h.sees("restores cleanly. Backups from then on can be relied on."),
        "{}",
        h.text()
    );
    assert!(!db(&h, "pg-shop").test_failed());
    assert_eq!(h.frame().page.status.unwrap().label, "Ready");
    h.open(Route::Databases);
    assert!(!h.sees("the last restore test failed"));
}

// ---- apps, limits, deleting ----

#[test]
fn unlinking_asks_first_and_linking_a_second_database_of_a_kind_is_refused() {
    let mut h = at("pg-shop");
    h.press_in("shop", "Unlink");
    assert!(h.sees("shop loses its DATABASE_URL and restarts without it."));
    h.press_in_dialog("Unlink").wait(1);
    assert!(db(&h, "pg-shop").apps.is_empty());
    assert!(h.sees("No app uses it"));

    let mut h = at("pg-scratch");
    h.type_into("Link an app", "shop").press("Link").wait(1);
    assert!(
        h.sees("shop already gets its DATABASE_URL from pg-shop. Unlink pg-shop first."),
        "{}",
        h.text()
    );
    assert!(db(&h, "pg-scratch").apps.is_empty());
    h.type_into("Link an app", "docs").press("Link").wait(1);
    assert_eq!(db(&h, "pg-scratch").apps, vec!["docs".to_owned()]);
    sound(&h);
}

#[test]
fn limits_cannot_go_below_what_is_used_or_above_what_the_server_has() {
    let mut h = at("pg-shop");
    h.press("Change limits")
        .type_into("Disk, in GiB", "1")
        .press("Save limits");
    assert!(
        h.sees("It holds 6.1 GiB, so the disk cannot go below that."),
        "{}",
        h.text()
    );
    assert!(h.sent().is_empty());

    h.type_into("Disk, in GiB", "60")
        .type_into("Memory, in MiB", "60000")
        .press("Save limits")
        .wait(1);
    assert!(h.sees("of memory free"), "{}", h.text());
    assert_eq!(
        db(&h, "pg-shop").disk,
        ByteSize::gib(50),
        "refused as a whole"
    );

    h.type_into("Memory, in MiB", "4096")
        .press("Save limits")
        .wait(1);
    assert_eq!(db(&h, "pg-shop").disk, ByteSize::gib(60));
    assert!(
        h.button("Save limits").is_none(),
        "the form closes once saved"
    );
}

#[test]
fn a_new_memory_limit_restarts_the_database_and_the_form_says_so_first() {
    let mut h = at("pg-shop");
    h.press("Change limits")
        .type_into("Memory, in MiB", "5120")
        .type_into("Disk, in GiB", "60");
    assert!(h.sees("New memory restarts the database"));
    h.press("Save limits").wait(1);
    assert!(
        h.sees("pg-shop is being restarted with 5 GiB of memory"),
        "{}",
        h.text()
    );
    assert_eq!(h.frame().page.status.unwrap().label, "Restarting");
    h.type_into("Query", "select * from orders")
        .press("Run")
        .wait(1);
    assert!(h.sees("pg-shop does not answer while it is being restarted"));
    h.wait(8);
    assert!(h.sees("pg-shop was restarted and has 5 GiB of memory now."));
    assert_eq!(db(&h, "pg-shop").memory, ByteSize::gib(5));
    sound(&h);
}

#[test]
fn deleting_wants_the_name_typed_and_keeps_the_backups() {
    let mut h = at("pg-scratch");
    h.press("Delete this database");
    assert!(h.sees("Delete the database pg-scratch?"));
    assert!(
        h.sees("Its backup files, for 30 days, under pg-scratch on ")
            && h.sees("Havn cannot bring the database back from them by itself."),
        "{}",
        h.text()
    );
    assert!(why_off(&h, "Delete database").contains("Type pg-scratch to confirm."));
    h.type_into("Type pg-scratch to confirm", "pg-scratch")
        .press("Delete database")
        .wait(1);
    assert_eq!(h.ui.route, Route::Databases);
    assert!(h.world.data.databases.get("pg-scratch").is_none());
    assert!(h.sees("Deleted, backups still kept"));
    assert!(h.sees("14 backups, until 18 Jan"), "{}", h.text());
    sound(&h);

    h.open(Route::DatabaseNew(None))
        .type_into("Name", "pg-scratch");
    assert!(h.sees("A deleted database called pg-scratch still has backups."));
}

#[test]
fn deleting_a_database_an_app_uses_needs_saying_that_the_app_may_break() {
    let mut h = at("pg-shop");
    h.press("Delete this database")
        .type_into("Type pg-shop to confirm", "pg-shop");
    assert!(h.sees("Still linked to shop."));
    assert!(
        why_off(&h, "Delete database")
            .contains("Unlink the apps first, or say that they may break.")
    );

    // Asked without that, the server refuses.
    h.world.submit(
        9_001,
        Command::Databases(Cmd::Delete {
            name: "pg-shop".into(),
            apps_may_break: false,
        }),
    );
    h.wait(1);
    assert!(h.world.data.databases.get("pg-shop").is_some());
    // The typed name survives the wait: the question is still open.
    assert!(h.sees("Delete the database pg-shop?"));

    h.press("shop may break").press("Delete database").wait(1);
    assert!(h.world.data.databases.get("pg-shop").is_none());
    assert_eq!(h.ui.route, Route::Databases);
}

#[test]
fn a_database_deleted_by_someone_else_becomes_a_page_that_says_so() {
    let mut h = at("pg-scratch");
    h.press("Delete this database");
    h.world
        .data
        .databases
        .list
        .retain(|database| database.name != "pg-scratch");
    h.wait(1);
    assert!(h.frame().page.missing);
    assert!(h.frame().page.dialog.is_none(), "the question goes with it");
    assert!(h.sees("There is no database called pg-scratch"));
}

#[test]
fn a_question_about_one_database_never_shows_on_another() {
    let mut h = at("pg-shop");
    h.press("Delete this database")
        .type_into("Type pg-shop to confirm", "pg-shop");
    h.open(Route::Database("pg-scratch".into()));
    assert!(h.frame().page.dialog.is_none());
    h.press("Delete this database");
    assert!(
        why_off(&h, "Delete database").contains("Type pg-scratch"),
        "what was typed for another one is gone"
    );
}

#[test]
fn an_app_deleted_meanwhile_drops_out_of_what_uses_the_database() {
    let mut h = at("pg-shop");
    h.happen(Scenario::ColleagueDeletes("shop".into())).wait(2);
    assert!(h.sees("used by no app"), "{}", h.text());
    assert!(db(&h, "pg-shop").apps.is_empty());
    sound(&h);
    h.open(Route::Databases);
    sound(&h);
}

#[test]
fn a_disk_that_is_nearly_full_says_what_happens_at_the_end() {
    let mut h = at("pg-booking");
    h.happen(Scenario::Named("The disk of pg-booking is nearly full"))
        .wait(1);
    assert!(h.sees("The disk is 97% full."), "{}", h.text());
    assert!(h.sees("At 100% it refuses to write"));
    assert_eq!(h.frame().page.status.unwrap().label, "Disk nearly full");
    // An upgrade into new files needs room beside the data, and says so.
    for node in &mut h.world.data.cluster.nodes {
        node.disk_used = node.disk;
    }
    h.type_into("Upgrade to", "17.12")
        .press("Check first")
        .wait(1);
    let why = "a backup, a copy on its way and the new files, each of which may take what pg-booking holds.";
    assert!(h.sees(why), "{}", h.text());
}

#[test]
fn an_upgrade_does_not_start_a_server_without_memory_for_it() {
    let mut h = at("pg-booking");
    for node in &mut h.world.data.cluster.nodes {
        node.host_memory = node.memory;
    }
    h.type_into("Upgrade to", "17.12")
        .press("Check first")
        .wait(1);
    assert!(
        h.sees("of memory free, and this upgrade needs"),
        "{}",
        h.text()
    );
    assert!(h.sees("17.12 runs beside pg-booking until it takes its place"));
    assert!(db(&h, "pg-booking").operation.is_none());
}

// ---- object storage ----

fn bucket<'a>(h: &'a Harness, name: &str) -> &'a storage::Bucket {
    h.world.data.storage.bucket(name).unwrap()
}

#[test]
fn storage_shows_buckets_and_flags_what_is_public_or_nearly_full() {
    let h = Harness::at(Route::Storage);
    assert!(h.sees("shop-media is public."));
    assert!(
        h.sees("booking-attachments is nearly full: 9.6 GiB of 10 GiB."),
        "{}",
        h.text()
    );
    assert!(
        h.sees("Every night, to s3://havn-backups/databases, kept 14 days. Not copied: scratch.")
    );
    assert!(
        h.sees("not needed any more?"),
        "a key unused for months is called out"
    );
    sound(&h);

    let empty = Harness::with(World::first_run(), Route::Storage);
    assert!(empty.sees("No buckets yet"));
    assert!(empty.sees("No keys"));
    sound(&empty);
}

#[test]
fn creating_a_bucket_checks_the_name() {
    let mut h = Harness::at(Route::Storage);
    h.press("Create bucket");
    assert!(h.sees("A bucket needs a name."));
    for (name, why) in [
        ("ab", "Between 3 and 63 characters."),
        ("has.dots", "Only lower-case letters, digits and dashes."),
        ("-edge", "cannot start or end with a dash"),
        ("scratch", "There is already a bucket called scratch."),
    ] {
        h.type_into("Name", name).press("Create bucket");
        assert!(h.sees(why), "{name}: {}", h.text());
    }
    assert!(h.sent().is_empty());
    h.type_into("Name", "Invoice-PDFs")
        .press("Create bucket")
        .wait(1);
    assert!(
        !bucket(&h, "invoice-pdfs").public,
        "a new bucket is private"
    );
    assert!(h.sees("Created the bucket invoice-pdfs."));
    sound(&h);
}

#[test]
fn a_new_secret_is_shown_once_to_the_visit_that_made_it() {
    let mut h = Harness::at(Route::Storage);
    h.press("Create key");
    assert!(h.sees("Say what the key is for"));
    assert!(h.sent().is_empty());
    h.type_into("What it is for", "billing uploads")
        .type_into("Opens", "scratch")
        .press("Create key")
        .wait(1);
    let fresh = h.world.data.storage.fresh.clone().unwrap();
    assert!(h.sees(&fresh.secret), "{}", h.text());
    assert!(h.sees("Shown this once"));
    sound(&h);

    // Leaving and coming back does not show it again, nor does anyone else see it.
    let other = Harness::with(h.world.clone(), Route::Storage);
    assert!(!other.sees(&fresh.secret));
    let mut back = h.clone();
    back.open(Route::Databases).open(Route::Storage);
    assert!(!back.sees(&fresh.secret));

    h.press("I have copied it").wait(1);
    assert!(h.world.data.storage.fresh.is_none());
    assert!(!h.sees(&fresh.secret));
}

#[test]
fn a_secret_nobody_confirmed_is_forgotten_by_itself() {
    let mut h = Harness::at(Route::Storage);
    h.type_into("What it is for", "billing")
        .press("Create key")
        .wait(1);
    assert!(h.world.data.storage.fresh.is_some());
    h.wait(121);
    assert!(h.world.data.storage.fresh.is_none());
    assert!(!h.sees("Shown this once"));
}

#[test]
fn rotating_and_revoking_a_key_ask_first() {
    let mut h = Harness::at(Route::Storage);
    let id = h.world.data.storage.keys[0].id.clone();
    h.press_in(&id, "Rotate");
    assert!(h.sent().is_empty());
    assert!(h.sees("The secret it has now."));
    h.press("Rotate the key").wait(1);
    assert_eq!(h.world.data.storage.fresh.as_ref().unwrap().id, id);
    assert!(h.sees("Shown this once"));

    h.press_in(&id, "Revoke");
    assert!(h.sees("A revoked key cannot be brought back."));
    h.press("Revoke the key").wait(1);
    assert!(h.world.data.storage.key(&id).is_none());
    assert!(
        !h.sees("Shown this once"),
        "the secret of a revoked key is not kept on screen"
    );
    sound(&h);
}

#[test]
fn making_a_bucket_private_or_public_asks_both_ways() {
    let mut h = Harness::at(Route::Storage);
    h.press_in("shop-media", "Manage").press("Make it private");
    assert!(h.sees("Every link to an object in it that is out there now"));
    h.press_in_dialog("Make it private").wait(1);
    assert!(!bucket(&h, "shop-media").public);
    assert!(!h.sees("shop-media is public."));

    h.press("Make it public");
    assert!(h.sees("to anyone who has or guesses an address"));
    h.press("Cancel");
    assert!(!bucket(&h, "shop-media").public);
    assert!(h.sent().len() == 1, "only the first change was sent");
}

#[test]
fn a_lifecycle_rule_says_what_it_deletes_before_it_is_set() {
    let mut h = Harness::at(Route::Storage);
    h.press_in("old-exports", "Manage").press("Set the rule");
    assert!(h.sees("A whole number of days, from 1 to 3650."));
    h.type_into("Delete objects older than, in days", "soon")
        .press("Set the rule");
    assert!(h.frame().page.dialog.is_none());
    h.type_into("Delete objects older than, in days", "350")
        .press("Set the rule");
    assert!(h.sees("Delete objects in old-exports after 350 days?"));
    assert!(
        h.sees("Every object last written longer ago than that goes in the first pass. It holds 1804 now."),
        "{}",
        h.text()
    );
    assert!(h.sent().is_empty());
    h.press_in_dialog("Set the rule").wait(1);
    assert_eq!(bucket(&h, "old-exports").expire_days, Some(350));
    h.happen(Scenario::Named("It is 03:10: the nightly backups run"));
    assert_eq!(bucket(&h, "old-exports").objects, 902);

    h.press("Stop deleting by age").wait(1);
    assert_eq!(bucket(&h, "old-exports").expire_days, None);
    sound(&h);
}

#[test]
fn a_bucket_is_copied_and_put_back_and_says_when_it_cannot_be() {
    let mut h = Harness::at(Route::Storage);
    h.press_in("old-exports", "Manage");
    let copies = bucket(&h, "old-exports").copies.len();
    h.press("Copy it now").wait(6);
    assert_eq!(bucket(&h, "old-exports").copies.len(), copies + 1);

    h.press("Empty it")
        .type_into("Type old-exports to confirm", "old-exports");
    assert!(h.sees("can be put back for 14 days"), "{}", h.text());
    h.press("Empty the bucket").wait(1);
    let newest = bucket(&h, "old-exports").copies[0];
    h.press_in(&newest.as_millis().to_string(), "Put back")
        .press_in_dialog("Put it back")
        .wait(1);
    assert!(h.sees("It is being put back to how it was on"));
    h.wait(6);
    assert!(h.sees("1804 objects of old-exports are as they were on"));
    assert_eq!(bucket(&h, "old-exports").objects, 1_804);
    sound(&h);

    h.happen(Scenario::Named("The backup target stops answering"))
        .press("Copy it now")
        .wait(6);
    assert!(
        h.sees("It cannot be copied to s3://havn-backups/databases since"),
        "{}",
        h.text()
    );
    sound(&h);
    h.open(Route::Attention(AttentionTab::Now));
    assert!(h.sees("The bucket old-exports is not copied"));
    h.press("Open object storage");
    assert_eq!(h.ui.route, Route::Storage);
    h.happen(Scenario::Named("The backup target answers again"))
        .wait(6);
    assert!(bucket(&h, "old-exports").copy_failing.is_none());

    // A key that may not delete keeps nothing from being copied.
    h.happen(Scenario::Named(
        "The backup target lets Havn delete nothing",
    ))
    .wait(1);
    let notice = "Old copies cannot be deleted at s3://havn-backups/databases since";
    assert!(h.sees(notice), "{}", h.text());
    h.press_in("old-exports", "Manage")
        .press("Copy it now")
        .wait(6);
    assert_eq!(bucket(&h, "old-exports").copies.len(), copies + 3);
    h.open(Route::Databases);
    assert!(h.sees(notice), "{}", h.text());
    sound(&h);
    h.happen(Scenario::Named("The backup target lets Havn delete again"))
        .open(Route::Storage)
        .wait(1);
    assert!(!h.sees(notice), "{}", h.text());

    h.press_in("old-exports", "Manage")
        .press("Stop copying it")
        .press_in_dialog("Stop copying")
        .wait(1);
    assert!(h.sees("Not copied: old-exports, scratch."), "{}", h.text());
    h.press("Copy it every night").wait(1);
    assert!(bucket(&h, "old-exports").copied);
    sound(&h);
}

#[test]
fn a_bucket_put_back_under_a_rule_says_that_old_objects_go_again() {
    let mut h = Harness::at(Route::Storage);
    h.press_in("old-exports", "Manage");
    let newest = bucket(&h, "old-exports").copies[0];
    let row = newest.as_millis().to_string();
    h.press_in(&row, "Put back");
    assert!(!h.sees("Goes again"), "nothing is deleted by age yet");
    h.press("Cancel");

    h.type_into("Delete objects older than, in days", "350")
        .press("Set the rule")
        .press_in_dialog("Set the rule")
        .wait(1);
    h.happen(Scenario::Named("It is 03:10: the nightly backups run"))
        .wait(6);
    assert_eq!(bucket(&h, "old-exports").objects, 902);

    h.press_in(&row, "Put back");
    assert!(
        h.sees("Objects in old-exports are deleted once they are 350 days old"),
        "{}",
        h.text()
    );
    h.press_in_dialog("Put it back").wait(6);
    assert_eq!(bucket(&h, "old-exports").objects, 1_804);
    assert!(
        h.sees("902 of them are older than 350 days and will be deleted the next night"),
        "{}",
        h.text()
    );
    sound(&h);
    h.happen(Scenario::Named("It is 03:10: the nightly backups run"));
    assert_eq!(bucket(&h, "old-exports").objects, 902);
}

#[test]
fn another_storage_under_the_same_address_is_another_target() {
    let mut h = Harness::at(Route::Storage);
    let known = |h: &Harness| {
        let data = &h.world.data.databases;
        let backups = data.list.iter().flat_map(|database| &database.backups);
        backups.filter(|backup| data.is_copied(backup)).count()
    };
    assert!(known(&h) > 0 && !bucket(&h, "shop-media").copies.is_empty());
    let set = |h: &mut Harness, user: &str, endpoint: &str| {
        let login = Login {
            user: user.to_owned(),
            secret: "secret".to_owned(),
            endpoint: endpoint.to_owned(),
            region: String::new(),
        };
        let url = "s3://havn-backups/databases".to_owned();
        let command = Cmd::SetTarget {
            url,
            login: Some(login),
        };
        h.world.submit(9_000, Command::Databases(command));
        h.wait(1);
    };
    let account = h.world.data.databases.account.clone().unwrap();
    let before = known(&h);
    set(&mut h, "ANOTHERKEY", &account.endpoint);
    assert_eq!(known(&h), before, "another key to the same place");
    assert!(!bucket(&h, "shop-media").copies.is_empty());

    set(&mut h, &account.user, "https://s3.other.example");
    let again = known(&h);
    assert!(again < 3, "nothing is known to be there: {again}");
    assert!(bucket(&h, "shop-media").copies.is_empty());
    h.wait(3);
    assert!(known(&h) > again, "they are sent again");
}

#[test]
fn a_bucket_is_deleted_only_when_unused_and_empty_and_emptying_wants_the_name() {
    let mut h = Harness::at(Route::Storage);
    h.press_in("shop-media", "Manage");
    assert!(why_off(&h, "Delete the bucket").contains("shop uses it."));

    h.press_in("old-exports", "Manage");
    assert!(
        why_off(&h, "Delete the bucket").contains("It still holds 1804 objects. Empty it first.")
    );
    h.press("Empty it");
    assert!(h.sees("Delete everything in old-exports?"));
    assert!(why_off(&h, "Empty the bucket").contains("Type old-exports to confirm."));
    h.type_into("Type old-exports to confirm", "old-exports")
        .press("Empty the bucket")
        .wait(1);
    assert_eq!(bucket(&h, "old-exports").objects, 0);
    assert!(why_off(&h, "Empty it").contains("already empty"));

    h.press("Delete the bucket")
        .press_in_dialog("Delete the bucket")
        .wait(1);
    assert!(h.world.data.storage.bucket("old-exports").is_none());
    assert!(
        !h.sees("Settings of old-exports"),
        "its settings close with it"
    );
    sound(&h);
}

#[test]
fn deleting_a_bucket_takes_the_keys_that_opened_only_it() {
    let mut h = Harness::at(Route::Storage);
    let scratch_keys = |h: &Harness| {
        h.world
            .data
            .storage
            .keys
            .iter()
            .filter(|key| key.bucket == "scratch")
            .count()
    };
    assert_eq!(scratch_keys(&h), 1);
    h.press_in("scratch", "Manage")
        .press("Delete the bucket")
        .press_in_dialog("Delete the bucket")
        .wait(1);
    assert_eq!(scratch_keys(&h), 0);
    assert_eq!(h.world.data.storage.keys.len(), 7);
}

#[test]
fn a_bucket_deleted_by_someone_else_takes_its_settings_and_question_off_the_screen() {
    let mut h = Harness::at(Route::Storage);
    h.press_in("scratch", "Manage").press("Delete the bucket");
    h.world
        .data
        .storage
        .buckets
        .retain(|bucket| bucket.name != "scratch");
    h.wait(1);
    assert!(h.frame().page.dialog.is_none());
    assert!(!h.sees("Settings of scratch"));
    sound(&h);
}

#[test]
fn a_size_limit_is_raised_but_never_set_below_what_is_there() {
    let mut h = Harness::at(Route::Storage);
    h.press_in("booking-attachments", "Manage");
    h.type_into("Size limit, in GiB", "5")
        .press("Save the limit");
    assert!(
        h.sees("It already holds 9.6 GiB, so the limit cannot be below that."),
        "{}",
        h.text()
    );
    assert!(h.sent().is_empty());
    h.type_into("Size limit, in GiB", "many")
        .press("Save the limit");
    assert!(h.sees("A whole number of GiB, from 1 to 10000."));
    h.type_into("Size limit, in GiB", "20")
        .press("Save the limit")
        .wait(1);
    assert_eq!(
        bucket(&h, "booking-attachments").limit,
        Some(ByteSize::gib(20))
    );
    assert!(!h.sees("booking-attachments is nearly full"));
    h.press("Remove the limit").wait(1);
    assert_eq!(bucket(&h, "booking-attachments").limit, None);
    sound(&h);
}

#[test]
fn a_full_bucket_and_an_app_that_is_gone() {
    let mut h = Harness::at(Route::Storage);
    h.happen(Scenario::Named(
        "booking-attachments reaches its size limit",
    ))
    .wait(1);
    assert!(h.sees("booking-attachments is full."), "{}", h.text());
    assert!(h.sees("Uploads to it are refused until something is deleted or its limit is raised."));

    h.happen(Scenario::ColleagueDeletes("reports".into()))
        .wait(2);
    assert!(bucket(&h, "reports-archive").apps.is_empty());
    h.press_in("reports-archive", "Manage");
    assert!(
        why_off(&h, "Delete the bucket").contains("Empty it first"),
        "no app stands in the way any more"
    );
    sound(&h);
}

// ---- pressing everything ----
//
// Each search starts close to what it is meant to reach and is kept small:
// a page here has dozens of controls, and every one is tried from every
// screen that is opened.

fn clean(name: &str, harness: &Harness, states: usize, depth: usize, reaches: &[&str]) {
    let report = harness.explore(states, depth);
    assert!(
        report.problems.is_empty(),
        "{name}: {} problems in {} screens, {} steps:\n{}",
        report.problems.len(),
        report.states,
        report.steps,
        report.list()
    );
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
fn exploring_the_list_and_the_form() {
    let mut editing = Harness::at(Route::Databases);
    editing
        .press("Change where backups go")
        .type_into("Backup target", "s3://elsewhere/db")
        .type_into("Secret key", "a secret");
    clean("list", &Harness::at(Route::Databases), 40, 2, &[]);
    clean(
        "list, editing the target",
        &editing,
        20,
        1,
        &["set_backup_target"],
    );
    clean(
        "new",
        &Harness::at(Route::DatabaseNew(None)),
        100,
        2,
        &["create_database"],
    );
}

#[test]
fn exploring_one_database() {
    clean(
        "pg-scratch",
        &at("pg-scratch"),
        80,
        2,
        &[
            "reveal_database_password",
            "backup_database",
            "download_backup",
            "query_database",
            "link_database",
            "restore_database_as_copy",
        ],
    );
    clean(
        "pg-shop",
        &at("pg-shop"),
        60,
        2,
        &["check_database_upgrade", "test_database_restore"],
    );
    clean("redis-cache", &at("redis-cache"), 40, 2, &[]);
    clean("mysql-crm", &at("mysql-crm"), 30, 2, &[]);
}

#[test]
fn exploring_reaches_what_destroys_only_through_its_question() {
    // Each starts with the question open, so the search has the depth
    // left for the typed name and the answer.
    let asked = |name: &str, steps: &[&str]| {
        let mut h = at(name);
        for step in steps {
            h.press(step);
        }
        h
    };
    clean(
        "delete",
        &asked("pg-scratch", &["Delete this database"]),
        30,
        2,
        &["delete_database"],
    );
    // With an app linked, the name alone is not enough. The name is typed
    // here because the search tells screens apart by what can be pressed,
    // and a switch that is on looks the same to it until that changes.
    let mut linked = asked("pg-shop", &["Delete this database"]);
    linked.type_into("Type pg-shop to confirm", "pg-shop");
    clean("delete, linked", &linked, 10, 2, &["delete_database"]);
    clean(
        "rotate",
        &asked("mysql-crm", &["Change the password"]),
        10,
        1,
        &["rotate_database_password"],
    );
    clean(
        "nightly off",
        &asked("redis-cache", &["Nightly backups"]),
        10,
        1,
        &["nightly_backups_off"],
    );
    clean(
        "restore over live",
        &asked(
            "pg-scratch",
            &[
                "5 minutes ago",
                "Over the live data",
                "Restore over the live data",
            ],
        ),
        30,
        2,
        &["restore_database_over_live"],
    );

    let mut checked = at("pg-shop");
    checked
        .press("Check first")
        .wait(8)
        .press("Upgrade to 15.20");
    clean("upgrade", &checked, 10, 1, &["upgrade_database"]);

    let mut unlinking = at("pg-shop");
    unlinking.press_in("shop", "Unlink");
    clean("unlink", &unlinking, 10, 1, &["unlink_database"]);

    // A copy, and pointing the app at it.
    let mut copy = at("pg-shop");
    copy.press("An hour ago")
        .press("Restore as a copy")
        .wait(14)
        .open(Route::Database("pg-shop-restored".into()));
    clean("a copy", &copy, 40, 2, &["point_app_at_database"]);
}

#[test]
fn exploring_object_storage() {
    clean(
        "storage",
        &Harness::at(Route::Storage),
        80,
        2,
        &[
            "create_bucket",
            "create_storage_key",
            "rotate_storage_key",
            "revoke_storage_key",
        ],
    );

    let managing = |bucket: &str| {
        let mut h = Harness::at(Route::Storage);
        h.press_in(bucket, "Manage");
        h
    };
    clean(
        "managing shop-media",
        &managing("shop-media"),
        50,
        2,
        &["make_bucket_private"],
    );
    clean(
        "managing scratch",
        &managing("scratch"),
        50,
        2,
        &["delete_bucket", "make_bucket_public"],
    );
    clean(
        "managing reports-archive",
        &managing("reports-archive"),
        30,
        1,
        &["clear_bucket_lifecycle"],
    );
    clean(
        "managing booking-attachments",
        &managing("booking-attachments"),
        30,
        1,
        &["clear_bucket_limit"],
    );

    let mut emptying = managing("old-exports");
    emptying
        .press("Empty it")
        .type_into("Type old-exports to confirm", "old-exports");
    clean("emptying", &emptying, 10, 1, &["empty_bucket"]);

    let mut rule = managing("old-exports");
    rule.type_into("Delete objects older than, in days", "30")
        .press("Set the rule");
    clean("a lifecycle rule", &rule, 10, 1, &["set_bucket_lifecycle"]);

    let mut fresh = Harness::at(Route::Storage);
    fresh
        .type_into("What it is for", "billing")
        .press("Create key")
        .wait(1);
    clean("a fresh secret", &fresh, 30, 1, &["forget_storage_secret"]);
}

#[test]
fn exploring_on_the_first_day() {
    for (route, reaches) in [
        (Route::Databases, &[][..]),
        (Route::DatabaseNew(None), &["create_database"][..]),
        (Route::Storage, &["create_bucket", "create_storage_key"][..]),
    ] {
        let harness = Harness::with(World::first_run(), route.clone());
        clean(
            &format!("first run at {}", route.path()),
            &harness,
            60,
            2,
            reaches,
        );
    }
    // A database made on the first day, whose backups stay on the server.
    let mut h = Harness::with(World::first_run(), Route::DatabaseNew(None));
    h.type_into("Name", "pg-first")
        .press("Create database")
        .wait(16);
    clean("first database", &h, 60, 2, &["query_database"]);
}

#[test]
fn exploring_on_a_bad_day() {
    let days: [(&str, Scenario); 5] = [
        (
            "a silent server",
            Scenario::NodeStopsReporting("tor-1".into()),
        ),
        ("no connection", Scenario::ConnectionLost),
        ("an ended session", Scenario::SessionEnds),
        (
            "no backup target answering",
            Scenario::Named("The backup target stops answering"),
        ),
        (
            "a restore that breaks off",
            Scenario::Named("The next database restore breaks off half way"),
        ),
    ];
    for (name, scenario) in days {
        for route in [
            Route::Databases,
            Route::Database("pg-shop".into()),
            Route::Storage,
        ] {
            let mut harness = Harness::at(route.clone());
            harness.happen(scenario.clone()).wait(2);
            clean(&format!("{name} at {}", route.path()), &harness, 20, 2, &[]);
        }
    }
    // While something is under way, and after it went wrong.
    let mut busy = at("pg-shop");
    busy.press("Back up now").wait(2);
    clean("while backing up", &busy, 30, 2, &[]);
    let mut creating = Harness::at(Route::DatabaseNew(None));
    creating
        .type_into("Name", "pg-billing")
        .press("Create database")
        .wait(2);
    clean("while being created", &creating, 30, 2, &[]);
    let mut broke = at("pg-shop");
    broke
        .type_into("Moment", "2026-12-13T12:00")
        .press("Restore as a copy")
        .wait(11);
    clean(
        "after a restore broke off",
        &broke,
        30,
        2,
        &["dismiss_database_note"],
    );
    let mut silent_nightly = at("pg-shop");
    silent_nightly.happen(Scenario::NodeStopsReporting("tor-1".into()));
    silent_nightly
        .happen(Scenario::Named("It is 03:10: the nightly backups run"))
        .wait(1);
    clean("after a missed night", &silent_nightly, 20, 2, &[]);
}

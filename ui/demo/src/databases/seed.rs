//! The databases the simulation starts with.

use std::time::Duration;

use havn_types::{ByteSize, Timestamp};
use havn_ui_core::clock::Zone;
use havn_ui_core::data::databases::{
    Backup, BackupKind, BackupState, Database, KEEP_DAYS, Kind, NIGHTLY_AT_SECS, RestoreTest,
    backup_night,
};
use havn_ui_core::data::target::Site;

use super::backups::next_id;
use crate::World;

/// Where the databases' backups are copied to.
const TARGET: &str = "s3://havn-backups/databases";

/// The moment the backups of `night` were due.
fn night_start(night: i64, now: Timestamp) -> Timestamp {
    let offset = i64::from(Zone::Faroe.offset_minutes(now)) * 60_000;
    Timestamp::from_millis(night * 86_400_000 + NIGHTLY_AT_SECS * 1_000 - offset)
}

/// When the backups of the last [`KEEP_DAYS`] nights were due, newest first.
pub(crate) fn last_nights(now: Timestamp) -> impl Iterator<Item = Timestamp> {
    let tonight = backup_night(Zone::Faroe, now);
    (0..KEEP_DAYS as i64).map(move |nights_ago| night_start(tonight - nights_ago, now))
}

pub fn seed(world: &mut World) {
    let now = world.now();
    let tonight = backup_night(Zone::Faroe, now);
    let created = world.ago(400 * 86_400);
    let gib = ByteSize::gib;
    let tenth_gib = |tenths: u64| ByteSize(tenths * 1024 * 1024 * 1024 / 10);

    let mut list = vec![
        Database {
            used: tenth_gib(61),
            apps: vec!["shop".to_owned()],
            extensions: vec!["pg_trgm 1.6".to_owned()],
            ..Database::new(
                "pg-shop",
                Kind::Postgres,
                "15.10",
                "tor-1",
                gib(4),
                gib(50),
                created,
            )
        },
        Database {
            used: tenth_gib(184),
            apps: vec!["booking-api".to_owned()],
            // Not every image of PostgreSQL has this extension, and those
            // Havn offers do not, so its upgrades are blocked.
            extensions: vec!["timescaledb 2.14".to_owned(), "pgcrypto 1.3".to_owned()],
            ..Database::new(
                "pg-booking",
                Kind::Postgres,
                "16.6",
                "tor-1",
                gib(8),
                gib(80),
                created,
            )
        },
        Database {
            used: ByteSize::mib(310),
            apps: vec!["shop".to_owned(), "booking-api".to_owned()],
            ..Database::new(
                "redis-cache",
                Kind::Redis,
                "7.2",
                "tor-1",
                gib(1),
                gib(4),
                created,
            )
        },
        Database {
            used: tenth_gib(27),
            apps: vec!["crm-sync".to_owned()],
            outside_use: Some(
                "10.0.9.14 (the finance reporting tool), last seen at 15:41".to_owned(),
            ),
            ..Database::new(
                "mysql-crm",
                Kind::MySql,
                "8.0",
                "tor-2",
                gib(2),
                gib(20),
                created,
            )
        },
        // Nobody uses this one: it can be deleted without breaking an app.
        Database {
            used: ByteSize::mib(212),
            ..Database::new(
                "pg-scratch",
                Kind::Postgres,
                "18.7",
                "tor-2",
                gib(1),
                gib(5),
                world.ago(20 * 86_400),
            )
        },
    ];

    let account = crate::system::backup_account();
    let site = Site::new(TARGET, Some(&account));
    // Fourteen nights of backups each, and last Sunday's restore tests.
    let sunday = 6; // nights ago
    for database in &mut list {
        for nights_ago in (0..KEEP_DAYS as i64).rev() {
            let id = next_id(world);
            let failed = database.name == "mysql-crm" && nights_ago == 2;
            database.backups.insert(
                0,
                Backup {
                    id,
                    at: night_start(tonight - nights_ago, now),
                    kind: BackupKind::Nightly,
                    size: ByteSize(database.used.bytes() * 2 / 5),
                    state: if failed {
                        BackupState::Failed(
                            "mysqldump lost its connection to the server".to_owned(),
                        )
                    } else {
                        BackupState::Done
                    },
                    tested: match nights_ago {
                        13 => Some(true),
                        n if n == sunday => Some(database.name != "pg-shop"),
                        _ => None,
                    },
                    copied: Some(site.clone()),
                    version: None,
                },
            );
        }
        let tested = database
            .backups
            .iter()
            .find(|backup| backup.at == night_start(tonight - sunday, now));
        if let Some(backup) = tested {
            let ok = backup.tested == Some(true);
            database.restore_test = Some(RestoreTest {
                // Sunday 04:07.
                at: backup.at.plus(Duration::from_secs(57 * 60)),
                backup: backup.id,
                ok,
                note: if ok {
                    "The restored copy matched and answered a query.".to_owned()
                } else {
                    "A checksum did not match in the restored copy: block 4 412 of the table orders.".to_owned()
                },
            });
        }
    }

    world.data.databases.list = list;
    world.data.databases.target = Some(TARGET.to_owned());
    world.data.databases.account = Some(account);
    world.databases.last_backup_night = tonight;
}

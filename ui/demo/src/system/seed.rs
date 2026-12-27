//! Havn as the simulation starts it: on its first day, or months in use.

use havn_types::ByteSize;
use std::time::Duration;

use havn_ui_core::clock::{self, Zone};
use havn_ui_core::data::system::{
    self, Available, Backup, CliLogin, Connected, Freeze, Installation, Key, Login, MetricsDisk,
    Passkey, Registry, Rule, Update, When,
};
use havn_ui_core::data::target::Account;

use crate::World;

const BUILT_IN: &str = "registry.havn.internal";

fn days(count: u64) -> Duration {
    Duration::from_secs(count * 86_400)
}

pub fn seed(world: &mut World) {
    // A fresh installation has no apps, and has not had time for much.
    let first_day = world.data.apps.is_empty();
    let now = world.now();
    let installed = if first_day {
        world.ago(12 * 60)
    } else {
        world.ago(200 * 86_400)
    };

    let mut registries = vec![Registry {
        address: BUILT_IN.to_owned(),
        user: "havn".to_owned(),
        built_in: true,
        unreachable_since: None,
        trouble: None,
        token_expires: None,
        pull_limit: None,
    }];
    if !first_day {
        registries.push(Registry {
            address: "ghcr.io/acme".to_owned(),
            user: "acme-bot".to_owned(),
            built_in: false,
            unreachable_since: None,
            trouble: None,
            token_expires: Some(now.plus(days(12))),
            pull_limit: None,
        });
        registries.push(Registry {
            address: "docker.io".to_owned(),
            user: String::new(),
            built_in: false,
            unreachable_since: None,
            trouble: None,
            token_expires: None,
            pull_limit: Some((37, 100)),
        });
        // The intranet is deployed from an image someone else builds.
        if let Some(app) = world
            .data
            .apps
            .iter_mut()
            .find(|app| app.name == "intranet")
        {
            for release in &mut app.releases {
                release.image = release
                    .image
                    .replace("registry.havn.internal/", "ghcr.io/acme/");
            }
        }
    }

    let mut passkeys = vec![Passkey {
        id: 1,
        name: if first_day {
            "This laptop"
        } else {
            "MacBook, Touch ID"
        }
        .to_owned(),
        added: installed,
        last_used: Some(if first_day {
            installed
        } else {
            world.ago(7 * 3_600 + 46 * 60)
        }),
    }];
    let mut logins = vec![Login {
        id: 1,
        device: "Firefox on macOS".to_owned(),
        address: "10.0.4.17".to_owned(),
        started: if first_day {
            installed
        } else {
            world.ago(7 * 3_600 + 46 * 60)
        },
        last_active: now,
        current: true,
    }];
    if !first_day {
        passkeys.push(Passkey {
            id: 2,
            name: "Security key in the safe".to_owned(),
            added: world.ago(190 * 86_400),
            last_used: Some(world.ago(41 * 86_400)),
        });
        logins.push(Login {
            id: 2,
            device: "Safari on iPhone".to_owned(),
            address: "10.0.7.31".to_owned(),
            started: world.ago(3 * 86_400),
            last_active: world.ago(2 * 3_600),
            current: false,
        });
    }

    world.data.system = system::Data {
        installation: Installation {
            address: "198.51.100.20".to_owned(),
            suffix: "apps.example.com".to_owned(),
            zone: Zone::Faroe,
            data_dir: "/var/lib/havn".to_owned(),
            url: "https://havn.example.com".to_owned(),
        },
        // The simulation pretends to have one.
        connected: Connected { release_feed: true },
        version: "0.9.2".to_owned(),
        running_since: if first_day {
            installed
        } else {
            world.ago(9 * 86_400)
        },
        available: (!first_day).then(|| Available {
            version: "0.9.3".to_owned(),
            note: "A security fix for the build step, and faster log search.".to_owned(),
            not_here: None,
        }),
        checked: Some(world.ago(40 * 60)),
        check_failed: None,
        checking: false,
        by_hand: None,
        update: Update::Idle,
        last_update: None,
        agent_updates: Vec::new(),
        refused_agents: Vec::new(),
        restored: None,
        backup: if first_day {
            Backup {
                data: ByteSize::mib(2),
                ..Backup::default()
            }
        } else {
            Backup {
                target: Some("s3://havn-backups/control-plane".to_owned()),
                account: Some(backup_account()),
                // The top of the hour.
                last: Some(world.ago(58 * 60)),
                size: ByteSize::mib(84),
                running_since: None,
                failing: None,
                restore_tested: Some(clock::utc(2026, 12, 13, 4, 7, 0)),
                restore_failed: None,
                data: ByteSize::mib(84),
            }
        },
        key: Key {
            path: "/etc/havn/master.key".to_owned(),
            changed: installed,
            copy: None,
            earlier_kept: 0,
        },
        metrics: if first_day {
            MetricsDisk {
                used_gib: 0.1,
                total_gib: 100.0,
            }
        } else {
            MetricsDisk {
                used_gib: 212.0,
                total_gib: 350.0,
            }
        },
        registries,
        rules_on: Rule::ALL.to_vec(),
        freezes: if first_day {
            Vec::new()
        } else {
            // Over by the Saturday afternoon the simulation starts on, so
            // deploys are not frozen until someone adds a window.
            vec![Freeze {
                id: 1,
                name: "Friday night".to_owned(),
                when: When::Weekly {
                    from_day: 4,
                    from_hour: 20,
                    to_day: 5,
                    to_hour: 6,
                },
            }]
        },
        passkeys,
        logins,
        notify: system::Notify::default(),
        cli: (!first_day).then(|| CliLogin {
            machine: "tora-laptop".to_owned(),
            since: world.ago(17 * 86_400),
            last_used: world.ago(3 * 3_600),
        }),
        locked_until: None,
    };
    world.system.backup_hour = now.as_millis() / 3_600_000;
    world.system.last_id = 10;
}

/// How Havn gets into the storage that keeps its backups and those of the
/// databases.
pub(crate) fn backup_account() -> Account {
    Account {
        user: "HAVN7Q2M4XKDT9".to_owned(),
        endpoint: "https://s3.eu-north.example.com".to_owned(),
        region: "eu-north-1".to_owned(),
        host_key: None,
    }
}

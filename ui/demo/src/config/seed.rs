//! The settings the seeded apps start out with.

use std::collections::BTreeMap;
use std::time::Duration;

use havn_types::ByteSize;
use havn_ui_core::data::config::{
    Access, Cert, DnsCredential, Domain, DomainState, Failing, Redirect, Variable, Volume,
    default_wildcard,
};

use super::certs::CAA_REASON;
use super::{DAY, days, entry};
use crate::World;

fn plain(world: &World, name: &str, value: &str, by: &str, days_ago: u64) -> Variable {
    Variable {
        name: name.to_owned(),
        value: value.to_owned(),
        secret: false,
        managed: None,
        changed_by: by.to_owned(),
        changed_at: world.ago(days_ago * DAY),
    }
}

fn secret(
    world: &mut World,
    app: &str,
    name: &str,
    value: &str,
    by: &str,
    days_ago: u64,
) -> Variable {
    world
        .config
        .vault
        .push((app.to_owned(), name.to_owned(), value.to_owned()));
    Variable {
        secret: true,
        ..plain(world, name, "", by, days_ago)
    }
}

fn database_url(world: &World, database: &str) -> Variable {
    Variable {
        managed: Some(format!(
            "Havn sets it from the linked database {database}. It changes when the database's password is rotated or the link is removed, on the Databases page."
        )),
        ..plain(
            world,
            "DATABASE_URL",
            &format!("postgres://app:…@{database}.db.havn.internal:5432/app"),
            "Havn",
            200,
        )
    }
}

fn serving(world: &World, host: &str, days_left: u64) -> Domain {
    Domain {
        host: host.to_owned(),
        added: world.ago(120 * DAY),
        state: DomainState::Serving,
        cert: Cert::LetsEncrypt {
            expires: days(world, days_left),
            failing: None,
        },
        switching: false,
        switch_failing: None,
        to_https: true,
    }
}

/// One wildcard certificate covers every app's default address. Wants the
/// installation's settings to be there.
pub fn cover_default_addresses(world: &mut World) {
    let wildcard = default_wildcard(&world.data.system.installation.suffix);
    let domain = serving(world, &wildcard, 74);
    let config = &mut world.data.config;
    config.own.push(domain);
    config.own_dns = DnsCredential::accepted("Cloudflare");
    super::certs::arrange_default_addresses(world);
}

pub fn seed(world: &mut World) {
    let names: Vec<String> = world.data.apps.iter().map(|app| app.name.clone()).collect();
    for name in &names {
        entry(world, name);
    }

    // booking-api: the app the variables and domains examples are about.
    let variables = vec![
        database_url(world, "pg-booking"),
        plain(world, "LOG_LEVEL", "info", "Marin J.", 3),
        plain(world, "QUEUE_CONCURRENCY", "4", "Jógvan H.", 41),
        plain(world, "BOOKING_WINDOW_DAYS", "90", "Marin J.", 3),
        secret(
            world,
            "booking-api",
            "PAYMENT_API_KEY",
            "pk_live_51Jx8tRkQ2mVb7",
            "Jógvan H.",
            180,
        ),
        secret(
            world,
            "booking-api",
            "SENTRY_DSN",
            "https://4f1e@sentry.example.com/12",
            "Marin J.",
            95,
        ),
    ];
    // What v13 ran with: rolling back brings this back.
    let mut before = variables.clone();
    before.retain(|variable| variable.name != "BOOKING_WINDOW_DAYS");
    if let Some(level) = before
        .iter_mut()
        .find(|variable| variable.name == "LOG_LEVEL")
    {
        level.value = "warn".to_owned();
    }
    let failing_since = world.ago(3 * DAY);
    let next_try = world.now().plus(Duration::from_secs(5 * 3_600 + 42 * 60));
    let checked = world.ago(4 * 60);
    world.config.history.insert(
        "booking-api".to_owned(),
        BTreeMap::from([(13, before), (14, variables.clone())]),
    );
    let booking = entry(world, "booking-api");
    booking.variables = variables;
    booking.advisor_applies = vec!["web".to_owned()];
    let mut domains = vec![
        serving(world, "booking.example.com", 61),
        serving(world, "legacy.booking.example.com", 12),
        Domain {
            host: "www.booking.example.com".to_owned(),
            added: world.ago(2 * DAY),
            state: DomainState::PointsElsewhere {
                found: "203.0.113.9".to_owned(),
                checked,
            },
            cert: Cert::None,
            switching: false,
            switch_failing: None,
            to_https: true,
        },
    ];
    if let Cert::LetsEncrypt { failing, .. } = &mut domains[1].cert {
        *failing = Some(Failing {
            since: failing_since,
            reason: CAA_REASON.to_owned(),
            next_try,
        });
    }
    entry(world, "booking-api").domains = domains;

    let variables = vec![
        database_url(world, "pg-shop"),
        plain(world, "NODE_ENV", "production", "Marin J.", 300),
        plain(world, "CURRENCY", "DKK", "Marin J.", 300),
        secret(
            world,
            "shop",
            "STRIPE_SECRET_KEY",
            "sk_live_9aQw31LmZx",
            "Marin J.",
            77,
        ),
    ];
    let domains = vec![
        serving(world, "shop.example.com", 48),
        serving(world, "www.shop.example.com", 48),
    ];
    world
        .config
        .history
        .insert("shop".to_owned(), BTreeMap::from([(31, variables.clone())]));
    let shop = entry(world, "shop");
    shop.variables = variables;
    shop.domains = domains;
    shop.redirects = vec![Redirect {
        from: "www.shop.example.com".to_owned(),
        to: "shop.example.com".to_owned(),
    }];
    shop.advisor_applies = vec!["web".to_owned()];

    // reports: behind an address list, with a volume and its own certificate.
    let variables = vec![plain(world, "REPORT_LOCALE", "fo_FO", "Anna P.", 60)];
    let own = Domain {
        host: "reports.example.com".to_owned(),
        added: world.ago(340 * DAY),
        state: DomainState::Serving,
        cert: Cert::Own {
            issuer: "Example Trust CA".to_owned(),
            expires: days(world, 21),
        },
        switching: false,
        switch_failing: None,
        to_https: true,
    };
    let reports = entry(world, "reports");
    reports.variables = variables;
    reports.domains = vec![own];
    reports.access = Access::Addresses(vec!["10.0.0.0/8".to_owned(), "203.0.113.7".to_owned()]);
    reports.volumes = vec![Volume {
        name: "reports-var-cache-reports".to_owned(),
        process: "web".to_owned(),
        mount: "/var/cache/reports".to_owned(),
        size: ByteSize::gib(20),
        used: Some(ByteSize::mib(7_580)),
        node: "tor-2".to_owned(),
        made: true,
        lost: false,
    }];
    let names = world.data.config.volume_names("reports", "web");
    let containers = world.data.cluster.containers.iter_mut();
    for container in containers.filter(|c| c.app == "reports") {
        container.volumes.clone_from(&names);
    }

    let domain = serving(world, "intranet.example.com", 70);
    let intranet = entry(world, "intranet");
    intranet.domains = vec![domain];
    intranet.access = Access::SignIn;

    let domain = serving(world, "docs.example.com", 33);
    entry(world, "docs").domains = vec![domain];

    // The apps that keep something in a database.
    for app in ["booking-api", "shop", "intranet", "reports"] {
        "bin/migrate".clone_into(&mut entry(world, app).release_command);
    }

    world.config.live_seen = world
        .data
        .apps
        .iter()
        .filter_map(|app| Some((app.name.clone(), app.live?)))
        .collect();
}

//! Who and what is there when the simulation starts: people, invitations,
//! an agent's request, tokens, and what the audit log holds of the days before.

use std::time::Duration;

use havn_types::Timestamp;
use havn_ui_core::data::admin::{
    self, Invitation, Person, Request, RequestState, Scope, Token, TokenKind,
};
use havn_ui_core::data::audit::{self, Via};

use super::DAY;
use crate::World;

pub fn seed(world: &mut World) {
    let now = world.now();
    let you = world.data.session.clone();

    // A fresh installation: the person who installed it, and nothing else.
    if world.data.apps.is_empty() {
        world.data.admin.people = vec![Person {
            name: you.name,
            email: "tora@example.com".to_owned(),
            last_active: now,
        }];
        world.data.admin.sessions.hours = 24;
        return;
    }

    let ago = |seconds: u64| now.minus(Duration::from_secs(seconds));
    let person = |name: &str, email: &str, last_active| Person {
        name: name.to_owned(),
        email: email.to_owned(),
        last_active,
    };
    let data = &mut world.data.admin;
    data.people = vec![
        person(&you.name, "tora@example.com", now),
        person("Marin J.", "marin@example.com", ago(6_907)),
        person("Jógvan H.", "jogvan@example.com", ago(26 * 3_600)),
        person("Anna P.", "anna@example.com", ago(18 * 60)),
    ];
    data.invitations = vec![
        Invitation {
            email: "rannva@example.com".to_owned(),
            by: you.name.clone(),
            sent: ago(2 * DAY),
            expires: admin::invitation_end(ago(2 * DAY)),
        },
        // Sent nine days ago: it stopped working the day before yesterday.
        Invitation {
            email: "oli@example.net".to_owned(),
            by: "Jógvan H.".to_owned(),
            sent: ago(9 * DAY),
            expires: admin::invitation_end(ago(9 * DAY)),
        },
    ];
    data.requests = vec![Request {
        id: 1,
        agent: "ops-agent".to_owned(),
        via: Via::Agent,
        action: "delete_app".to_owned(),
        wants: "delete the app".to_owned(),
        target: "legacy-export".to_owned(),
        reason: "It has been stopped for 40 days and nothing links to it.".to_owned(),
        asked: ago(3 * 3_600),
        state: RequestState::Waiting,
    }];

    let token = |name: &str,
                 kind,
                 scope,
                 by: &str,
                 made: u64,
                 expires: Option<Timestamp>,
                 used: Option<u64>| Token {
        name: name.to_owned(),
        kind,
        scope,
        by: by.to_owned(),
        created: ago(made * DAY),
        expires,
        last_used: used.map(ago),
        trouble: None,
    };
    let in_days = |days: u64| Some(now.plus(Duration::from_secs(days * DAY)));
    let deploy = |apps: &[&str]| Scope::Deploy(apps.iter().map(|app| (*app).to_owned()).collect());
    data.tokens = vec![
        token(
            "grafana-read",
            TokenKind::Service,
            Scope::ReadOnly,
            "Jógvan H.",
            165,
            in_days(200),
            Some(60),
        ),
        token(
            "ci-shop",
            TokenKind::Ci,
            deploy(&["shop", "shop-pr-212"]),
            "Marin J.",
            85,
            in_days(5),
            Some(5 * 3_600),
        ),
        Token {
            trouble: Some("Its nightly image push to booking-api at 02:00 was refused.".to_owned()),
            ..token(
                "ci-booking",
                TokenKind::Ci,
                deploy(&["booking-api"]),
                "Marin J.",
                91,
                Some(ago(DAY)),
                Some(38 * 3_600),
            )
        },
        token(
            "ops-agent",
            TokenKind::Agent,
            Scope::Full,
            &you.name,
            30,
            in_days(60),
            Some(3 * 3_600),
        ),
        token(
            "backup-check",
            TokenKind::Service,
            Scope::ReadOnly,
            "Jógvan H.",
            300,
            None,
            Some(92 * DAY),
        ),
        // One of its apps was deleted long ago; the token still names it.
        token(
            "finance-deploy",
            TokenKind::Ci,
            deploy(&["reports", "old-billing"]),
            "Anna P.",
            20,
            in_days(70),
            Some(3 * DAY),
        ),
    ];
    data.sessions.hours = 24;
    data.audit_older = 18_150;

    // What the audit log holds from the days before, so that every filter
    // has something to find.
    use audit::Result::{Denied, Failed, Succeeded};
    let you = you.name.as_str();
    let earlier: [(u64, &str, Via, &str, &str, audit::Result, &str); 11] = [
        (
            18 * 60,
            "Anna P.",
            Via::WebUi,
            "restart_process",
            "crm-sync / worker",
            Succeeded,
            "",
        ),
        (
            70 * 60,
            "Jógvan H.",
            Via::Cli,
            "release_variables",
            "booking-api",
            Succeeded,
            "LOG_LEVEL: info to debug",
        ),
        (
            4 * 3_600 + 300,
            "ci-shop",
            Via::Api,
            "deploy",
            "shop-pr-212, image shop:pr-212",
            Succeeded,
            "",
        ),
        (
            50_280,
            "ci-booking",
            Via::Api,
            "deploy",
            "booking-api, image booking-api:4f2c1a9",
            Denied("The token ci-booking expired the day before.".to_owned()),
            "",
        ),
        (
            20 * 3_600,
            "Havn",
            Via::Havn,
            "renew_certificate",
            "booking.example.com",
            Succeeded,
            "Valid for 90 more days",
        ),
        (
            DAY + 9_000,
            you,
            Via::WebUi,
            "set_session_length",
            "24 h",
            Succeeded,
            "",
        ),
        (
            2 * DAY,
            you,
            Via::WebUi,
            "invite_person",
            "rannva@example.com",
            Succeeded,
            "",
        ),
        (
            2 * DAY + 3 * 3_600,
            "ops-agent",
            Via::Agent,
            "restart_process",
            "intranet / web",
            Succeeded,
            "",
        ),
        (
            2 * DAY + 6 * 3_600,
            "Anna P.",
            Via::Cli,
            "rollback",
            "reports to v11",
            Failed("v11 never went live, so there is nothing to go back to.".to_owned()),
            "",
        ),
        (
            3 * DAY,
            "Jógvan H.",
            Via::WebUi,
            "revoke_token",
            "old-ci",
            Succeeded,
            "",
        ),
        (
            9 * DAY,
            "Jógvan H.",
            Via::WebUi,
            "invite_person",
            "oli@example.net",
            Succeeded,
            "",
        ),
    ];
    for (seconds, who, via, action, target, result, detail) in earlier {
        world.audit_as(who, via, action, target, result, detail);
        if let Some(entry) = world.data.audit.first_mut() {
            entry.at = ago(seconds);
        }
    }
    // Newest first, whatever order the seeds wrote them in.
    world
        .data
        .audit
        .sort_by_key(|entry| std::cmp::Reverse(entry.at));
}

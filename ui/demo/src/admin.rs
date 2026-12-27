//! People, invitations, tokens and sessions.

mod seed;

use std::time::Duration;

use havn_ui_core::clock::Clock;
use havn_ui_core::data::admin::{
    AUDIT_PAGE, Cmd, Mailed, Person, Request, RequestState, Scope, Token, TokenKind,
    passkey_link_note,
};
use havn_ui_core::data::alerts::channels::ChannelKind;
use havn_ui_core::data::apps::Cmd as AppCmd;
use havn_ui_core::data::audit::{self, Via};
use havn_ui_core::data::{Outcome, Receipt, Refusal, Why};

use crate::{Scenario, World};

pub use seed::seed;

const DAY: u64 = 86_400;

pub fn exec(world: &mut World, command: Cmd) -> Outcome {
    let now = world.now();
    let you = world.actor.name.clone();
    match command {
        Cmd::Invite { email } => {
            world.data.admin.invite(&email, you, now)?;
            Ok(hand_link(world, &email, false))
        }
        Cmd::ResendInvitation { email } => {
            world.data.admin.resend_invitation(&email, now)?;
            Ok(hand_link(world, &email, true))
        }
        Cmd::RevokeInvitation { email } => world.data.admin.revoke_invitation(&email),
        Cmd::LinkPerson { email } => {
            let name = world.data.admin.invite_again(&email, you, now)?;
            let link = invitation_link(world, &email);
            Ok(Receipt::handing(passkey_link_note(&name), link))
        }
        Cmd::RemovePerson { name } => {
            world.data.admin.remove_person(&name, &you)?;
            Ok(Receipt::note(format!(
                "Removed {name}: their sessions ended and they can no longer sign in."
            )))
        }
        Cmd::ApproveRequest { id } => approve(world, id),
        Cmd::DenyRequest { id } => deny(world, id),
        Cmd::CreateToken {
            name,
            kind,
            scope,
            days,
        } => create_token(world, name, kind, scope, days),
        Cmd::RevokeToken { name } => world.data.admin.revoke_token(&name),
        Cmd::SetSessionHours(hours) => world.data.admin.set_session_hours(hours),
        Cmd::SignEveryoneOut => {
            world.data.admin.sessions.everyone_out = Some((you, now));
            // Everyone means everyone: the person who asked signs in again too.
            world.apply(Scenario::SessionEnds);
            Ok(Receipt::note("Everyone was signed out, you included."))
        }
        Cmd::LoadOlderAudit => {
            let count = world.data.admin.audit_older.min(AUDIT_PAGE);
            if count == 0 {
                return Refusal::err(Why::Missing, "There are no older entries.");
            }
            older_entries(world, count);
            Ok(Receipt::silent())
        }
        Cmd::ExportAudit { entries, .. } => {
            let today = Clock::default().civil(now);
            Ok(Receipt::note(format!(
                "Exported {entries} {} as havn-audit-{}-{:02}-{:02}.csv.",
                if entries == 1 { "entry" } else { "entries" },
                today.year,
                today.month,
                today.day
            )))
        }
    }
}

fn create_token(
    world: &mut World,
    name: String,
    kind: TokenKind,
    scope: Scope,
    days: Option<u32>,
) -> Outcome {
    let now = world.now();
    world
        .data
        .admin
        .check_new_token(&name, &scope, &world.data.apps)?;
    let note = format!("Created the token {name}.");
    let secret = format!("havn_{}_{}", kind.slug(), made_up(&name, world.second));
    let token = Token {
        name,
        kind,
        scope,
        by: world.actor.name.clone(),
        created: now,
        expires: days.map(|days| now.plus(Duration::from_secs(u64::from(days) * DAY))),
        last_used: None,
        trouble: None,
    };
    world.data.admin.tokens.insert(0, token);
    Ok(Receipt::handing(note, secret))
}

/// Twelve digits that look like a secret.
fn made_up(key: &str, second: u64) -> String {
    let number = World::noise(key, second) * 281_474_976_710_655.0;
    format!("{:012x}", number as u64)
}

/// The answer to inviting: the link, and whether it was sent by email.
fn hand_link(world: &World, email: &str, again: bool) -> Receipt {
    let mailed = match world.data.alerts.channel(ChannelKind::Email) {
        Some(channel) if channel.is_set_up() && channel.failing.is_empty() => Mailed::Sent,
        Some(channel) if channel.is_set_up() => Mailed::Failed(channel.failing.clone()),
        _ => Mailed::NoServer,
    };
    Receipt::handing(mailed.note(email, again), invitation_link(world, email))
}

/// A made-up link for an invitation: the demo's address leads nowhere.
fn invitation_link(world: &World, email: &str) -> String {
    let secret = made_up(email, world.second);
    format!("{}/#link={secret}", world.data.system.installation.url)
}

/// Approving carries the request out, as the agent, with the approver named.
fn approve(world: &mut World, id: u32) -> Outcome {
    let now = world.now();
    let you = world.actor.name.clone();
    let request = world.data.admin.undecided(id)?.clone();
    if let Some(why) = lapse(world, &request) {
        let admin = &mut world.data.admin;
        admin.set_request(id, RequestState::Lapsed { why });
        admin.undecided(id)?;
    }
    let done = match request.action.as_str() {
        "delete_app" => crate::apps::exec(
            world,
            AppCmd::Delete {
                app: request.target.clone(),
            },
        ),
        other => Refusal::err(
            Why::Refused,
            format!("Havn does not know how to carry out {other} for an agent."),
        ),
    };
    let result = match &done {
        Ok(_) => audit::Result::Succeeded,
        Err(refusal) => audit::Result::Failed(refusal.message.clone()),
    };
    world.audit_as(
        &request.agent,
        request.via,
        &request.action,
        &request.target,
        result,
        &format!("{you} approved. The agent's reason: {}", request.reason),
    );
    done?;
    let approved = RequestState::Approved { by: you, at: now };
    world.data.admin.set_request(id, approved);
    Ok(Receipt::note(format!(
        "Approved. {} was deleted, as {} asked.",
        request.target, request.agent
    )))
}

fn deny(world: &mut World, id: u32) -> Outcome {
    let (you, now) = (world.actor.name.clone(), world.now());
    let request = world.data.admin.undecided(id)?.clone();
    world.audit_as(
        &request.agent,
        request.via,
        &request.action,
        &request.target,
        audit::Result::Denied(format!("{you} said no.")),
        &request.reason,
    );
    let denied = RequestState::Denied { by: you, at: now };
    world.data.admin.set_request(id, denied);
    Ok(Receipt::note(format!(
        "Denied. Nothing happened to {}, and {} was told.",
        request.target, request.agent
    )))
}

/// Why a waiting request has nothing left to decide, if so.
fn lapse(world: &World, request: &Request) -> Option<String> {
    if world.data.admin.token(&request.agent).is_none() {
        return Some(format!(
            "the token {} was revoked, so what it asked for no longer stands.",
            request.agent
        ));
    }
    if request.action == "delete_app" && world.data.app(&request.target).is_none() {
        let by = world
            .data
            .audit
            .iter()
            .find(|entry| {
                entry.action == "delete_app"
                    && entry.target == request.target
                    && entry.result == audit::Result::Succeeded
            })
            .map(|entry| entry.who.clone());
        return Some(match by {
            Some(who) => format!(
                "{} no longer exists. {who} deleted it meanwhile.",
                request.target
            ),
            None => format!("{} no longer exists.", request.target),
        });
    }
    None
}

/// Brings `count` entries older than the oldest one loaded.
fn older_entries(world: &mut World, count: u64) {
    const WHO: [(&str, Via); 7] = [
        ("Marin J.", Via::GitPush),
        ("Marin J.", Via::WebUi),
        ("Jógvan H.", Via::Cli),
        ("Anna P.", Via::WebUi),
        ("ci-shop", Via::Api),
        ("ops-agent", Via::Agent),
        ("Havn", Via::Havn),
    ];
    const WHAT: [(&str, &str); 8] = [
        ("deploy", "shop, git main"),
        ("deploy", "booking-api, git main"),
        ("scale_process", "shop / web to 3"),
        ("restart_process", "docs / web"),
        ("release_variables", "reports"),
        ("renew_certificate", "shop.example.com"),
        ("rollback", "booking-api to v11"),
        ("create_app", "old-billing"),
    ];
    let oldest = world
        .data
        .audit
        .last()
        .map_or(world.now(), |entry| entry.at);
    for index in 0..count {
        let moment = world.data.admin.audit_older - index;
        let pick = |key: &str, len: usize| (World::noise(key, moment) * len as f64) as usize % len;
        let (who, via) = WHO[pick("who", WHO.len())];
        let (action, target) = WHAT[pick("what", WHAT.len())];
        let result = match pick("result", 12) {
            0 => audit::Result::Failed("The new containers did not become healthy.".to_owned()),
            1 => audit::Result::Denied("Outside what its token allows.".to_owned()),
            _ => audit::Result::Succeeded,
        };
        world.audit_as(who, via, action, target, result, "");
        let mut entry = world.data.audit.remove(0);
        let gap = (index + 1) * 1_900 + (World::noise("gap", moment) * 900.0) as u64;
        entry.at = oldest.minus(Duration::from_secs(gap));
        world.data.audit.push(entry);
    }
    world.data.admin.audit_older -= count;
}

pub fn tick(world: &mut World) {
    let now = world.now();
    let you = world.data.session.name.clone();
    if let Some(person) = world
        .data
        .admin
        .people
        .iter_mut()
        .find(|person| person.name == you)
    {
        person.last_active = now;
    }
    // The monitoring token is used every minute.
    if world.second.is_multiple_of(60)
        && let Some(token) = world
            .data
            .admin
            .tokens
            .iter_mut()
            .find(|token| token.name == "grafana-read")
    {
        token.last_used = Some(now);
    }

    // A request about something that is gone has nothing left to decide.
    let lapsed: Vec<(u32, String)> = world
        .data
        .admin
        .waiting()
        .filter_map(|request| lapse(world, request).map(|why| (request.id, why)))
        .collect();
    for (id, why) in lapsed {
        world
            .data
            .admin
            .set_request(id, RequestState::Lapsed { why });
    }
}

// ---- things that can be made to happen ----

fn agent_asks(world: &mut World) {
    let target = "docs";
    let already = world
        .data
        .admin
        .waiting()
        .any(|request| request.target == target);
    if world.data.app(target).is_none() || world.data.admin.token("ops-agent").is_none() || already
    {
        return;
    }
    let reason = "Nothing has been deployed to it for two days and it has one visitor a day.";
    let id = world
        .data
        .admin
        .requests
        .iter()
        .map(|request| request.id)
        .max()
        .unwrap_or(0)
        + 1;
    let asked = world.now();
    world.data.admin.requests.insert(
        0,
        Request {
            id,
            agent: "ops-agent".to_owned(),
            via: Via::Agent,
            action: "delete_app".to_owned(),
            wants: "delete the app".to_owned(),
            target: target.to_owned(),
            reason: reason.to_owned(),
            asked,
            state: RequestState::Waiting,
        },
    );
    world.audit_as(
        "ops-agent",
        Via::Agent,
        "delete_app",
        target,
        audit::Result::Waiting,
        reason,
    );
}

fn invitation_accepted(world: &mut World) {
    let now = world.now();
    let data = &mut world.data.admin;
    let Some(index) = data.invitations.iter().position(|invitation| {
        invitation.email == "rannva@example.com" && !invitation.expired(now)
    }) else {
        return;
    };
    let invitation = data.invitations.remove(index);
    data.people.push(Person {
        name: "Rannvá D.".to_owned(),
        email: invitation.email.clone(),
        last_active: now,
    });
    world.audit_as(
        "Rannvá D.",
        Via::WebUi,
        "accept_invitation",
        &invitation.email,
        audit::Result::Succeeded,
        "",
    );
}

/// Pairs a label with what it does. Passing through here is what turns a
/// closure into the plain function the demo panel stores.
fn switch(label: &'static str, run: fn(&mut World)) -> (&'static str, fn(&mut World)) {
    (label, run)
}

pub fn scenarios() -> crate::Switches {
    vec![
        switch("An agent asks to delete docs", agent_asks),
        switch("Rannvá accepts her invitation", invitation_accepted),
    ]
}

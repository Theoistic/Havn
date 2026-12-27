//! People, invitations, tokens, agent requests, sessions and the audit
//! log's paging: the port of `ui/demo/src/admin.rs` onto real state.
//!
//! The validation and the refusals are the simulation's, word for word. An
//! invitation's link comes back once in the receipt, and so does a token's
//! secret; only their hashes are kept. Sending the link by email is
//! [`crate::invitations`].
//!
//! An approved request runs the very command the agent sent, as the
//! agent. What stands behind the snapshot (link and secret hashes, held
//! commands, sessions) is in [`crate::identity`].

use std::time::Duration;

use havn_ui_contract::clock;
use havn_ui_contract::data::admin::{
    Cmd, Mailed, RequestState, Scope, Token, TokenKind, passkey_link_note,
};
use havn_ui_contract::data::audit::{self, Filter, Via};
use havn_ui_contract::data::{Describe, Outcome, Receipt, Refusal, Why};

use crate::access;
use crate::downloads::{Contents, csv_row};
use crate::identity::{self, ATTEMPTS_FORGOTTEN_SECS, MOST_AUDIT_PAGES, hash, secret};
use crate::world::{Actor, Through, World};

const DAY: u64 = 86_400;
/// Requests kept after they were decided. The audit log has them all.
const DECIDED_KEPT: usize = 100;

/// A fresh link for the invitation to `email`; only its hash is kept.
fn new_link(world: &mut World, email: &str) -> String {
    let link = secret();
    world.identity.links.insert(email.to_owned(), hash(&link));
    format!("{}/#link={link}", world.setting.origin)
}

/// Hands over a link to somebody new. [`crate::Engine::answer`] says more once
/// it was sent by email.
fn hand_link(world: &mut World, email: &str, again: bool) -> Receipt {
    Receipt::handing(Mailed::NoServer.note(email, again), new_link(world, email))
}

pub fn exec(world: &mut World, command: Cmd) -> Outcome {
    let now = world.now();
    let actor = world.actor.clone();
    // Who "you" are in the rules: the person behind the session, or the
    // name the caller goes by.
    let you = identity::person_of(world, &actor).unwrap_or_else(|| actor.name.clone());
    match command {
        Cmd::Invite { email } => {
            world.data.admin.invite(&email, you, now)?;
            Ok(hand_link(world, &email, false))
        }
        Cmd::ResendInvitation { email } => {
            world.data.admin.resend_invitation(&email, now)?;
            Ok(hand_link(world, &email, true))
        }
        Cmd::RevokeInvitation { email } => {
            let revoked = world.data.admin.revoke_invitation(&email)?;
            world.identity.links.remove(&email);
            Ok(revoked)
        }
        Cmd::LinkPerson { email } => {
            let name = world.data.admin.invite_again(&email, you, now)?;
            let link = new_link(world, &email);
            Ok(Receipt::handing(passkey_link_note(&name), link))
        }
        Cmd::RemovePerson { name } => {
            let person = world.data.admin.remove_person(&name, &you)?;
            // Their passkeys and a link to make another stop working with
            // their account, and their sessions end. Tokens they made outlive
            // them, as the page says.
            world.identity.links.remove(&person.email);
            world.identity.accounts.remove(&name);
            identity::end_sessions(world, |login| login.person != name);
            Ok(Receipt::note(format!(
                "Removed {name}: their sessions ended and they can no longer sign in."
            )))
        }
        Cmd::ApproveRequest { id } => approve(world, id, you),
        Cmd::DenyRequest { id } => deny(world, id, you),
        Cmd::CreateToken {
            name,
            kind,
            scope,
            days,
        } => create_token(world, name, kind, scope, days, you),
        Cmd::RevokeToken { name } => {
            let viewer = identity::viewer_key(&token_actor(&name, Via::Api));
            let revoked = world.data.admin.revoke_token(&name)?;
            identity::forget_viewer(world, &viewer);
            world.identity.secrets.remove(&name);
            // What it asked for and still waits no longer stands.
            identity::lapse_requests(world);
            Ok(revoked)
        }
        Cmd::SetSessionHours(hours) => world.data.admin.set_session_hours(hours),
        Cmd::SignEveryoneOut => {
            world.data.admin.sessions.everyone_out = Some((you, now));
            // Everyone means everyone: the person who asked signs in again too.
            identity::end_sessions(world, |_| false);
            Ok(Receipt::note("Everyone was signed out, you included."))
        }
        Cmd::LoadOlderAudit => load_older_audit(world, &actor),
        Cmd::ExportAudit { entries, filter } => export_audit(world, &actor, entries, &filter),
    }
}

fn create_token(
    world: &mut World,
    name: String,
    kind: TokenKind,
    scope: Scope,
    days: Option<u32>,
    by: String,
) -> Outcome {
    let now = world.now();
    let admin = &mut world.data.admin;
    admin.check_new_token(&name, &scope, &world.data.apps)?;
    let note = format!("Created the token {name}.");
    let secret = format!("havn_{}_{}", kind.slug(), secret());
    world.identity.secrets.insert(name.clone(), hash(&secret));
    let token = Token {
        name,
        kind,
        scope,
        by,
        created: now,
        expires: days.map(|days| now.plus(Duration::from_secs(u64::from(days) * DAY))),
        last_used: None,
        trouble: None,
    };
    admin.tokens.insert(0, token);
    Ok(Receipt::handing(note, secret))
}

/// Shows `actor` one more page of the audit log.
fn load_older_audit(world: &mut World, actor: &Actor) -> Outcome {
    let shown = identity::audit_shown(world, actor) as u64;
    if shown >= identity::audit_total(world) {
        return Refusal::err(Why::Missing, "There are no older entries.");
    }
    let pages = &mut world.identity.audit_pages;
    let pages = pages.entry(identity::viewer_key(actor)).or_default();
    if *pages >= MOST_AUDIT_PAGES {
        return Refusal::err(
            Why::Refused,
            format!(
                "The page holds {shown} entries at most. Every older one is in audit.jsonl, in Havn's data directory."
            ),
        );
    }
    *pages += 1;
    Ok(Receipt::silent())
}

/// The newest `entries` of what `actor` is shown of the audit log and
/// `filter` lets through, as a CSV file.
fn export_audit(world: &mut World, actor: &Actor, entries: usize, filter: &Filter) -> Outcome {
    let now = world.now();
    let shown: Vec<&audit::Entry> = world
        .data
        .audit
        .iter()
        .take(identity::audit_shown(world, actor))
        .filter(|entry| filter.lets_through(entry, now))
        .take(entries)
        .collect();
    let count = shown.len();
    if count == 0 {
        return Refusal::err(
            Why::Invalid,
            "Nothing is shown, so there is nothing to export.",
        );
    }
    let mut csv = csv_row([
        "id", "time", "who", "via", "action", "target", "outcome", "reason", "detail", "address",
    ]);
    for entry in shown {
        csv += &csv_row([
            entry.id.to_string().as_str(),
            &clock::iso(entry.at),
            &entry.who,
            entry.via.label(),
            &entry.action,
            &entry.target,
            entry.result.label(),
            entry.result.reason(),
            &entry.detail,
            &entry.address,
        ]);
    }
    let today = world.clock().civil(now);
    let name = format!(
        "havn-audit-{}-{:02}-{:02}.csv",
        today.year, today.month, today.day
    );
    let file = world.offer(&name, "text/csv; charset=utf-8", Contents::Text(csv));
    Ok(Receipt::file(
        format!(
            "Exported {count} {} as {}.",
            if count == 1 { "entry" } else { "entries" },
            file.name
        ),
        file,
    ))
}

/// The token `name` as the actor of what it asked for, the way it asked.
fn token_actor(name: &str, via: Via) -> Actor {
    Actor {
        name: name.to_owned(),
        via,
        address: String::new(),
        through: Through::Token,
    }
}

/// Approving carries out the command the agent sent, at once, as the
/// agent, with the approver named in the audit log. If the command itself
/// is refused, the refusal is passed on, and the request keeps waiting
/// unless that is how it will always end.
fn approve(world: &mut World, id: u32, you: String) -> Outcome {
    let now = world.now();
    let request = world.data.admin.undecided(id)?.clone();
    if let Some(why) = identity::lapse(world, id) {
        world.identity.held.remove(&id);
        let admin = &mut world.data.admin;
        admin.set_request(id, RequestState::Lapsed { why });
        admin.undecided(id)?;
    }
    let Some(command) = world.identity.held.get(&id).cloned() else {
        return Refusal::err(
            Why::Missing,
            "Nothing is left to decide: Havn no longer holds what was asked for.",
        );
    };
    let agent = token_actor(&request.agent, request.via);
    // The request has all of a query, to read before deciding; the audit log
    // gets as much of it as of any other.
    let logged = command.describe().target;
    let approver = std::mem::replace(&mut world.actor, agent.clone());
    let can_never = access::impossible(&command).is_some();
    let done = world.dispatch(command);
    world.actor = approver;
    let result = match &done {
        Ok(_) => audit::Result::Succeeded,
        Err(refusal) => audit::Result::Failed(refusal.message.clone()),
    };
    identity::write(
        world,
        &agent,
        &request.action,
        &logged,
        result,
        &format!("{you} approved. The agent's reason: {}", request.reason),
    );
    if let Err(refusal) = done {
        // Approving it once more would only end the same way.
        if can_never || refusal.is_final() {
            world.identity.held.remove(&id);
            let why = refusal.message.clone();
            world
                .data
                .admin
                .set_request(id, RequestState::Lapsed { why });
        }
        return Err(refusal);
    }
    world.identity.held.remove(&id);
    let approved = RequestState::Approved { by: you, at: now };
    world.data.admin.set_request(id, approved);
    Ok(Receipt::note(format!(
        "Approved. {} asked to {} {}, and it is done.",
        request.agent, request.wants, request.target
    )))
}

fn deny(world: &mut World, id: u32, you: String) -> Outcome {
    let request = world.data.admin.undecided(id)?.clone();
    let held = world.identity.held.remove(&id);
    let logged = held.map_or(request.target.clone(), |command| command.describe().target);
    let agent = token_actor(&request.agent, request.via);
    identity::write(
        world,
        &agent,
        &request.action,
        &logged,
        audit::Result::Denied(format!("{you} said no.")),
        &request.reason,
    );
    let at = world.now();
    let denied = RequestState::Denied { by: you, at };
    world.data.admin.set_request(id, denied);
    Ok(Receipt::note(format!(
        "Denied. Nothing happened to {}. {} learns it when it asks again.",
        request.target, request.agent
    )))
}

pub fn tick(world: &mut World) {
    let now = world.now();
    // Sessions left without anything done for longer than they last end.
    identity::end_sessions(world, |login| !login.ended(now));
    // A lock after failed attempts ends by itself.
    for attempts in world.identity.attempts.values_mut() {
        if attempts.locked_until.is_some_and(|until| until <= now) {
            attempts.locked_until = None;
        }
    }
    // Anyone can fail to sign in, so an address is not remembered for long.
    let recent = now.minus(Duration::from_secs(ATTEMPTS_FORGOTTEN_SECS));
    world.identity.attempts.retain(|_, attempts| {
        attempts.locked_until.is_some()
            || (attempts.failed > 0 && attempts.last.is_some_and(|last| last >= recent))
    });
    // A request about something that is gone has nothing left to decide.
    identity::lapse_requests(world);
    // Newest first, so the oldest decisions go.
    let mut decided = 0;
    world.data.admin.requests.retain(|request| {
        if request.state == RequestState::Waiting {
            return true;
        }
        decided += 1;
        decided <= DECIDED_KEPT
    });
}

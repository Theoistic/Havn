//! The signed-in person's own account: their passkeys, where they are
//! signed in, what they are told about, and signing in.

use std::time::Duration;

use havn_ui_core::data::system::{self, Passkey};
use havn_ui_core::data::{Outcome, Receipt, Refusal, Why};

use crate::World;

/// Failed sign-in attempts before nothing more is tried, and for how long.
const ATTEMPTS: u32 = 5;
pub const LOCK_SECS: u64 = 300;
const MOST_PASSKEYS: usize = 10;

pub fn add_passkey(world: &mut World, name: &str) -> Outcome {
    let passkeys = &world.data.system.passkeys;
    if let Some(problem) = system::passkey_name_problem(name, passkeys) {
        return Refusal::err(Why::Invalid, problem);
    }
    if passkeys.len() >= MOST_PASSKEYS {
        return Refusal::err(
            Why::Refused,
            format!("{MOST_PASSKEYS} passkeys is the most one person can have. Remove one first."),
        );
    }
    let passkey = Passkey {
        id: super::next_id(world),
        name: name.to_owned(),
        added: world.now(),
        last_used: None,
    };
    world.data.system.passkeys.push(passkey);
    Ok(Receipt::note(format!(
        "Added {name}. You can sign in with it from now on."
    )))
}

pub fn remove_passkey(world: &mut World, id: u32) -> Outcome {
    let passkeys = &mut world.data.system.passkeys;
    let Some(position) = passkeys.iter().position(|passkey| passkey.id == id) else {
        return Refusal::err(Why::Missing, "That passkey is already gone.");
    };
    if passkeys.len() == 1 {
        return Refusal::err(
            Why::Refused,
            "This is your only passkey. Add another first, or you could not sign in at all.",
        );
    }
    let removed = passkeys.remove(position);
    Ok(Receipt::note(format!(
        "Removed {}. It can no longer be used to sign in.",
        removed.name
    )))
}

pub fn sign_out_login(world: &mut World, id: u32) -> Outcome {
    let logins = &mut world.data.system.logins;
    let Some(position) = logins.iter().position(|login| login.id == id) else {
        return Refusal::err(Why::Missing, "That session has already ended.");
    };
    if logins[position].current {
        return Refusal::err(
            Why::Refused,
            "That is this browser. Use Sign out to end it.",
        );
    }
    let removed = logins.remove(position);
    Ok(Receipt::note(format!(
        "Signed out {}. It has to sign in again.",
        removed.device
    )))
}

pub fn sign_out_others(world: &mut World) -> Outcome {
    let logins = &mut world.data.system.logins;
    let others = logins.iter().filter(|login| !login.current).count();
    if others == 0 {
        return Refusal::err(Why::Conflict, "You are signed in nowhere else.");
    }
    logins.retain(|login| login.current);
    Ok(Receipt::note(format!(
        "Signed out {others} other {}. This browser stays signed in.",
        if others == 1 { "session" } else { "sessions" }
    )))
}

pub fn sign_out_cli(world: &mut World) -> Outcome {
    let Some(cli) = world.data.system.cli.take() else {
        return Refusal::err(Why::Conflict, "The CLI is not signed in anywhere.");
    };
    Ok(Receipt::note(format!(
        "The CLI on {} is signed out. Run havn login there to sign in again.",
        cli.machine
    )))
}

pub fn attempt(world: &mut World) -> Outcome {
    let now = world.now();
    let system = &mut world.data.system;
    if let Some(until) = system.locked_until
        && now < until
    {
        return Refusal::err(
            Why::Refused,
            format!(
                "Too many failed attempts. Nothing is tried until {}.",
                system.installation.clock().time(until)
            ),
        );
    }
    if world.system.passkey_unknown {
        world.system.failed_attempts += 1;
        if world.system.failed_attempts >= ATTEMPTS {
            world.system.failed_attempts = 0;
            let until = now.plus(Duration::from_secs(LOCK_SECS));
            system.locked_until = Some(until);
            return Refusal::err(
                Why::Refused,
                format!(
                    "Havn does not know this passkey, and that was the fifth failed attempt. Nothing is tried until {}.",
                    system.installation.clock().time(until)
                ),
            );
        }
        return Refusal::err(
            Why::Refused,
            "Havn does not know this passkey. Use one you added on your account page, or ask another admin to invite you again.",
        );
    }
    world.system.failed_attempts = 0;
    if let Some(passkey) = system.passkeys.first_mut() {
        passkey.last_used = Some(now);
    }
    Ok(Receipt::silent())
}

pub fn tick(world: &mut World) {
    let now = world.now();
    let system = &mut world.data.system;
    // The wait after too many failed sign-ins ends by itself.
    if system.locked_until.is_some_and(|until| until <= now) {
        system.locked_until = None;
    }
    if let Some(login) = system.logins.iter_mut().find(|login| login.current) {
        login.last_active = now;
    }
    world.system.session_seen = format!("{:?}", world.data.session);
}

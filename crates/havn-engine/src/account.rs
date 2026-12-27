//! The signed-in person's own account: their passkeys, where they are
//! signed in, and what they are told about. The port of the account part
//! of `ui/demo/src/system.rs`, onto the person's real account.
//!
//! Adding a passkey and signing in need the browser's authenticator, so
//! they are ceremonies ([`crate::passkeys`]), not plain commands. Sent as
//! plain commands they are refused, saying where to do them.

use havn_ui_contract::data::system::Cmd;
use havn_ui_contract::data::{Outcome, Receipt, Refusal, Why};

use crate::identity::{self, Account};
use crate::world::{Through, World};

fn account<'a>(world: &'a mut World, person: &str) -> Result<&'a mut Account, Refusal> {
    world
        .identity
        .accounts
        .get_mut(person)
        .ok_or_else(|| Refusal::new(Why::Missing, format!("{person} is not here any more.")))
}

pub fn exec(world: &mut World, command: Cmd) -> Outcome {
    let actor = world.actor.clone();
    if let Cmd::Attempt = command {
        return Refusal::err(
            Why::Refused,
            "Signing in needs a passkey: press Sign in with a passkey, and your browser asks for one.",
        );
    }
    let Some(person) = identity::person_of(world, &actor) else {
        return Refusal::err(
            Why::Refused,
            "Passkeys, sessions and notifications belong to a person signed in in a browser, and this request comes from a token.",
        );
    };
    let current = match actor.through {
        Through::Session(number) => Some(number),
        _ => None,
    };
    match command {
        Cmd::AddPasskey { .. } => Refusal::err(
            Why::Refused,
            "A passkey is made in the browser: press Add a passkey on your account page.",
        ),
        Cmd::RemovePasskey { id } => {
            let passkeys = &mut account(world, &person)?.passkeys;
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
        Cmd::SignOutLogin { id } => {
            let Some(login) = world
                .identity
                .sessions
                .iter()
                .find(|login| login.number == id && login.person == person)
            else {
                return Refusal::err(Why::Missing, "That session has already ended.");
            };
            if current == Some(id) {
                return Refusal::err(
                    Why::Refused,
                    "That is this browser. Use Sign out to end it.",
                );
            }
            let device = login.device.clone();
            identity::end_session(world, id);
            Ok(Receipt::note(format!(
                "Signed out {device}. It has to sign in again."
            )))
        }
        Cmd::SignOutOthers => {
            let others = identity::end_sessions(world, |login| {
                login.person != person || Some(login.number) == current
            });
            if others == 0 {
                return Refusal::err(Why::Conflict, "You are signed in nowhere else.");
            }
            Ok(Receipt::note(format!(
                "Signed out {others} other {}. This browser stays signed in.",
                if others == 1 { "session" } else { "sessions" }
            )))
        }
        Cmd::SetNotify { email, chat } => {
            let notify = &mut account(world, &person)?.notify;
            (notify.email, notify.chat) = (email, chat);
            Ok(Receipt::silent())
        }
        Cmd::SetQuietHours { on, from, to } => {
            let on_call = !world.data.alerts.on_call.is_empty();
            let notify = &mut account(world, &person)?.notify;
            notify.set_quiet_hours(on, from, to, on_call)
        }
        // `havn login` does not exist yet, so the CLI is never signed in
        // as a person; the bootstrap token is not a login to end here.
        Cmd::SignOutCli => Refusal::err(Why::Conflict, "The CLI is not signed in anywhere."),
        _ => Refusal::err(Why::Refused, "That is not about your account."),
    }
}

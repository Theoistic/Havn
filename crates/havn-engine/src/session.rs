//! The session: signing out, and how the person wants times shown.
//!
//! A session starts when a passkey proves who is at the keyboard
//! ([`crate::passkeys`]): that is where the cookie comes from. What is
//! left here is what a session's own commands change: signing out ends
//! it, and the clock settings are the person's, kept with their account
//! so they follow them to another browser and survive signing in again.

use havn_ui_contract::data::session::Cmd;
use havn_ui_contract::data::{Outcome, Receipt, Refusal, Why};

use crate::identity;
use crate::world::{Through, World};

pub fn exec(world: &mut World, command: Cmd) -> Outcome {
    let actor = world.actor.clone();
    match command {
        // The session already started with the passkey; nothing is left.
        Cmd::SignIn | Cmd::Ping => {}
        Cmd::SignOut => {
            if let Through::Session(number) = actor.through {
                identity::end_session(world, number);
            }
        }
        Cmd::SetZone(_) | Cmd::SetTwelveHour(_) => {
            let person = identity::person_of(world, &actor);
            let clock = match (&person, actor.through) {
                (Some(person), _) => world
                    .identity
                    .accounts
                    .get_mut(person)
                    .map(|account| &mut account.clock),
                // Havn itself and tests keep the installation's own.
                (None, Through::Trusted) => Some(&mut world.data.session.clock),
                (None, _) => None,
            };
            let Some(clock) = clock else {
                return Err(Refusal::new(
                    Why::Refused,
                    "Only a person has a clock setting: a token sees times in UTC.",
                ));
            };
            match command {
                Cmd::SetZone(zone) => clock.zone = zone,
                Cmd::SetTwelveHour(on) => clock.twelve_hour = on,
                _ => {}
            }
        }
        // Following a link needs a new passkey, made in the browser.
        Cmd::Join { .. } => {
            return Err(Refusal::new(
                Why::Refused,
                "Following a link makes a passkey in the browser: open the link and press the button there.",
            ));
        }
    }
    Ok(Receipt::silent())
}

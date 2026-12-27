//! People joining an installation, each with a passkey of their own.

use havn_engine::{Actor, Arrival, Enrolment, Proof, Signed};
use havn_ui_contract::data::admin;

use super::authenticator::Authenticator;
use super::{Sim, fresh_dir};

pub const HOME: &str = "10.0.4.17";

pub fn arrival(address: &str) -> Arrival {
    Arrival {
        address: address.to_owned(),
        device: "Firefox on Linux".to_owned(),
        cli: false,
    }
}

/// The secret part of a link Havn handed out.
pub fn secret_of(link: &str) -> String {
    link.split("#link=").nth(1).unwrap().to_owned()
}

/// Follows `link` with a new passkey on `key`, called Laptop.
pub fn join(
    sim: &Sim,
    key: &mut Authenticator,
    link: &str,
    name: &str,
    email: Option<&str>,
) -> Signed {
    let begun = sim.engine.begin_enrolment(
        Enrolment::Join {
            link: secret_of(link),
            name: name.to_owned(),
            email: email.map(str::to_owned),
            passkey: "Laptop".to_owned(),
        },
        None,
    );
    let begun = match begun {
        Ok(begun) => begun,
        Err(refusal) => {
            return Signed {
                outcome: Err(refusal),
                cookie: None,
            };
        }
    };
    sim.engine.finish_enrolment(
        &begun.ceremony,
        &key.create(&begun.options),
        None,
        &arrival(HOME),
    )
}

/// A fresh installation whose first admin, Tóra S., has set it up with
/// `key`, and is signed in: the UI in front of it is hers.
pub fn set_up(test: &str, key: &mut Authenticator) -> Sim {
    set_up_on(Sim::start(&fresh_dir(test)), key)
}

/// The same on `sim`, a fresh installation.
pub fn set_up_on(mut sim: Sim, key: &mut Authenticator) -> Sim {
    let link = sim
        .engine
        .setup_link()
        .expect("a fresh installation prints a setup link");
    let signed = join(&sim, key, &link, "Tóra S.", Some("tora@example.com"));
    signed.outcome.unwrap();
    sim.actor = person(&sim, &signed.cookie.unwrap());
    sim
}

pub fn person(sim: &Sim, cookie: &str) -> Actor {
    sim.engine
        .authenticate(Proof::Cookie(cookie), &arrival(HOME))
        .unwrap()
}

/// Invites `email`, who joins as `name` and is signed in.
pub fn invite(sim: &Sim, name: &str, email: &str) -> Actor {
    let command = admin::Cmd::Invite {
        email: email.to_owned(),
    };
    let link = sim.ask(command).unwrap().value.unwrap();
    let signed = join(sim, &mut Authenticator::new(name), &link, name, None);
    signed.outcome.unwrap();
    person(sim, &signed.cookie.unwrap())
}

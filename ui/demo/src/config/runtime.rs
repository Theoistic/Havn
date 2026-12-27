//! How an app runs: health checks, the advisor's leave to act, and who may
//! reach it.

use havn_ui_core::data::config::{Access, Health, parse_addresses};
use havn_ui_core::data::{Outcome, Receipt, Refusal, Why};

use super::entry;
use crate::World;

pub fn set_advisor_applies(world: &mut World, app: &str, process: &str, on: bool) -> Outcome {
    world.app(app)?.known_process(process)?;
    let config = entry(world, app);
    config.advisor_applies.retain(|known| known != process);
    if on {
        config.advisor_applies.push(process.to_owned());
    }
    Ok(Receipt::silent())
}

pub fn set_health(world: &mut World, app: &str, health: Health) -> Outcome {
    world.app(app)?;
    if let Some(problem) = health.problems().into_iter().flatten().next() {
        return Err(Refusal::new(Why::Invalid, problem));
    }
    let config = entry(world, app);
    if config.health == health {
        return Ok(Receipt::note("Nothing changed."));
    }
    config.health = health;
    Ok(Receipt::note(
        "Saved. Replicas started from now on are checked and stopped this way.",
    ))
}

pub fn set_access(world: &mut World, app: &str, access: Access) -> Outcome {
    world.app(app)?;
    let access = match access {
        Access::Addresses(list) => Access::Addresses(
            parse_addresses(&list.join("\n"))
                .map_err(|problem| Refusal::new(Why::Invalid, problem))?,
        ),
        other => other,
    };
    let note = match &access {
        Access::Public => format!("{app} is open to everyone."),
        Access::SignIn => format!("{app} now asks visitors to sign in to Havn."),
        Access::Addresses(list) => {
            format!("{app} now answers only {} addresses or ranges.", list.len())
        }
    };
    entry(world, app).access = access;
    Ok(Receipt::note(note))
}

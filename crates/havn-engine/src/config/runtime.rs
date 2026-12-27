//! How an app runs: health checks, the advisor's leave to act, and who may
//! reach it.
//!
//! The path, interval, timeout and failures of the health check are what
//! `readiness.rs` asks web containers by; the grace is what a stopping
//! container gets ([`super::stop_grace`]).

use havn_ui_contract::data::config::{Access, Health, parse_addresses};
use havn_ui_contract::data::{Outcome, Receipt, Refusal, Why};

use super::entry;
use crate::world::World;

pub fn set_advisor_applies(world: &mut World, app: &str, process: &str, on: bool) -> Outcome {
    world.app(app)?.known_process(process)?;
    if on {
        return Err(Refusal::new(
            Why::Refused,
            "The advisor cannot apply its advice by itself on this server yet. Nothing was changed.",
        ));
    }
    let config = entry(world, app);
    config.advisor_applies.retain(|known| known != process);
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
    let note = format!(
        "Saved. Replicas stopped from now on get {} s to finish their requests. Web readiness path: {}.",
        health.grace, health.path
    );
    config.health = health;
    Ok(Receipt::note(note))
}

/// Everyone reaches every app: the proxy serves them all and cannot turn
/// a visitor away yet.
pub fn set_access(world: &mut World, app: &str, access: Access) -> Outcome {
    world.app(app)?;
    match access {
        Access::Public => {
            entry(world, app).access = Access::Public;
            Ok(Receipt::note(format!("{app} is open to everyone.")))
        }
        Access::SignIn => Err(no_proxy()),
        Access::Addresses(list) => {
            parse_addresses(&list.join("\n"))
                .map_err(|problem| Refusal::new(Why::Invalid, problem))?;
            Err(no_proxy())
        }
    }
}

pub fn no_proxy() -> Refusal {
    Refusal::new(
        Why::Refused,
        "The reverse proxy cannot limit who reaches an app yet. Nothing was changed.",
    )
}

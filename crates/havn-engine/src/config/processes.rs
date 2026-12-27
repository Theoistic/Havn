//! Changes of the processes of an app on their way to its containers.
//!
//! What can be changed, and what is left to do then, both backends read from
//! the contract ([`Changed`]). The deploy that brings a change is started
//! here, and what to take back if it does not go through is kept here.

use havn_ui_contract::data::apps::ProcessRelease;
use havn_ui_contract::data::config::Changed;
use havn_ui_contract::data::{Outcome, Receipt};

use super::entry;
use crate::deploys;
use crate::world::World;

/// Brings what has `changed` about the processes of `app` to its containers.
pub fn bring(world: &mut World, app: &str, changed: Changed) -> Outcome {
    let (change, before) = match changed {
        Changed::Done(receipt) => return Ok(receipt),
        Changed::Deploy { change, before } => (change, before),
    };
    match deploys::start(world, app, change.source(), None) {
        Ok(deploy) => {
            let note = change.released(deploy, world.data.config.stops_first(app));
            entry(world, app).change_began(&change);
            let release = ProcessRelease {
                deploy,
                change,
                before,
            };
            let releases = &mut world.config.process_releases;
            releases.insert(app.to_owned(), release);
            Ok(Receipt::deploy(note, deploy))
        }
        Err(refusal) => {
            // Nothing was released, so nothing has changed.
            world.app_mut(app)?.processes = before;
            Err(refusal)
        }
    }
}

pub fn tick(world: &mut World) {
    let releases = &world.config.process_releases;
    let apps: Vec<String> = releases.keys().cloned().collect();
    for app in apps {
        release_ended(world, &app);
    }
}

/// Takes in how the release of a change of `app` ended, if it has. A deploy
/// that fails calls this itself: the next one of the app may start before
/// the tick comes here, with the processes the app has then.
pub fn release_ended(world: &mut World, app: &str) {
    let Some((app, release)) = world.config.process_releases.remove_entry(app) else {
        return;
    };
    if let Some(release) = world.data.release_of_processes_ended(&app, release) {
        world.config.process_releases.insert(app, release);
    }
}

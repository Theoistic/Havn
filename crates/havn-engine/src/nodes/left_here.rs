//! What stayed on the disks of a server that was taken out, when a server
//! joins under its name.
//!
//! A container engine makes a volume that is not there, empty. So before
//! anything runs on such a server Havn looks for each volume it has on record
//! there. Until that is known what the server says is not taken in, and it
//! counts as silent: no database and no container is started on it. What is
//! not there is marked as lost, and nothing is made in its place.

use std::collections::BTreeSet;

use super::note;
use crate::chores::Chore;
use crate::config::volumes;
use crate::databases;
use crate::observe::{Listing, Observation};
use crate::world::World;

/// What `server` says is not taken in yet.
pub(crate) fn is_looked_at(world: &World, server: &str) -> bool {
    let joined = world.servers.joined.get(server);
    joined.is_some_and(|joined| joined.is_new_here)
}

/// Has each server that answers and is new under its name look for what is on
/// record there.
pub(super) fn tick(world: &mut World, observation: &Observation) {
    for (server, reading) in &observation.servers {
        // Its engine may take its time; it is asked in any case.
        let is_there = matches!(reading.listing, Listing::Awaited);
        if !is_there || !is_looked_at(world, server) || world.nodes.about(server).is_looking {
            continue;
        }
        let chore = Chore::LookFor(on_record(world, server));
        world.nodes.about_mut(server).is_looking = true;
        world.nodes.ask(server, chore);
    }
}

/// The names the engine of `server` has for the volumes on record there.
fn on_record(world: &World, server: &str) -> Vec<String> {
    let databases = world.data.databases.list.iter();
    let databases = databases.filter(|database| database.node == server);
    let of_apps = world.data.config.volumes();
    let of_apps = of_apps.filter(|volume| volume.node == server);
    databases
        .map(|database| databases::volume_of(world, &database.name))
        .chain(of_apps.map(|volume| volumes::runtime_name(&volume.name)))
        .collect()
}

/// `server` has the volumes `there`, or could not say. Then it is asked again.
pub(super) fn found(world: &mut World, server: &str, there: Result<BTreeSet<String>, String>) {
    world.nodes.about_mut(server).is_looking = false;
    let there = match there {
        Ok(there) => there,
        Err(why) => {
            tracing::warn!(%server, %why, "could not see what stayed on the server's disks");
            return;
        }
    };
    let list = world.data.databases.list.iter();
    let of_databases: BTreeSet<String> = list
        .filter(|database| there.contains(&databases::volume_of(world, &database.name)))
        .map(|database| database.name.clone())
        .collect();
    let line = world.data.looked_for_data(
        server,
        |database| of_databases.contains(database),
        |volume| there.contains(&volumes::runtime_name(volume)),
    );
    if let Some(line) = line {
        note(world, server, line);
    }
    databases::end_lost(world, server);
    if let Some(joined) = world.servers.joined.get_mut(server) {
        joined.is_new_here = false;
    }
    world.save_now = true;
}

//! Volumes of apps: made with the next container of their process, deleted
//! once no container has them open.

use std::collections::BTreeSet;

use havn_types::ByteSize;
use havn_ui_core::data::{Outcome, Receipt};

use super::entry;
use crate::{World, nodes};

/// What an empty volume takes on disk.
const EMPTY: ByteSize = ByteSize(4 * 1024 * 1024);

pub fn add(world: &mut World, app: &str, process: &str, mount: &str, size_gib: u32) -> Outcome {
    let found = world.app(app)?;
    let volume = world.data.new_volume(found, process, mount, size_gib)?;
    let note = volume.added();
    entry(world, app).volumes.push(volume);
    Ok(Receipt::note(note))
}

pub fn remove(world: &mut World, app: &str, name: &str) -> Outcome {
    world.app(app)?;
    let by = world.actor.name.clone();
    world.data.delete_volume(app, name, &by)
}

pub fn tick(world: &mut World) {
    let containers = world.data.cluster.containers.iter();
    let open: BTreeSet<String> = containers.flat_map(|c| c.volumes.clone()).collect();
    world.data.note_volumes_made(&open);
    for volume in world.data.config.volumes_mut() {
        if volume.used.is_none() && open.contains(&volume.name) {
            volume.used = Some(EMPTY);
        }
    }
    let deleted = std::mem::take(&mut world.data.config.deleted_volumes);
    let (waiting, gone) = deleted
        .into_iter()
        .partition(|gone| open.contains(&gone.volume.name));
    world.data.config.deleted_volumes = waiting;
    for gone in gone {
        nodes::volume_deleted(world, &gone.volume, &gone.by);
    }
}

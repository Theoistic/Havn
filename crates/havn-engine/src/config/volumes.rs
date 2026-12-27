//! Volumes of apps: named volumes of the container engine, mounted in every
//! container of the process they belong to.
//!
//! Adding one writes it down. The engine makes it with the first container
//! that mounts it, which is the next one the process starts or restarts: a
//! label on each container says which volumes it was made with, so that a
//! restart makes a new container only when that has changed (`ops.rs`).
//!
//! Deleting one takes it off the app. The data goes once no container has
//! it open; the engine refuses until then, and is asked again until it has
//! done it, also after a restart of Havn.

use std::collections::BTreeMap;

use havn_runtime_api::VolumeUsage;
use havn_types::{ByteSize, Timestamp};
use havn_ui_contract::data::Outcome;

use super::entry;
use crate::chores::Chore;
use crate::world::{Place, World};

/// Seconds until the engine is asked again to delete a volume it kept.
const AGAIN_AFTER_SECS: i64 = 30;

/// The volumes of a container: where each appears, by its name.
pub type Volumes = BTreeMap<String, String>;

/// When the engine last said that it kept a volume, by its name; `None`
/// while it is being asked.
pub type Asked = BTreeMap<String, Option<Timestamp>>;

/// The name a volume gets in the engine: prefixed, so that it cannot clash
/// with volumes that are not an app's.
pub fn runtime_name(volume: &str) -> String {
    format!("havn-vol-{volume}")
}

/// What a container's label says of its `volumes`. Neither a name nor a
/// path has a space in it.
pub fn label(volumes: &Volumes) -> String {
    let each = volumes
        .iter()
        .map(|(name, mount)| format!("{name}:{mount}"));
    each.collect::<Vec<_>>().join(" ")
}

/// The names in a [`label`].
pub fn named_in(label: &str) -> Vec<String> {
    let names = label.split(' ').filter_map(|volume| volume.split_once(':'));
    names.map(|(name, _)| name.to_owned()).collect()
}

/// The volumes a container of `process` is made with now.
pub fn of_process(world: &World, app: &str, process: &str) -> Volumes {
    let config = world.data.config.of(app).into_iter();
    config
        .flat_map(|config| config.volumes_of(process))
        .map(|volume| (volume.name.clone(), volume.mount.clone()))
        .collect()
}

pub fn add(world: &mut World, app: &str, process: &str, mount: &str, size_gib: u32) -> Outcome {
    let found = world.app(app)?;
    let volume = world.data.new_volume(found, process, mount, size_gib)?;
    let note = volume.added();
    entry(world, app).volumes.push(volume);
    Ok(havn_ui_contract::data::Receipt::note(note))
}

pub fn remove(world: &mut World, app: &str, name: &str) -> Outcome {
    world.app(app)?;
    let by = world.actor.name.clone();
    world.data.delete_volume(app, name, &by)
}

/// Whether a container of `app` has `volume` open, or may have in a moment.
pub fn in_use(world: &World, app: &str, volume: &str) -> bool {
    let mut containers = world.data.cluster.of_app(app);
    world.data.is_mounted(volume) || containers.any(|c| world.busy.contains_key(&Place::of(c)))
}

/// Writes down which volumes there are by now, and deletes what was deleted
/// and is not gone yet. On a server that was taken out it stays.
pub fn tick(world: &mut World) {
    world.data.note_volumes_made(&world.seen.volumes());
    let mut deleted = std::mem::take(&mut world.data.config.deleted_volumes);
    deleted.retain(|gone| !world.data.was_removed(&gone.volume.node));
    world.data.config.deleted_volumes = deleted;
    let waits = |name: &str| {
        world
            .data
            .config
            .deleted_volumes
            .iter()
            .any(|gone| gone.volume.name == name)
    };
    let mut asked = std::mem::take(&mut world.config.volumes_asked);
    asked.retain(|name, _| waits(name));
    for gone in &world.data.config.deleted_volumes {
        let (name, node) = (&gone.volume.name, &gone.volume.node);
        if world.answers(node) {
            let held = world.data.volumes.get(name);
            let in_use =
                in_use(world, &gone.app, name) || held.is_some_and(|held| held.operation.is_some());
            let due = match asked.get(name) {
                None => true,
                Some(None) => false,
                Some(Some(at)) => !(0..AGAIN_AFTER_SECS).contains(&world.since(*at)),
            };
            if due && !in_use {
                asked.insert(name.clone(), None);
                let chore = Chore::DeleteVolume {
                    name: runtime_name(name),
                    size: gone.volume.used.unwrap_or(ByteSize(0)),
                    by: gone.by.clone(),
                };
                world.nodes.ask(node, chore);
            }
        }
    }
    world.config.volumes_asked = asked;
}

/// The server `node` was asked to delete the volume its engine calls `name`,
/// and kept it if there is a `failure`. Whether that is news to a person: a
/// volume of an app is asked for again and again.
pub fn answered(world: &mut World, node: &str, name: &str, failure: Option<&String>) -> bool {
    let now = world.now();
    let deleted = &mut world.data.config.deleted_volumes;
    let Some(position) = deleted
        .iter()
        .position(|gone| gone.volume.node == node && runtime_name(&gone.volume.name) == name)
    else {
        return true;
    };
    let Some(why) = failure else {
        let gone = deleted.remove(position);
        world.config.volumes_asked.remove(&gone.volume.name);
        return true;
    };
    let gone = &mut deleted[position];
    let said = gone.failed.replace(why.clone());
    world
        .config
        .volumes_asked
        .insert(gone.volume.name.clone(), Some(now));
    said.as_ref() != Some(why)
}

/// Takes in how large the server `node` says its volumes are. One it does
/// not know the size of keeps the last one.
pub fn measured(world: &mut World, node: &str, usage: &[VolumeUsage]) {
    let volumes = world.data.config.volumes_mut();
    for volume in volumes.filter(|volume| volume.node == node) {
        let name = runtime_name(&volume.name);
        let found = usage.iter().find(|used| used.name == name);
        volume.used = found.and_then(|used| used.size).or(volume.used);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_label_names_the_volumes_and_where_they_are() {
        let two = Volumes::from([
            ("shop-data".to_owned(), "/data".to_owned()),
            ("shop-a-b".to_owned(), "/a:b".to_owned()),
        ]);
        assert_eq!(label(&two), "shop-a-b:/a:b shop-data:/data");
        assert_eq!(named_in(&label(&two)), ["shop-a-b", "shop-data"]);
        assert_eq!(label(&Volumes::new()), "");
        assert!(named_in("").is_empty());
    }
}

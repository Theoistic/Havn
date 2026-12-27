//! What is done with the backups of volumes every night, at the same time as
//! with those of databases: each volume that is to have one gets one, and
//! what was kept long enough goes.
//!
//! They are taken one after the other: each reads as much of the disk as it
//! can get. One that cannot begin yet, because its app is being deployed,
//! say, waits for that, the other volumes do not wait for it, and what has
//! not begun by the next night was missed.

use havn_ui_contract::data::databases::{BackupKind, BackupState};
use havn_ui_contract::data::volumes::Work;

use super::{begin, forget};
use crate::world::World;

/// A new night has begun.
pub(crate) fn nightly(world: &mut World) {
    let now = world.now();
    for (volume, why) in std::mem::take(&mut world.volumes.due) {
        let why = match why {
            Some(why) => format!("it could not begin all day. {}", why.trim_end_matches('.')),
            None => "the other volumes took all day".to_owned(),
        };
        missed(world, &volume, why);
    }
    for volume in world.data.volumes_kept_long_enough() {
        if let Some(held) = world.data.volumes.get(&volume) {
            let all: Vec<u32> = held.backups.iter().map(|backup| backup.id).collect();
            forget(world, &volume, &all, now);
        }
    }
    let there = world.data.volumes.list.iter();
    let there = there.filter(|held| held.deleted.is_none() && !held.is_being_filled());
    // Nothing is missed of one that no container has had open yet.
    let there: Vec<(String, bool)> = there
        .map(|held| (held.name().to_owned(), held.nightly && held.volume.made))
        .collect();
    for (volume, wanted) in there {
        if wanted {
            world.volumes.due.insert(volume.clone(), None);
        }
        forget_old(world, &volume);
    }
}

/// Begins what is due, if nothing that was due is under way.
pub(super) fn tick(world: &mut World) {
    let volumes = &world.data.volumes;
    world
        .volumes
        .due
        .retain(|volume, _| volumes.there(volume).is_ok());
    let under_way = volumes.list.iter().any(|held| {
        let work = held.operation.as_ref().map(|operation| &operation.work);
        matches!(
            work,
            Some(Work::BackingUp {
                kind: BackupKind::Nightly,
                ..
            })
        )
    });
    if under_way {
        return;
    }
    let due: Vec<String> = world.volumes.due.keys().cloned().collect();
    for volume in due {
        let Ok(held) = world.data.volumes.there(&volume) else {
            continue;
        };
        if held.operation.is_none()
            && let Some(why) = world.data.no_backup_of(held)
        {
            world.volumes.due.remove(&volume);
            missed(world, &volume, why);
            continue;
        }
        match world.data.volume_backup(&volume, BackupKind::Nightly) {
            Ok(work) => {
                world.volumes.due.remove(&volume);
                return begin(world, &volume, work);
            }
            Err(refusal) => {
                world.volumes.due.insert(volume, Some(refusal.message));
            }
        }
    }
}

fn missed(world: &mut World, volume: &str, why: String) {
    let (id, now) = (world.volumes.next_id(), world.now());
    if let Some(held) = world.data.volumes.get_mut(volume) {
        held.record(id, BackupKind::Nightly, BackupState::Missed(why), now);
    }
}

/// Backups that were kept long enough go, with their files.
fn forget_old(world: &mut World, volume: &str) {
    let now = world.now();
    let Some(held) = world.data.volumes.get(volume) else {
        return;
    };
    let mut old = held.expired(now);
    old.retain(|id| !world.data.volumes.is_read(volume, *id));
    if !old.is_empty() {
        forget(world, volume, &old, now);
    }
}

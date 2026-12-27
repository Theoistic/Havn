//! Restores: a backup put into a new database beside the original, over its
//! live data, or into a throwaway copy to see that it can be.

use havn_types::Timestamp;
use havn_ui_contract::data::databases::{Backup, Database, Work};
use havn_ui_contract::data::{Outcome, Receipt, Refusal, Why};

use super::{add, begin, find, stamp, steps};
use crate::world::World;

/// What `name` held in the backup `chosen`, or else at `to`: into a new
/// database beside it, or over its live data.
pub(super) fn restore(
    world: &mut World,
    name: &str,
    chosen: Option<u32>,
    to: Timestamp,
    over_live: bool,
) -> Outcome {
    let database = find(world, name)?;
    database.free_to_restore(&world.data, over_live)?;
    let to = backup_within_the_minute(database, to).unwrap_or(to);
    let base = database.may_restore(chosen, to, world.now(), world.clock())?;
    if chosen.is_none() && base.at != to {
        return Refusal::err(
            Why::Refused,
            format!(
                "Havn keeps no change log between backups yet, so {name} can only be restored to the moment of one of its backups. The nearest before is backup {}, from {}.",
                base.id,
                stamp(world, base.at)
            ),
        );
    }
    let base = base.clone();
    if over_live {
        restore_over(world, name, &base)
    } else {
        restore_beside(world, name, &base)
    }
}

/// Moments are typed to the minute, as backups are shown: when the newest
/// finished backup of that minute was taken.
fn backup_within_the_minute(database: &Database, to: Timestamp) -> Option<Timestamp> {
    let minute = |at: Timestamp| at.as_millis().div_euclid(60_000);
    database
        .backups
        .iter()
        .filter(|backup| backup.state.is_done() && minute(backup.at) == minute(to))
        .map(|backup| backup.at)
        .max()
}

fn restore_over(world: &mut World, name: &str, base: &Backup) -> Outcome {
    find(world, name)?.may_restore_over(&world.data)?;
    let (to, paused) = (base.at, Vec::new());
    begin(world, name, Work::RestoringOver { to, paused });
    steps::start_from(world, name, base.id);
    Ok(Receipt::silent())
}

fn restore_beside(world: &mut World, name: &str, base: &Backup) -> Outcome {
    let original = find(world, name)?;
    let home = original.node.clone();
    let made = original.copy(&world.data, base, base.at)?;
    let (copy, node) = (made.name.clone(), made.node.clone());
    add(world, made)?;
    let (from, to) = (name.to_owned(), base.at);
    begin(world, &copy, Work::RestoringFrom { from, to });
    steps::start_from(world, &copy, base.id);
    Ok(Receipt::note(if node == home {
        format!("Restoring into {copy}, beside {name}. {name} itself is not touched.")
    } else {
        format!(
            "{home} cannot take the copy, so {copy} is being made on {node}. {name} itself is not touched."
        )
    }))
}

/// Starts a test of the newest finished backup of `name`.
pub(super) fn test_newest(world: &mut World, name: &str) {
    let newest = find(world, name)
        .ok()
        .and_then(|database| database.newest_backup().map(|backup| backup.id));
    begin(world, name, Work::TestingRestore);
    if let Some(id) = newest {
        steps::start_from(world, name, id);
    }
}

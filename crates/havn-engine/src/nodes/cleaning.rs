//! Cleaning up a server: when a person asks for it, and by Havn itself once
//! the disk is nearly full.
//!
//! By itself Havn removes only what can be made or fetched again and what it
//! knows as its own: containers it made and forgot, images its releases were
//! made of, and the build cache. An image that somebody else put there goes
//! only when a person says so, and a volume never goes with the rest.

use std::collections::BTreeSet;

use havn_types::ByteSize;
use havn_ui_contract::data::nodes::{Cleaning, Junk, Leftover, nothing_to_remove};
use havn_ui_contract::data::{Outcome, Receipt};
use havn_ui_contract::format;

use super::leftovers;
use crate::builds::is_built;
use crate::chores::{Chore, Cleaner, Target};
use crate::world::World;

/// Seconds until Havn cleans up a server by itself again. What is left after
/// the first time is mostly in use, and asking for it every minute frees
/// nothing.
const AGAIN_AFTER_SECS: u32 = 3_600;

/// Removes what the person was shown and nothing needs since.
pub(super) fn by_hand(world: &mut World, node: &str, kind: Junk) -> Outcome {
    let (targets, size) = take(world, node, kind, |_| true);
    if targets.is_empty() {
        return Err(nothing_to_remove(node, kind));
    }
    let by = Cleaner::Person(world.actor.name.clone());
    world.nodes.ask(node, Chore::CleanUp { kind, targets, by });
    world.nodes.ask(node, Chore::Survey);
    Ok(Receipt::note(format!(
        "Removing {} of {} from {node}. What happened is written under What happened here.",
        format::bytes(size),
        kind.label().to_lowercase()
    )))
}

/// Cleans up `node` if its disk is too full. To be asked right after a look
/// at the disk.
pub(super) fn by_itself(world: &mut World, node: &str) {
    let known = world.data.node(node);
    let Some(percent) = known.and_then(|node| world.data.nodes.cleaning.is_due(node)) else {
        return;
    };
    if world.nodes.about(node).cleans_again_in > 0 {
        return;
    }
    let own = world.servers.images.get(node).cloned().unwrap_or_default();
    let mut asked = false;
    // The build cache last: more of it is free once the images are gone.
    for kind in [Junk::Stopped, Junk::Images, Junk::BuildCache] {
        let (targets, _) = take(world, node, kind, |target| match target {
            Target::Image { id, .. } => own.contains(id),
            Target::Container { .. } | Target::BuildCache => true,
        });
        if !targets.is_empty() {
            let by = Cleaner::Havn { percent };
            world.nodes.ask(node, Chore::CleanUp { kind, targets, by });
            asked = true;
        }
    }
    if asked {
        world.nodes.about_mut(node).cleans_again_in = AGAIN_AFTER_SECS;
        world.nodes.ask(node, Chore::Survey);
    }
}

pub(super) fn set(world: &mut World, cleaning: Cleaning) -> Outcome {
    world.data.nodes.cleaning = cleaning;
    let nodes: Vec<String> = world.nodes.about.keys().cloned().collect();
    for node in nodes {
        world.nodes.about_mut(&node).cleans_again_in = 0;
        leftovers::work_out(world, &node);
    }
    Ok(cleaning.saved())
}

/// Takes what `may` go of `kind` from what is offered on `node`, with how
/// much that is. It counts as gone at once; the next look at the disk says
/// what is really left.
fn take(
    world: &mut World,
    node: &str,
    kind: Junk,
    may: impl Fn(&Target) -> bool,
) -> (Vec<Target>, ByteSize) {
    let offered = |world: &World| {
        let junk = &world.nodes.about(node).junk;
        junk.get(&kind.into()).cloned().unwrap_or_default()
    };
    let size = |world: &World| {
        let detail = world.data.nodes.detail(node);
        let leftover = detail.and_then(|detail| detail.leftover(kind));
        leftover.map(Leftover::size).unwrap_or_default().bytes()
    };
    let shown = offered(world);
    // A release that was begun since may need some of it.
    leftovers::work_out(world, node);
    let before = size(world);
    let mut targets = offered(world);
    targets.retain(|target| shown.contains(target) && may(target));
    no_way_back(world, node, &targets);
    if let Some(usage) = &mut world.nodes.about_mut(node).usage {
        for target in &targets {
            match target {
                Target::Image { id, .. } => usage.images.retain(|image| image.id != *id),
                Target::Container { id, .. } => usage.containers.retain(|one| one.id != *id),
                Target::BuildCache => usage.build_cache = None,
            }
        }
    }
    leftovers::work_out(world, node);
    let freed = before.saturating_sub(size(world));
    (targets, ByteSize(freed))
}

/// What stayed although it was to go, in words. A release whose image is one
/// of that can be gone back to after all.
pub(super) fn kept(world: &mut World, kept: &[(Target, String)]) -> Option<String> {
    let releases = world.data.apps.iter_mut().flat_map(|app| &mut app.releases);
    for release in releases.filter(|release| release.image_removed) {
        let mut labels = kept.iter().map(|(target, _)| target.label());
        if labels.any(|label| label == release.image) {
            release.image_removed = false;
        }
    }
    let (_, why) = kept.first()?;
    // The engine or the server could do none of it, for one reason.
    if kept.len() > 1 && kept.iter().all(|(_, other)| other == why) {
        let count = kept.len();
        return Some(format!(" Kept {count} of them: {why}."));
    }
    let each = kept
        .iter()
        .map(|(target, why)| format!("{} ({why})", target.label()));
    Some(format!(" Kept: {}.", each.collect::<Vec<_>>().join(", ")))
}

/// Writes down which releases lose their image for good with `targets`.
fn no_way_back(world: &mut World, node: &str, targets: &[Target]) {
    let Some(usage) = &world.nodes.about(node).usage else {
        return;
    };
    let goes = |id| {
        let mut targets = targets.iter();
        targets.any(|target| matches!(target, Target::Image { id: gone, .. } if gone == id))
    };
    let gone: BTreeSet<String> = usage
        .images
        .iter()
        .filter(|image| goes(&image.id))
        .flat_map(|image| &image.tags)
        .filter(|tag| is_built(tag))
        .cloned()
        .collect();
    let releases = world.data.apps.iter_mut().flat_map(|app| &mut app.releases);
    for release in releases.filter(|release| gone.contains(&release.image)) {
        release.image_removed = true;
    }
}

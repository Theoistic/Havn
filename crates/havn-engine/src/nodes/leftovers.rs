//! What nothing uses any more: images, the build cache, stopped containers
//! and volumes.

use std::collections::{BTreeMap, BTreeSet};

use havn_runtime_api::{ImageUsage, VolumeUsage};
use havn_types::{ByteSize, ImageId};
use havn_ui_contract::data::apps::App;
use havn_ui_contract::data::nodes::{Junk, Leftover, Volume};

use super::detail_mut;
use crate::builds::is_built;
use crate::chores::Target;
use crate::config::volumes;
use crate::databases;
use crate::observe::{CONTAINER_LABEL, ONCE_LABEL};
use crate::volumes::jobs::COPY_LABEL;
use crate::world::World;

/// Works out the leftovers and unused volumes from what the engine keeps
/// on disk, and remembers exactly what each clean-up would remove.
pub(super) fn work_out(world: &mut World, node: &str) {
    let Some(usage) = world.nodes.about(node).usage.clone() else {
        return;
    };
    let now = world.now();
    // Images a release still needs: a stopped app starts from its live
    // release, a deploy under way may not have made its container yet, and
    // the newest ones built here are in no registry, so going back to them
    // needs them.
    let keep = world.data.nodes.cleaning.keep as usize;
    let mut needed: BTreeSet<&str> = world
        .data
        .apps
        .iter()
        .flat_map(|app| {
            let deploying = world
                .data
                .active_deploy(&app.name)
                .map(|deploy| deploy.release);
            let in_use = app.releases.iter().filter(move |release| {
                Some(release.version) == app.live || Some(release.version) == deploying
            });
            let in_use = in_use.map(|release| release.image.as_str());
            in_use.chain(newest_builds(app, keep)).map(tag_or_digest)
        })
        .collect();
    let (scanner, is_scanner_needed) = crate::scan::scanner(world);
    let scanner = tag_or_digest(scanner);
    if is_scanner_needed {
        needed.insert(scanner);
    }
    let is_needed = |image: &ImageUsage| {
        let mut names = image.tags.iter().chain(&image.digests);
        names.any(|name| needed.contains(tag_or_digest(name)))
    };
    let is_scanner = |image: &ImageUsage| {
        let mut digests = image.digests.iter();
        digests.any(|name| tag_or_digest(name) == scanner)
    };
    let label = |image: &ImageUsage| match image.tags.first() {
        Some(tag) => tag.clone(),
        None if is_scanner(image) => crate::scan::SCANNER.to_owned(),
        None => format!("{} (no name)", short(image.id.as_str())),
    };
    let of_releases: BTreeSet<&str> = world
        .data
        .apps
        .iter()
        .flat_map(|app| &app.releases)
        .map(|release| tag_or_digest(&release.image))
        .collect();
    let is_of_havn = |image: &ImageUsage| {
        let mut names = image.tags.iter().chain(&image.digests);
        is_scanner(image)
            || names.any(|name| is_built(name) || of_releases.contains(tag_or_digest(name)))
    };
    let mut own: BTreeSet<ImageId> = usage
        .images
        .iter()
        .filter(|image| is_of_havn(image))
        .map(|image| image.id.clone())
        .collect();
    let images: Vec<Target> = usage
        .images
        .iter()
        .filter(|image| image.containers == 0)
        .filter(|image| !is_needed(image))
        .map(|image| Target::Image {
            id: image.id.clone(),
            label: label(image),
            size: image.size,
        })
        .collect();
    // Only what Havn made and keeps no record of: a person's own
    // containers on the same engine are never offered for removal.
    let stopped: Vec<Target> = usage
        .containers
        .iter()
        .filter(|container| !container.running)
        .filter(|container| left_behind(world, node, &container.labels))
        .map(|container| Target::Container {
            id: container.id.clone(),
            label: container.name.clone(),
            size: container.size,
        })
        .collect();
    let cache: Vec<Target> = usage
        .build_cache
        .filter(|size| size.bytes() > 0)
        .map(|_| Target::BuildCache)
        .into_iter()
        .collect();

    let item = |target: &Target| match target {
        Target::Image { label, size, .. } | Target::Container { label, size, .. } => {
            (label.clone(), *size)
        }
        Target::BuildCache => (
            "The engine's build cache".to_owned(),
            usage.build_cache.unwrap_or(ByteSize(0)),
        ),
    };
    let shown: Vec<Leftover> = [
        (Junk::Images, &images),
        (Junk::BuildCache, &cache),
        (Junk::Stopped, &stopped),
    ]
    .into_iter()
    .map(|(kind, targets)| Leftover {
        kind,
        items: targets.iter().map(item).collect(),
    })
    .collect();

    // An app's volume is its own, also while the app is stopped, and one
    // that was deleted is on its way out.
    let of_apps = world.data.config.volumes();
    let of_apps: BTreeSet<String> = of_apps
        .filter(|volume| volume.node == node)
        .map(|volume| volumes::runtime_name(&volume.name))
        .collect();
    // A database's is too while its container is made again, and so are the
    // files it keeps from before an upgrade.
    let of_databases = databases::volumes(world, node);
    // One whose release is forgotten is still known by its id.
    let known = world.servers.images.entry(node.to_owned()).or_default();
    known.retain(|id| usage.images.iter().any(|image| image.id == *id));
    known.append(&mut own);
    let about = world.nodes.about_mut(node);
    let mounted = usage.volumes.iter().filter(|volume| volume.containers > 0);
    about
        .seen_mounted
        .extend(mounted.map(|volume| volume.name.clone()));
    let unused: Vec<&VolumeUsage> = usage
        .volumes
        .iter()
        .filter(|volume| volume.containers == 0)
        .filter(|volume| !of_apps.contains(&volume.name) && !of_databases.contains(&volume.name))
        .collect();
    about
        .unused_since
        .retain(|name, _| unused.iter().any(|volume| volume.name == *name));
    let volumes: Vec<Volume> = unused
        .iter()
        .map(|volume| {
            let since = *about.unused_since.entry(volume.name.clone()).or_insert(now);
            let mut what = if about.seen_mounted.contains(&volume.name) {
                "No container mounts it any more".to_owned()
            } else {
                "No container has mounted it since Havn started watching".to_owned()
            };
            if crate::scan::keeps_its_list_in(&volume.name) {
                what = "Havn's image scanner keeps its list of known holes here between scans. Without it, the next scan fetches the list again".to_owned();
            }
            Volume {
                name: volume.name.clone(),
                size: volume.size,
                last_used: since,
                what,
            }
        })
        .collect();

    about.junk = BTreeMap::from([
        (Junk::Images.into(), images),
        (Junk::BuildCache.into(), cache),
        (Junk::Stopped.into(), stopped),
    ]);
    if let Some(detail) = detail_mut(world, node) {
        detail.leftovers = shown;
        detail.volumes = volumes;
    }
}

/// The newest `keep` images that were built here for `app` and were live.
fn newest_builds(app: &App, keep: usize) -> Vec<&str> {
    let mut builds: Vec<&str> = Vec::new();
    let releases = app.releases.iter();
    for release in releases.filter(|one| one.was_live() && !one.image_removed) {
        // A release of new variables has the image of the one before.
        if is_built(&release.image) && !builds.contains(&release.image.as_str()) {
            builds.push(&release.image);
        }
    }
    builds.truncate(keep);
    builds
}

/// Whether a stopped container is one Havn made and no longer keeps: an
/// app container that is not in the snapshot, a one-off container whose run is
/// not on record, or one that a volume was copied through which is deleted by
/// now: of any other the next copy clears it away. Havn's own stopped
/// containers are its to restart, a database's are the database area's, and
/// one without Havn's labels is a person's own.
fn left_behind(world: &World, node: &str, labels: &BTreeMap<String, String>) -> bool {
    if let Some(id) = labels.get(CONTAINER_LABEL) {
        let container = world.data.container(id);
        return container.is_none_or(|container| container.node != node);
    }
    if let Some(key) = labels.get(ONCE_LABEL) {
        return !world.work.tracks_once(key);
    }
    if let Some(volume) = labels.get(COPY_LABEL) {
        let held = world.data.volumes.list.iter();
        let mut there = held.filter(|held| held.deleted.is_none());
        return !there.any(|held| volumes::runtime_name(held.name()) == *volume);
    }
    false
}

/// What tells the image `name` apart: its digest if it is named by one.
/// Engines write the repository before a digest in their own way, so it is
/// left out.
fn tag_or_digest(name: &str) -> &str {
    name.split_once('@').map_or(name, |(_, digest)| digest)
}

/// The start of an image id, as a person can tell it apart.
fn short(id: &str) -> &str {
    let id = id.strip_prefix("sha256:").unwrap_or(id);
    id.get(..12).unwrap_or(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_digest_is_the_same_however_the_repository_is_written() {
        assert_eq!(
            tag_or_digest("docker.io/library/redis@sha256:ab"),
            tag_or_digest("redis@sha256:ab")
        );
        assert_eq!(tag_or_digest("redis:7"), "redis:7");
    }

    #[test]
    fn image_ids_are_shortened_like_the_engine_does() {
        assert_eq!(short("sha256:0123456789abcdef"), "0123456789ab");
        assert_eq!(short("mock:12"), "mock:12");
    }
}

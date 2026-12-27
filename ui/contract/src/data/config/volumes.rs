//! Volumes: disk of an app that outlives its containers.
//!
//! A volume belongs to one process and is on one server, so that process
//! runs on that server only ([`Snapshot::place`]). Deleting one takes it
//! away from the app at once; what is on it goes when no container has it
//! open any more, and until then it is a [`DeletedVolume`]. One that is lost, or
//! whose server was taken out, goes off the record only
//! ([`Snapshot::only_on_record`]).

use std::collections::BTreeSet;
use std::ops::RangeInclusive;

use havn_types::{ByteSize, Timestamp};
use serde::{Deserialize, Serialize};

use super::{AppConfig, Data};
use crate::data::apps::App;
use crate::data::cluster::{ContainerState, Node};
use crate::data::nodes::words;
use crate::data::{Outcome, Receipt, Refusal, Snapshot, Why};
use crate::format;

/// How large a volume may be said to be, in GiB.
pub const VOLUME_GIB: RangeInclusive<u64> = 1..=1_000;
/// The most letters a volume's name takes from where it appears.
const NAMED_AFTER: usize = 30;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Volume {
    /// No two volumes have the same one, whichever app they are of, and none
    /// is ever given again: it ends in when the volume was made. A state of
    /// Havn that is restored from a backup may list volumes to delete, and
    /// must not mean one that was made since.
    pub name: String,
    pub process: String,
    /// Where the process finds it.
    pub mount: String,
    /// What it is meant to hold. Nothing stops it from growing past that.
    pub size: ByteSize,
    /// What is on it, once that was measured.
    pub used: Option<ByteSize>,
    /// The server it is on.
    pub node: String,
    /// A container has had it open: until then there is no such volume, and
    /// nothing to lose.
    #[serde(default)]
    pub made: bool,
    /// That server was taken out, and the one that joined under its name does
    /// not have the volume.
    #[serde(default)]
    pub lost: bool,
}

impl Volume {
    /// What is said of one that is [lost](Volume::lost).
    pub fn lost_words(&self) -> String {
        let Self {
            name,
            process,
            node,
            ..
        } = self;
        format!(
            "The server that joined as {node} does not have {name}: that name went to another computer, or to one with another disk. {process} does not start on an empty volume in its place. Restore a backup over {name}, or delete it to let {process} start without it."
        )
    }

    /// How full it is, 0 to 1 and beyond, once that is known.
    pub fn fullness(&self) -> Option<f64> {
        let used = self.used?;
        Some(used.bytes() as f64 / self.size.bytes().max(1) as f64)
    }

    /// What is said once it is added.
    pub fn added(&self) -> String {
        let Self {
            name,
            process,
            mount,
            node,
            ..
        } = self;
        format!(
            "Added the volume {name} on {node}. {process} sees it at {mount} from its next restart, and can only run on {node} from now on."
        )
    }
}

/// A volume that was deleted, alone or with its app, and is not gone yet:
/// a container still has it open, or the container engine kept it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeletedVolume {
    pub app: String,
    pub volume: Volume,
    /// Who deleted it.
    pub by: String,
    /// Why the last attempt to delete it failed.
    #[serde(default)]
    pub failed: Option<String>,
}

/// What is wrong with `mount` as the place a volume appears at.
pub fn mount_problem(mount: &str) -> Option<String> {
    let inside = |system: &str| {
        let rest = mount.strip_prefix(system);
        rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    let problem = if !mount.starts_with('/') {
        "A full path, starting with /."
    } else if mount.trim_matches('/').is_empty() {
        "Not the root: that would hide the whole image."
    } else if mount.len() > 200 || mount.chars().any(|c| c.is_whitespace() || c.is_control()) {
        "At most 200 characters, without spaces."
    } else if mount.split('/').any(|part| part == "..") {
        "Without \"..\" in it."
    } else if tidy(mount)[1..]
        .split('/')
        .any(|part| part.is_empty() || part == ".")
    {
        "Without \"//\" or \"/./\" in it."
    } else if ["/proc", "/sys", "/dev"].into_iter().any(inside) {
        "Not in /proc, /sys or /dev: those belong to the system."
    } else {
        return None;
    };
    Some(problem.to_owned())
}

/// `mount` as it is kept, so that one place is written one way.
fn tidy(mount: &str) -> &str {
    mount.trim_end_matches('/')
}

impl AppConfig {
    pub fn volumes_of<'a>(&'a self, process: &'a str) -> impl Iterator<Item = &'a Volume> {
        let volumes = self.volumes.iter();
        volumes.filter(move |volume| volume.process == process)
    }

    /// Why `process` cannot have a volume at `mount`, if it cannot.
    pub fn mount_problem(&self, process: &str, mount: &str) -> Option<String> {
        mount_problem(mount).or_else(|| {
            self.volumes_of(process)
                .any(|volume| volume.mount == tidy(mount))
                .then(|| format!("{process} already has a volume at {}.", tidy(mount)))
        })
    }
}

impl Data {
    /// The names of the volumes a container of `process` is made with.
    pub fn volume_names(&self, app: &str, process: &str) -> Vec<String> {
        let volumes = self.of(app).into_iter();
        let volumes = volumes.flat_map(|config| config.volumes_of(process));
        volumes.map(|volume| volume.name.clone()).collect()
    }

    /// Every volume there is, those that were deleted and are not gone too.
    pub fn volumes_mut(&mut self) -> impl Iterator<Item = &mut Volume> {
        let volumes = self.apps.iter_mut().flat_map(|config| &mut config.volumes);
        volumes.chain(self.deleted_volumes.iter_mut().map(|gone| &mut gone.volume))
    }

    /// See [`Data::volumes_mut`].
    pub fn volumes(&self) -> impl Iterator<Item = &Volume> {
        let volumes = self.apps.iter().flat_map(|config| &config.volumes);
        volumes.chain(self.deleted_volumes.iter().map(|gone| &gone.volume))
    }

    /// Keeps the settings of the apps that are `known`. The volumes of the
    /// others are deleted, as `by` wants.
    pub fn keep_apps(&mut self, known: impl Fn(&str) -> bool, by: &str) {
        let (kept, gone) = std::mem::take(&mut self.apps)
            .into_iter()
            .partition(|config| known(&config.app));
        self.apps = kept;
        for AppConfig { app, volumes, .. } in gone {
            let deleted = volumes.into_iter().map(|volume| DeletedVolume {
                app: app.clone(),
                volume,
                by: by.to_owned(),
                failed: None,
            });
            self.deleted_volumes.extend(deleted);
        }
    }
}

impl Snapshot {
    /// Writes down which volumes there are by now: those that a container
    /// that was made has `open`.
    pub fn note_volumes_made(&mut self, open: &BTreeSet<String>) {
        for volume in self.config.volumes_mut() {
            volume.made |= volume.used.is_some() || open.contains(&volume.name);
        }
    }

    /// Whether a container has the volume `name` open.
    pub fn is_mounted(&self, name: &str) -> bool {
        let mut containers = self.cluster.containers.iter();
        containers.any(|container| container.volumes.iter().any(|open| open == name))
    }

    /// The volume a person asked for, or why they cannot have it.
    pub fn new_volume(
        &self,
        app: &App,
        process: &str,
        mount: &str,
        size_gib: u32,
    ) -> Result<Volume, Refusal> {
        let config = self.config.get(&app.name);
        let node = || self.volume_node(&config, process);
        self.volume_where(app, process, mount, size_gib, node)
    }

    /// The volume of an app that does not run yet, on the server `node`.
    pub fn new_volume_on(
        &self,
        app: &App,
        process: &str,
        mount: &str,
        size_gib: u32,
        node: &str,
    ) -> Result<Volume, Refusal> {
        let node = || Ok(node.to_owned());
        self.volume_where(app, process, mount, size_gib, node)
    }

    fn volume_where(
        &self,
        app: &App,
        process: &str,
        mount: &str,
        size_gib: u32,
        node: impl FnOnce() -> Result<String, Refusal>,
    ) -> Result<Volume, Refusal> {
        app.known_process(process)?;
        let config = self.config.get(&app.name);
        if let Some(problem) = mount_problem(mount) {
            return Refusal::err(Why::Invalid, problem);
        }
        if !VOLUME_GIB.contains(&size_gib.into()) {
            let (least, most) = (VOLUME_GIB.start(), VOLUME_GIB.end());
            return Refusal::err(Why::Invalid, format!("Between {least} and {most} GiB."));
        }
        if let Some(problem) = config.mount_problem(process, mount) {
            return Refusal::err(Why::Conflict, problem);
        }
        if app.windows {
            return Refusal::err(
                Why::Refused,
                "Volumes are for Linux apps only for now. Nothing was changed.",
            );
        }
        if self.active_deploy(&app.name).is_some() {
            return Refusal::err(
                Why::Conflict,
                format!(
                    "A deploy of {} is running. Add the volume once it is done.",
                    app.name
                ),
            );
        }
        let node = node()?;
        let size = ByteSize::gib(size_gib.into());
        if let Some(free) = self.node(&node).and_then(Node::free_disk)
            && free < size
        {
            return Refusal::err(
                Why::NoRoom,
                format!(
                    "{node} has {} of disk free, less than {size_gib} GiB.",
                    format::bytes(free)
                ),
            );
        }
        let taken = |name: &str| {
            let mut volumes = self.config.volumes();
            volumes.any(|volume| volume.name == name) || self.volumes.get(name).is_some()
        };
        Ok(Volume {
            name: new_name(&app.name, mount, self.now, taken),
            process: process.to_owned(),
            mount: tidy(mount).to_owned(),
            size,
            used: None,
            node,
            made: false,
            lost: false,
        })
    }

    /// Where a new volume of `process` is made: where its other volume is,
    /// or else where it runs.
    fn volume_node(&self, config: &AppConfig, process: &str) -> Result<String, Refusal> {
        let beside = config.volumes_of(process).next();
        let mut containers = self.cluster.of_process(&config.app, process);
        beside
            .map(|volume| &volume.node)
            .or_else(|| {
                let runs = containers.find(|c| c.state != ContainerState::Stopping);
                runs.map(|container| &container.node)
            })
            .cloned()
            .ok_or_else(|| {
                Refusal::new(
                    Why::Refused,
                    format!(
                        "{process} is not running anywhere. A volume is made on the server the process runs on: start the app first."
                    ),
                )
            })
    }

    /// Why deleting `volume` only takes it off the record, as a sentence.
    /// Nothing if what is on it is deleted too.
    pub fn only_on_record(&self, volume: &Volume) -> Option<String> {
        let node = &volume.node;
        if volume.lost {
            return Some(format!("It is lost already: {node} does not have it."));
        }
        self.was_removed(node).then(|| words::data_stays(node))
    }

    /// Takes the volume `name` away from `app`, as `by` wants.
    pub fn delete_volume(&mut self, app: &str, name: &str, by: &str) -> Outcome {
        let mounted = self.is_mounted(name);
        let mut kept = "";
        if let Some(held) = self.volumes.get(name) {
            held.idle()?;
            if held.newest().is_some() {
                kept = " Its backups are kept for a while, and can be restored to another volume.";
            }
        }
        let volumes = &mut self.config.of_mut(app).volumes;
        let Some(position) = volumes.iter().position(|volume| volume.name == name) else {
            return Refusal::err(Why::Missing, format!("{app} has no volume called {name}."));
        };
        let volume = volumes.remove(position);
        if let Some(why) = self.only_on_record(&volume) {
            return Ok(Receipt::note(format!(
                "{name} is off the record. {why} {} can have a new volume, and run on any server until then.{kept}",
                volume.process
            )));
        }
        let note = if mounted {
            format!(
                "{name} goes with what is on it once no container has it open: restart {}.",
                volume.process
            )
        } else {
            format!("Deleting the volume {name} and what is on it.")
        };
        self.config.deleted_volumes.push(DeletedVolume {
            app: app.to_owned(),
            volume,
            by: by.to_owned(),
            failed: None,
        });
        Ok(Receipt::note(note + kept))
    }
}

/// A name for a volume of `app` at `mount` made `now`, to the second:
/// `shop-var-lib-data-6b26a988`. Another one of that very second that has
/// `taken` it leaves the next.
fn new_name(app: &str, mount: &str, now: Timestamp, taken: impl Fn(&str) -> bool) -> String {
    let letters = mount.trim_matches('/').chars().map(|c| {
        if c.is_ascii_alphanumeric() {
            c.to_ascii_lowercase()
        } else {
            '-'
        }
    });
    let slug: String = letters.take(NAMED_AFTER).collect();
    let mut second = now.as_millis() / 1_000;
    loop {
        let name = format!("{app}-{slug}-{second:x}");
        if !taken(&name) {
            return name;
        }
        second += 1;
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_mount_is_one_plain_full_path() {
        for fine in ["/data", "/data/", "/var/lib/app-1", "/device", "/system"] {
            assert_eq!(mount_problem(fine), None, "{fine}");
        }
        for (mount, says) in [
            ("data", "starting with /"),
            ("", "starting with /"),
            ("/", "the root"),
            ("//", "the root"),
            ("/a b", "without spaces"),
            ("/a/../etc", "\"..\""),
            ("/a//b", "\"//\""),
            ("/a/./b", "\"/./\""),
            ("/proc", "the system"),
            ("/sys/fs", "the system"),
        ] {
            let problem = mount_problem(mount).unwrap();
            assert!(problem.contains(says), "{mount}: {problem}");
        }
    }

    #[test]
    fn a_name_comes_from_the_app_and_the_path_and_is_never_used_twice() {
        let name = |mount: &str, millis: i64, taken: &[&str]| {
            let now = Timestamp::from_millis(millis);
            new_name("shop", mount, now, |name| taken.contains(&name))
        };
        assert_eq!(
            name("/var/lib/Data", 1_797_695_880_000, &[]),
            "shop-var-lib-data-6b26a988"
        );
        assert_eq!(name("/data", 16_500, &[]), "shop-data-10");
        assert_eq!(name("/data", 16_900, &["shop-data-10"]), "shop-data-11");
    }
}

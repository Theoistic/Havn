//! What the old Havn left at the target after it made the backup that this
//! one was restored from, and before it was gone: last night's backups, say.
//! They are what a person wants back most, so this Havn looks for them, for
//! as long as it holds back at each start and once more when it takes over.
//!
//! They are found by name, for what this Havn has: `databases/NAME/ID.dump`,
//! `volumes/NAME/ID.tar.gz` and `buckets/NAME/copies/…`. From then on they
//! are backups like any other, also in that they go after their time.

use std::cmp::Reverse;

use havn_types::{ByteSize, Timestamp};
use havn_ui_contract::data::databases::{Backup, BackupKind, BackupState};

use super::buckets;
use super::dumps::Of;
use crate::remote::{Files, Stored};
use crate::storage::bucket_mut;
use crate::world::World;

/// What is looked for.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Names {
    of: Vec<Of>,
    buckets: Vec<String>,
}

/// What there is of it.
#[derive(Clone, Debug, Default)]
pub(super) struct Found {
    backups: Vec<(Of, u32, Stored)>,
    /// The moments each bucket can be put back to, newest first.
    buckets: Vec<(String, Vec<Timestamp>)>,
}

impl Names {
    /// Everything that `world` has.
    pub(super) fn all(world: &World) -> Self {
        let data = &world.data;
        let databases = data.databases.list.iter();
        let databases = databases.map(|database| Of::Database(database.name.clone()));
        let volumes = data.volumes.list.iter();
        let volumes = volumes.map(|held| Of::Volume(held.name().to_owned()));
        let buckets = data.storage.buckets.iter();
        Self {
            of: databases.chain(volumes).collect(),
            buckets: buckets.map(|bucket| bucket.name.clone()).collect(),
        }
    }

    pub(super) async fn look(self, files: &dyn Files) -> Result<Found, String> {
        let mut found = Found::default();
        for of in self.of {
            let there = files.list(&of.folder_there()).await?.into_iter();
            let mut backups: Vec<(u32, Stored)> = there
                .filter_map(|file| Some((of.id_of(&file.name)?, file)))
                .collect();
            // Of several that waited the newest was sent first. Numbers only
            // count up, so none was made after the one that follows it.
            backups.sort_by_key(|(id, _)| Reverse(*id));
            let mut latest = None;
            for (id, mut file) in backups {
                file.modified = file.modified.into_iter().chain(latest).min();
                latest = file.modified;
                found.backups.push((of.clone(), id, file));
            }
        }
        for name in self.buckets {
            let copies = buckets::copies_of(files, &name).await?;
            found.buckets.push((name, copies));
        }
        Ok(found)
    }
}

/// Puts what was found into the lists.
pub(super) fn take_in(world: &mut World, found: Found) {
    let (site, now) = (world.data.databases.site(), world.now());
    for (of, id, file) in found.backups {
        // One that is to be deleted there is in no list any more.
        if world.copies.dumps.is_leaving(&of, id) {
            continue;
        }
        let Some(backups) = of.backups_mut(world) else {
            continue;
        };
        let size = ByteSize(file.size);
        match backups.iter_mut().find(|backup| backup.id == id) {
            Some(known) if known.state.is_done() => {
                if known.size == size {
                    known.copied.clone_from(&site);
                }
            }
            // The old Havn was still at it, and finished it.
            Some(known) => {
                known.state = BackupState::Done;
                known.size = size;
                known.copied.clone_from(&site);
            }
            None => {
                backups.push(Backup {
                    id,
                    at: file.modified.unwrap_or(now).min(now),
                    kind: BackupKind::Found,
                    size,
                    state: BackupState::Done,
                    tested: None,
                    copied: site.clone(),
                    version: None,
                });
                backups.sort_by_key(|backup| Reverse((backup.at, backup.id)));
            }
        }
    }
    for (name, copies) in found.buckets {
        if let Ok(bucket) = bucket_mut(world, &name) {
            bucket.copies = copies;
        }
    }
}

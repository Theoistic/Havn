//! What stayed on the disks of a server that was taken out, looked for once
//! a server joins under that name. It may be another computer, or the same one
//! with a new disk: what is not there is marked as lost, and nothing is made
//! in its place.

use super::words;
use crate::data::Snapshot;

impl Snapshot {
    /// Marks the databases and the volumes of apps on record for `node` that
    /// are not there. `has_database` and `has_volume` say which are, by their
    /// names. Answers what is written down of it, unless there was nothing to
    /// look for.
    pub fn looked_for_data(
        &mut self,
        node: &str,
        has_database: impl Fn(&str) -> bool,
        has_volume: impl Fn(&str) -> bool,
    ) -> Option<String> {
        let (mut found, mut lost) = (Vec::new(), Vec::new());
        let mut note = |is_lost: bool, what: String| {
            if is_lost {
                lost.push(what);
            } else {
                found.push(what);
            }
        };
        let databases = self.databases.list.iter_mut();
        for database in databases.filter(|database| database.node == node) {
            database.lost = !has_database(&database.name);
            note(database.lost, format!("the database {}", database.name));
        }
        for config in &mut self.config.apps {
            let volumes = config.volumes.iter_mut();
            for volume in volumes.filter(|volume| volume.node == node && volume.made) {
                volume.lost = !has_volume(&volume.name);
                let what = format!("the volume {} of {}", volume.name, config.app);
                note(volume.lost, what);
            }
        }
        words::data_here(&found, &lost)
    }
}

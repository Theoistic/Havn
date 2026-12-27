//! The backups of apps' volumes. What a volume is, is in
//! [`config`](super::config); what is known of its backups is here, and
//! outlives it: they are kept for a while after it is deleted.
//!
//! They go where those of databases go, on the same night and for as long
//! ([`super::databases`]). One is every file of the volume at that time, and
//! is read while the app goes on, unless the volume is set to have its app
//! stopped meanwhile.

use std::collections::BTreeSet;

use havn_types::{ByteSize, Timestamp};
use serde::{Deserialize, Serialize};

use super::config::Volume;
use super::databases::{Backup, BackupKind, Finished};
use super::{Describe, Described};

mod rules;
mod words;

pub use rules::missing;

/// Something that takes a while and that a volume does one of at a time.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Work {
    BackingUp {
        kind: BackupKind,
        /// Its app does not run meanwhile.
        pauses: bool,
    },
    /// All that is on it is being replaced by backup `backup` of `from`,
    /// which is this volume or another one.
    RestoringOver { from: String, backup: u32 },
    /// It is a new one, being filled with backup `backup` of `from`. It is
    /// a volume of its app once it is whole.
    Filling { from: String, backup: u32 },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Operation {
    pub work: Work,
    pub started: Timestamp,
    /// Which of [`Work::steps`] is running.
    pub step: usize,
    /// This stopped the app, and starts it again.
    pub paused: bool,
}

/// A volume was deleted, alone or with its app.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deleted {
    pub at: Timestamp,
    /// How long its backups are kept.
    pub until: Timestamp,
}

/// What is known of the backups of one volume.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Backups {
    pub app: String,
    /// The volume as it is, or as it was when it was deleted.
    pub volume: Volume,
    /// Whether nightly backups are wanted.
    pub nightly: bool,
    /// Whether the app is stopped while its files are read.
    pub pause: bool,
    /// Newest first.
    pub backups: Vec<Backup>,
    /// The backups whose files are on this server. Any other finished one is
    /// only at the backup target.
    #[serde(default)]
    pub here: BTreeSet<u32>,
    pub operation: Option<Operation>,
    pub finished: Option<Finished>,
    /// A restore over it broke off, and what was on it before could not be
    /// put back: what is on it is not whole, and its app does not start on
    /// that. This backup holds what was on it before.
    pub broken: Option<u32>,
    pub deleted: Option<Deleted>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Data {
    /// One for each volume of an app, and for each deleted one that still
    /// has backups.
    pub list: Vec<Backups>,
    /// What is free on the disk backups are written to, which is the one of
    /// Havn's data directory. `None`: nobody could say.
    #[serde(default)]
    pub room: Option<ByteSize>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Cmd {
    BackUp {
        volume: String,
    },
    Download {
        volume: String,
        backup: u32,
    },
    /// Puts backup `backup` of `volume` in the place of all that is on
    /// `over`, which is that volume or another one.
    RestoreOver {
        volume: String,
        backup: u32,
        over: String,
    },
    /// Makes a new volume of it, which `process` of `app` finds at `mount`.
    RestoreAsNew {
        volume: String,
        backup: u32,
        app: String,
        process: String,
        mount: String,
    },
    SetNightly {
        volume: String,
        on: bool,
    },
    /// Whether the app is stopped while the files are read.
    SetPause {
        volume: String,
        on: bool,
    },
    /// Takes the note about the last operation off the page.
    Dismiss {
        volume: String,
    },
}

impl Describe for Cmd {
    fn describe(&self) -> Described {
        match self {
            Cmd::BackUp { volume } => Described::new("backup_volume", volume),
            Cmd::Download { volume, backup } => Described::new(
                "download_volume_backup",
                format!("{volume}, backup {backup}"),
            ),
            Cmd::RestoreOver {
                volume,
                backup,
                over,
            } => Described::new(
                "restore_volume_over",
                if volume == over {
                    format!("{over}, back to backup {backup}")
                } else {
                    format!("{over}, with backup {backup} of {volume}")
                },
            )
            .destructive(),
            Cmd::RestoreAsNew {
                volume,
                backup,
                app,
                process,
                mount,
            } => Described::new(
                "restore_volume_as_new",
                format!("{app} / {process}: {mount}, from backup {backup} of {volume}"),
            ),
            Cmd::SetNightly { volume, on: true } => {
                Described::new("volume_nightly_backups_on", volume)
            }
            // Switching backups off is how data gets lost later.
            Cmd::SetNightly { volume, on: false } => {
                Described::new("volume_nightly_backups_off", volume).destructive()
            }
            Cmd::SetPause { volume, on } => Described::new(
                if *on {
                    "pause_for_volume_backups_on"
                } else {
                    "pause_for_volume_backups_off"
                },
                volume,
            ),
            Cmd::Dismiss { volume } => Described::new("dismiss_volume_note", volume),
        }
    }
}

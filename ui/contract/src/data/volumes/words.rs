//! What is said of an operation on a volume while it goes on and when it
//! has ended.

use super::rules::made_at;
use super::{Backups, Data, Operation, Work};
use crate::clock::Clock;

impl Work {
    /// What is going on, to finish the sentence "shop-data-6b26a988 is …".
    pub fn label(&self) -> String {
        match self {
            Work::BackingUp { .. } => "being backed up".to_owned(),
            Work::RestoringOver { backup, .. } => {
                format!("being replaced by backup {backup}")
            }
            Work::Filling { from, backup } => {
                format!("being filled with backup {backup} of {from}")
            }
        }
    }

    /// The steps, in order, on a volume of `app`. An operation's `step` is
    /// an index into these.
    pub fn steps(&self, app: &str) -> Vec<String> {
        let copy = "Copy the files".to_owned();
        let fetch = "Fetch the backup and read it through".to_owned();
        let (stop, start) = (format!("Stop {app}"), format!("Let {app} run again"));
        match self {
            Work::BackingUp { pauses: false, .. } => vec![copy],
            Work::BackingUp { pauses: true, .. } => vec![stop, copy, start],
            // What may take long, or not work at all, comes before the app
            // is stopped.
            Work::RestoringOver { .. } => vec![
                fetch,
                stop,
                "Take a safety backup of what is there now".to_owned(),
                "Put the files of the backup in its place".to_owned(),
                start,
            ],
            Work::Filling { .. } => {
                vec![fetch, "Make the volume and put the files on it".to_owned()]
            }
        }
    }
}

impl Backups {
    /// What became of the app, to follow what is said of an operation.
    fn app_again(&self) -> String {
        match &self.operation {
            Some(operation) if operation.paused => {
                format!(" {} was stopped meanwhile and runs again.", self.app)
            }
            // It was not running when its turn to be stopped came. Whoever
            // stopped it, or a restore that broke off, had a reason.
            Some(Operation {
                work: Work::RestoringOver { .. },
                step: 2..,
                ..
            }) => format!(" {} did not run before, and is not started.", self.app),
            _ => String::new(),
        }
    }

    /// `done`: what is said of the backup itself.
    pub fn backed_up(&self, done: &str) -> String {
        format!("{done}{}", self.app_again())
    }

    pub fn not_backed_up(&self, why: &str) -> String {
        format!(
            "The backup failed: {why}. Nothing on the volume was changed.{}",
            self.app_again()
        )
    }

    /// The files of `count` of its backups are nowhere to be found.
    pub fn backups_lost(&self, count: usize) -> String {
        let (gone, their) = match count {
            1 => ("1 backup is gone: its file is".to_owned(), "it"),
            _ => (format!("{count} backups are gone: their files are"), "them"),
        };
        format!(
            "{gone} not on this server, and there is no copy at a backup target. Havn's own backup never holds {their}, so this is what happens when Havn is brought back from that on another server."
        )
    }

    /// It is a new volume, and what is on `backup` is put on it from now on.
    pub fn filling(&self, backup: u32) -> String {
        format!(
            "Restoring backup {backup} into {}. {} has it once all files are on it.",
            self.name(),
            self.app
        )
    }

    /// The restore ended before anything on the volume was changed.
    pub fn nothing_changed(&self, why: &str) -> String {
        let step = self.operation.as_ref().map_or(0, |doing| doing.step);
        let happened = match step {
            0 | 1 => "The restore did not begin",
            2 => "The safety backup failed",
            _ => "The files could not be put in place",
        };
        format!(
            "{happened}: {why}. Nothing was changed.{}",
            self.app_again()
        )
    }

    /// The restore broke off, and the volume holds what it held before.
    pub fn put_back(&self, why: &str, safety: u32) -> String {
        format!(
            "The restore broke off: {why}. {} was put back from backup {safety}, so it holds what it held before.{}",
            self.name(),
            self.app_again()
        )
    }

    /// Neither the backup nor what was there before could be put on it.
    pub fn left_broken(&self, why: &str, safety: u32, and_then: &str) -> String {
        format!(
            "The restore broke off: {why}, and putting back backup {safety} failed too: {and_then}. What is on {} is not whole, so {} does not start: restore that backup over it once the cause is fixed.",
            self.name(),
            self.app
        )
    }
}

/// No new volume came of backup `backup` of `from`: what is said there.
pub(super) fn not_filled(from: &str, backup: u32, why: &str) -> String {
    format!(
        "No new volume was made of backup {backup}: {why}. The half-made one is removed. {from} itself was never touched."
    )
}

impl Data {
    /// `backup 3 from 19 Dec 2026, 03:10`, or with the volume it is of when
    /// that is not `volume`.
    fn backup_words(&self, volume: &str, from: &str, backup: u32, clock: Clock) -> String {
        let of = if volume == from {
            String::new()
        } else {
            format!(" of {from}")
        };
        match made_at(self.get(from), backup) {
            Some(at) => format!("backup {backup}{of}, from {}", clock.stamp(at)),
            None => format!("backup {backup}{of}"),
        }
    }

    /// `held` was restored over with backup `backup` of `from`. What was on
    /// it before is in its backup `before`, if there was anything.
    pub fn restored_over(
        &self,
        held: &Backups,
        from: &str,
        backup: u32,
        before: Option<u32>,
        clock: Clock,
    ) -> String {
        let is_that_one = |before: &u32| (held.name(), *before) == (from, backup);
        let before = before.filter(|before| !is_that_one(before));
        let before = before.map_or_else(String::new, |before| {
            format!(" What was on it before is in backup {before}.")
        });
        format!(
            "{} holds {}.{before}{}",
            held.name(),
            self.backup_words(held.name(), from, backup, clock),
            held.app_again()
        )
    }

    /// The new volume `held` was filled with backup `backup` of `from`.
    pub fn filled(&self, held: &Backups, from: &str, backup: u32, clock: Clock) -> String {
        format!(
            "{} holds {}. {} sees it at {} from its next restart.",
            held.name(),
            self.backup_words(held.name(), from, backup, clock),
            held.volume.process,
            held.volume.mount
        )
    }
}

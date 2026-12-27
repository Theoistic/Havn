//! Havn's own data: where it is backed up to, the key its secrets are
//! locked with, and the disk its metrics are on.

use havn_types::{ByteSize, Timestamp};
use serde::{Deserialize, Serialize};

use super::Data;
use crate::data::target::{Account, Site};
use crate::data::{Outcome, Receipt, Refusal, Why};

const YEAR_SECS: u64 = 365 * 86_400;

/// Why Havn's own backup is not started while it is updated.
pub const BACK_UP_AFTER_UPDATE: &str = "Havn is updating. Back up once it is done.";
/// Why it is not told to go elsewhere then: the first backup there, which
/// starts at once, could not.
pub const MOVE_BACKUP_AFTER_UPDATE: &str =
    "Havn is updating. Set where it backs up to once it is done.";
/// What a restored Havn does and does not do, for the person who made it.
pub const HOLDS_BACK: &str = "A restored Havn holds back until you say that it takes over: it makes no backups by itself, and it copies nothing to the backup targets and deletes nothing there, because the old Havn may still use them. It reads from them, so the data of your apps can be brought back first. Before it takes over, the old Havn has to be off for good: two that use the same targets overwrite and delete each other's backups. If you only try a restore, leave it as it is.";
/// Why such a Havn does not do what a person asks it to.
pub const HELD_BACK: &str = "This Havn was restored from a backup and has not taken over from the old one yet. Until it has, it writes nothing to a backup target.";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Backup {
    /// Where Havn's own data is copied to. None until one is set up.
    pub target: Option<String>,
    /// How Havn gets in there, when that is on another server.
    #[serde(default)]
    pub account: Option<Account>,
    /// The last backup that worked.
    pub last: Option<Timestamp>,
    /// How large that one is, as it was written.
    #[serde(default)]
    pub size: ByteSize,
    pub running_since: Option<Timestamp>,
    /// Since when backups fail, and why.
    pub failing: Option<(Timestamp, String)>,
    /// The last time a backup was restored somewhere and compared.
    pub restore_tested: Option<Timestamp>,
    /// When the newest backup last could not be read back, and why. Kept
    /// until a restore test works or the target changes.
    #[serde(default)]
    pub restore_failed: Option<(Timestamp, String)>,
    /// The size of what is backed up.
    #[serde(default)]
    pub data: ByteSize,
}

/// Which backup a Havn was restored from, and when.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Restored {
    pub at: Timestamp,
    /// The name of the archive.
    pub from: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyCopy {
    pub by: String,
    pub at: Timestamp,
}

/// Whether a copy of the encryption key is known to exist elsewhere.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CopyState {
    Missing,
    /// Confirmed more than a year ago: Havn asks again.
    AskAgain(KeyCopy),
    Confirmed(KeyCopy),
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Key {
    pub path: String,
    pub changed: Timestamp,
    pub copy: Option<KeyCopy>,
    /// Earlier keys kept so that older backups can still be read.
    pub earlier_kept: u32,
}

impl Key {
    pub fn copy_state(&self, now: Timestamp) -> CopyState {
        match &self.copy {
            None => CopyState::Missing,
            Some(copy) if now.duration_since(copy.at).as_secs() > YEAR_SECS => {
                CopyState::AskAgain(copy.clone())
            }
            Some(copy) => CopyState::Confirmed(copy.clone()),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MetricsDisk {
    pub used_gib: f64,
    pub total_gib: f64,
}

impl MetricsDisk {
    /// From this share on, the page warns.
    pub const ALERT_FROM: f64 = 0.90;
    /// From this share on, the oldest fine-grained data is dropped.
    pub const TRIM_FROM: f64 = 0.95;

    pub fn ratio(&self) -> f64 {
        if self.total_gib > 0.0 {
            self.used_gib / self.total_gib
        } else {
            0.0
        }
    }
}

impl Backup {
    /// A backup failed, for `why`. Since when they fail stays as it was.
    pub fn fail(&mut self, now: Timestamp, why: String) {
        let since = self.failing.as_ref().map_or(now, |(since, _)| *since);
        self.failing = Some((since, why));
    }
}

impl Data {
    /// Whether this Havn leaves the backup targets as they are, and starts no
    /// nightly work: it was restored, and the old one may still run.
    pub fn holds_back(&self) -> bool {
        self.restored.is_some()
    }

    /// This Havn starts for the first time since it was restored. It holds
    /// back from now on, and what the old one was in the middle of is not its
    /// own.
    pub fn was_restored(&mut self, restored: Restored) {
        // Every archive says so: the backup it is was being made.
        self.backup.running_since = None;
        self.backup.failing = None;
        self.restored = Some(restored);
    }

    /// This restored Havn is the one that counts from now on.
    pub fn take_over(&mut self) -> Outcome {
        if self.restored.take().is_none() {
            return Refusal::err(
                Why::Conflict,
                "This Havn holds nothing back, so there is nothing to take over.",
            );
        }
        Ok(Receipt::note(
            "This Havn has taken over. Backups that wait are copied now, Havn's own data is backed up at the next full hour, and the nightly work starts with the next night.",
        ))
    }

    /// Where a backup that is asked for now goes, or why none can start.
    pub fn check_backup(&self) -> Result<String, Refusal> {
        let Some(target) = &self.backup.target else {
            return Refusal::err(
                Why::Refused,
                "There is nowhere to back up to yet. Set a backup target first.",
            );
        };
        if self.holds_back() {
            return Refusal::err(Why::Refused, HELD_BACK);
        }
        self.no_backup_runs()?;
        if self.update.is_running() {
            return Refusal::err(Why::Conflict, BACK_UP_AFTER_UPDATE);
        }
        Ok(target.clone())
    }

    /// Refuses what cannot be done while Havn's own backup is running. To a
    /// server far away one may take minutes, so it says since when.
    pub fn no_backup_runs(&self) -> Result<(), Refusal> {
        let Some(since) = self.backup.running_since else {
            return Ok(());
        };
        let to = match &self.backup.target {
            Some(target) => format!(" to {target}"),
            None => String::new(),
        };
        let since = self.installation.clock().time(since);
        Refusal::err(
            Why::Conflict,
            format!(
                "Havn's own backup{to} has been running since {since}. Try again when it is done."
            ),
        )
    }

    /// Backs up to `address` from now on, getting in with `account`.
    /// Nothing known of the earlier target holds for it; starting the first
    /// backup is the caller's. The same place again is another way into it.
    pub fn back_up_to(&mut self, address: &str, account: Option<Account>) -> Outcome {
        if self.update.is_running() {
            return Refusal::err(Why::Conflict, MOVE_BACKUP_AFTER_UPDATE);
        }
        let held = self.holds_back();
        let once_taken_over = || {
            Ok(Receipt::note(format!(
                "Havn backs up to {address} every hour once it has taken over from the old one."
            )))
        };
        let backup = &mut self.backup;
        let earlier =
            (backup.target.as_deref()).map(|target| Site::new(target, backup.account.as_ref()));
        if earlier == Some(Site::new(address, account.as_ref())) {
            if account.is_none() {
                return Refusal::err(
                    Why::Conflict,
                    format!("Havn already backs up to {address}."),
                );
            }
            backup.account = account;
            if held {
                return once_taken_over();
            }
            return Ok(Receipt::note(format!(
                "Havn signs in at {address} with this from now on. A backup starts now, to try it."
            )));
        }
        let moved = earlier.is_some();
        *backup = Backup {
            target: Some(address.to_owned()),
            account,
            running_since: backup.running_since,
            data: backup.data,
            ..Backup::default()
        };
        if held {
            return once_taken_over();
        }
        Ok(Receipt::note(if moved {
            format!(
                "Havn now backs up to {address}, every hour. Earlier backups stay where they were."
            )
        } else {
            format!("Havn now backs up to {address}, every hour. The first backup starts now.")
        }))
    }

    /// Notes that `by` has a copy of the key stored elsewhere.
    pub fn confirm_key_copy(&mut self, by: String, now: Timestamp) -> Receipt {
        self.key.copy = Some(KeyCopy { by, at: now });
        Receipt::note(
            "Noted. Havn asks again in a year whether the copy is still where you put it.",
        )
    }

    pub fn forget_key_copy(&mut self) -> Outcome {
        if self.key.copy.take().is_none() {
            return Refusal::err(
                Why::Conflict,
                "No copy is on record, so there is nothing to take back.",
            );
        }
        Ok(Receipt::note(
            "Noted: there is no known copy of the key any more.",
        ))
    }

    /// Refuses to change the key while something still needs this one.
    pub fn check_key_change(&self) -> Result<(), Refusal> {
        if self.update.is_running() {
            return Refusal::err(
                Why::Conflict,
                "Havn is updating. Change the key once it is done.",
            );
        }
        // It is written with the current key.
        self.no_backup_runs()
    }

    /// Every secret is locked with a new key now.
    pub fn key_changed(&mut self, now: Timestamp) -> Receipt {
        self.key.changed = now;
        self.key.copy = None;
        self.key.earlier_kept += 1;
        Receipt::note(
            "The key is changed and every stored secret is locked with the new one. Store a copy of the new key: the copy you had opens nothing made from now on.",
        )
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::clock;

    #[test]
    fn a_key_copy_is_asked_about_again_after_a_year() {
        let now = clock::utc(2026, 12, 19, 15, 58, 0);
        let mut key = Key::default();
        assert_eq!(key.copy_state(now), CopyState::Missing);
        let copy = |days: u64| KeyCopy {
            by: "Tóra S.".to_owned(),
            at: now.minus(Duration::from_secs(days * 86_400)),
        };
        key.copy = Some(copy(30));
        assert!(matches!(key.copy_state(now), CopyState::Confirmed(_)));
        key.copy = Some(copy(400));
        assert!(matches!(key.copy_state(now), CopyState::AskAgain(_)));
    }

    #[test]
    fn another_way_into_the_same_target_keeps_what_is_known_of_it() {
        let mut data = Data::default();
        data.back_up_to("s3://b", Some(Account::default())).unwrap();
        data.backup.last = Some(clock::utc(2026, 12, 19, 15, 0, 0));
        let other = Account {
            user: "KEY2".to_owned(),
            ..Account::default()
        };
        data.back_up_to("s3://b", Some(other.clone())).unwrap();
        assert_eq!(data.backup.account, Some(other));
        assert!(data.backup.last.is_some());

        // A bucket of the same name at another storage is another target.
        let elsewhere = Account {
            endpoint: "https://s3.example.com".to_owned(),
            ..Account::default()
        };
        data.back_up_to("s3://b", Some(elsewhere.clone())).unwrap();
        assert_eq!(data.backup.account, Some(elsewhere));
        assert_eq!(data.backup.last, None);

        data.back_up_to("/mnt/havn", None).unwrap();
        assert_eq!((data.backup.last, &data.backup.account), (None, &None));
        assert!(data.back_up_to("/mnt/havn", None).is_err());
    }

    #[test]
    fn a_restored_havn_holds_back_until_it_takes_over() {
        let mut data = Data::default();
        data.back_up_to("s3://b", Some(Account::default())).unwrap();
        assert_eq!(data.take_over().unwrap_err().why, Why::Conflict);

        // Every archive has the backup it is under way.
        data.backup.running_since = Some(clock::utc(2026, 12, 19, 14, 0, 0));
        data.was_restored(Restored {
            at: clock::utc(2026, 12, 20, 9, 0, 0),
            from: "havn-backup-20261219T140000Z.havnbak".to_owned(),
        });
        assert_eq!(data.backup.running_since, None);
        assert_eq!(data.check_backup().unwrap_err().message, HELD_BACK);
        let moved = data.back_up_to("/mnt/havn", None).unwrap().note.unwrap();
        assert!(moved.contains("once it has taken over"), "{moved}");

        data.take_over().unwrap();
        assert!(!data.holds_back() && data.check_backup().is_ok());
    }

    #[test]
    fn what_waits_for_a_backup_says_since_when_it_runs_and_where_to() {
        let mut data = Data::default();
        data.back_up_to("s3://b", Some(Account::default())).unwrap();
        assert!(data.check_key_change().is_ok());
        data.backup.running_since = Some(clock::utc(2026, 12, 19, 14, 0, 0));
        let words =
            "Havn's own backup to s3://b has been running since 14:00. Try again when it is done.";
        for refused in [data.check_key_change(), data.check_backup().map(drop)] {
            assert_eq!(refused.unwrap_err().message, words);
        }
    }
}

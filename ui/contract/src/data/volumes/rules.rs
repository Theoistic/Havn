//! What is refused about the backups of volumes, in which words, and what
//! follows from the records alone. The simulation and the engine both ask
//! here, as with [databases](crate::data::databases).

use std::collections::BTreeSet;

use havn_types::{ByteSize, Timestamp};

use super::words::not_filled;
use super::{Backups, Data, Deleted, Finished, Operation, Work};
use crate::data::apps::App;
use crate::data::config::{DeletedVolume, Volume};
use crate::data::databases::{
    self, Backup, BackupKind, BackupState, KEPT_AFTER_DELETE_DAYS, NOWHERE_TO_BACK_UP, days,
    expired_backups, finished_backup, last_failed,
};
use crate::data::{Outcome, Receipt, Refusal, Snapshot, Why};
use crate::format;

pub fn missing(volume: &str) -> Refusal {
    Refusal::new(
        Why::Missing,
        format!("There is no volume called {volume}. It may have been deleted."),
    )
}

impl Backups {
    /// Of a volume that was just added: nothing yet, and every night from
    /// now on.
    pub fn new(app: &str, volume: Volume) -> Self {
        Self {
            app: app.to_owned(),
            volume,
            nightly: true,
            pause: false,
            backups: Vec::new(),
            here: BTreeSet::new(),
            operation: None,
            finished: None,
            broken: None,
            deleted: None,
        }
    }

    pub fn name(&self) -> &str {
        &self.volume.name
    }

    /// It does `work` from `now` on. What is said of the last time is old.
    pub fn begin(&mut self, work: Work, now: Timestamp) {
        self.operation = Some(Operation {
            work,
            started: now,
            step: 0,
            paused: false,
        });
        self.finished = None;
    }

    /// What it did has ended, with `text` about how.
    pub fn finish(&mut self, ok: bool, text: String, now: Timestamp) {
        self.operation = None;
        self.finished = Some(Finished { at: now, ok, text });
    }

    /// Writes down that backup `id` was begun `now`, or was due.
    pub fn record(&mut self, id: u32, kind: BackupKind, state: BackupState, now: Timestamp) {
        if state.is_done() {
            self.here.insert(id);
        }
        let backup = Backup {
            id,
            at: now,
            kind,
            size: ByteSize(0),
            state,
            tested: None,
            copied: None,
            version: None,
        };
        self.backups.insert(0, backup);
    }

    pub fn backup_mut(&mut self, id: u32) -> Option<&mut Backup> {
        self.backups.iter_mut().find(|backup| backup.id == id)
    }

    /// Writes down how backup `id`, which was begun, ended.
    pub fn taken(&mut self, id: u32, state: BackupState, size: ByteSize) {
        if state.is_done() {
            self.here.insert(id);
        }
        if let Some(backup) = self.backup_mut(id) {
            backup.state = state;
            backup.size = size;
        }
    }

    /// Takes the records of the backups `ids` out, and returns them.
    pub fn forget(&mut self, ids: &[u32]) -> Vec<Backup> {
        self.here.retain(|id| !ids.contains(id));
        let (gone, kept) = std::mem::take(&mut self.backups)
            .into_iter()
            .partition(|backup| ids.contains(&backup.id));
        self.backups = kept;
        gone
    }

    /// The newest finished one.
    pub fn newest(&self) -> Option<&Backup> {
        self.backups.iter().find(|backup| backup.state.is_done())
    }

    /// Whether what is on it is worth backing up before it is replaced.
    pub fn is_whole(&self) -> bool {
        self.broken.is_none() && !self.volume.lost
    }

    /// When the last backup of it failed or was missed, and why, to follow
    /// a colon. Nothing when it went through.
    pub fn last_failed(&self) -> Option<(Timestamp, &str)> {
        last_failed(&self.backups)
    }

    /// The backups of it that were kept long enough. What was on it before a
    /// restore broke off is not among them while it is not whole.
    pub fn expired(&self, now: Timestamp) -> Vec<u32> {
        let mut expired = expired_backups(&self.backups, now);
        expired.retain(|id| Some(*id) != self.broken);
        expired
    }

    /// Backup `id`, if it can be downloaded or restored.
    pub fn backup(&self, id: u32) -> Result<&Backup, Refusal> {
        finished_backup(self.name(), &self.backups, id)
    }

    /// A volume does one thing at a time.
    pub fn idle(&self) -> Result<(), Refusal> {
        match &self.operation {
            Some(operation) => Refusal::err(
                Why::Conflict,
                format!(
                    "{} is {}. Wait for that to finish.",
                    self.name(),
                    operation.work.label()
                ),
            ),
            None => Ok(()),
        }
    }

    /// Whether it is a new one that is not a volume of its app yet.
    pub fn is_being_filled(&self) -> bool {
        let work = self.operation.as_ref().map(|operation| &operation.work);
        matches!(work, Some(Work::Filling { .. }))
    }

    /// Whether its app does not run until what it does now is done.
    fn holds_back(&self) -> bool {
        match self.operation.as_ref().map(|operation| &operation.work) {
            Some(Work::BackingUp { pauses, .. }) => *pauses,
            Some(Work::RestoringOver { .. }) => true,
            Some(Work::Filling { .. }) | None => false,
        }
    }

    /// The finished backups whose files are only at the backup target.
    pub fn only_there(&self) -> impl Iterator<Item = &Backup> {
        let done = self.backups.iter().filter(|backup| backup.state.is_done());
        done.filter(|backup| !self.here.contains(&backup.id))
    }
}

impl Data {
    pub fn get(&self, volume: &str) -> Option<&Backups> {
        self.list.iter().find(|held| held.name() == volume)
    }

    pub fn get_mut(&mut self, volume: &str) -> Option<&mut Backups> {
        self.list.iter_mut().find(|held| held.name() == volume)
    }

    /// The backups of `volume`, which may be deleted by now.
    pub fn known(&self, volume: &str) -> Result<&Backups, Refusal> {
        self.get(volume).ok_or_else(|| missing(volume))
    }

    /// The backups of `volume`, which is one of an app.
    pub fn there(&self, volume: &str) -> Result<&Backups, Refusal> {
        let held = self.known(volume)?;
        if held.deleted.is_some() {
            return Err(missing(volume));
        }
        Ok(held)
    }

    /// [`Data::there`], to change them.
    pub fn there_mut(&mut self, volume: &str) -> Result<&mut Backups, Refusal> {
        self.there(volume)?;
        self.get_mut(volume).ok_or_else(|| missing(volume))
    }

    pub fn set_nightly(&mut self, volume: &str, on: bool) -> Outcome {
        self.there_mut(volume)?.nightly = on;
        Ok(Receipt::silent())
    }

    pub fn set_pause(&mut self, volume: &str, on: bool) -> Outcome {
        self.there_mut(volume)?.pause = on;
        Ok(Receipt::silent())
    }

    pub fn dismiss(&mut self, volume: &str) -> Outcome {
        self.known(volume)?;
        if let Some(held) = self.get_mut(volume) {
            held.finished = None;
        }
        Ok(Receipt::silent())
    }

    /// The volume that keeps `app` from running: its app is stopped while it
    /// is copied or restored over.
    pub fn holds_back(&self, app: &str) -> Option<&Backups> {
        let mut of_app = self.list.iter().filter(|held| held.app == app);
        of_app.find(|held| held.holds_back())
    }

    /// The volume of `app` a restore broke off on.
    pub fn broken_of(&self, app: &str) -> Option<&Backups> {
        let mut of_app = self.list.iter().filter(|held| held.app == app);
        of_app.find(|held| held.broken.is_some() && held.deleted.is_none())
    }

    /// Whether a restore reads backup `id` of `volume` now.
    pub fn is_read(&self, volume: &str, id: u32) -> bool {
        self.list.iter().any(|held| {
            let work = held.operation.as_ref().map(|operation| &operation.work);
            matches!(
                work,
                Some(Work::RestoringOver { from, backup } | Work::Filling { from, backup })
                    if from == volume && *backup == id
            )
        })
    }

    /// The files of backups of `volume` that need not be on this server: of
    /// those at the target all but the newest. A volume can be large, and a
    /// file of it for every night would fill the disk. What a restore reads
    /// stays until that is done.
    pub fn spare(&self, volume: &str, databases: &databases::Data) -> Vec<u32> {
        let Some(held) = self.get(volume) else {
            return Vec::new();
        };
        let newest = held.newest().map(|backup| backup.id);
        let copied = held.backups.iter().filter(|b| databases.is_copied(b));
        let ids = copied.map(|backup| backup.id);
        ids.filter(|id| held.here.contains(id) && Some(*id) != newest)
            .filter(|id| !self.is_read(volume, *id))
            .collect()
    }

    /// The backups of `volume` whose files are neither on this server nor at
    /// the target, so that there is nothing to restore from them.
    pub fn lost(&self, volume: &str, databases: &databases::Data) -> Vec<u32> {
        let Some(held) = self.get(volume) else {
            return Vec::new();
        };
        let nowhere = held.only_there().filter(|b| !databases.is_copied(b));
        let ids = nowhere.map(|backup| backup.id);
        ids.filter(|id| !self.is_read(volume, *id)).collect()
    }

    /// Havn goes to the backup target of until now no more. What is only
    /// there stays there, and is no backup Havn has.
    pub fn leave_target(&mut self) {
        let left = self.list.iter().map(|held| {
            let ids = held.only_there().map(|backup| backup.id);
            ids.filter(|id| !self.is_read(held.name(), *id)).collect()
        });
        let left: Vec<Vec<u32>> = left.collect();
        for (held, left) in self.list.iter_mut().zip(left) {
            held.forget(&left);
        }
    }
}

impl Snapshot {
    /// Brings what is known of backups in line with the volumes the apps
    /// have now.
    pub fn follow_volumes(&mut self) {
        let list = &mut self.volumes.list;
        for config in &self.config.apps {
            for volume in &config.volumes {
                match list.iter_mut().find(|held| held.name() == volume.name) {
                    Some(held) if held.volume != *volume => held.volume.clone_from(volume),
                    Some(_) => {}
                    None => list.push(Backups::new(&config.app, volume.clone())),
                }
            }
        }
        for held in list.iter_mut() {
            let config = self.config.of(&held.app);
            let there = config.is_some_and(|config| {
                let mut volumes = config.volumes.iter();
                volumes.any(|volume| volume.name == held.volume.name)
            });
            if !there && held.deleted.is_none() && !held.is_being_filled() {
                held.deleted = Some(Deleted {
                    at: self.now,
                    until: self.now.plus(days(KEPT_AFTER_DELETE_DAYS)),
                });
            }
        }
        list.retain(|held| {
            held.deleted.is_none() || held.operation.is_some() || held.newest().is_some()
        });
    }

    /// What keeps `app` from running for now, as a sentence.
    pub fn held_back(&self, app: &str) -> Option<String> {
        if let Some((database, work)) = self.databases.holds_back(app) {
            return Some(format!(
                "{app} uses {}, which is {}.",
                database.name,
                work.label()
            ));
        }
        // One that never ran has nothing to go on with until its database
        // is there. One that runs is only restarted with the address then.
        if let Some(database) = self.databases.being_created_for(app)
            && self.app(app).is_some_and(|app| app.live.is_none())
        {
            return Some(format!(
                "{app} gets the database {}, which is being created.",
                database.name
            ));
        }
        let held = self.volumes.holds_back(app)?;
        let work = &held.operation.as_ref()?.work;
        Some(format!(
            "{app} is stopped while its volume {} is {}.",
            held.name(),
            work.label()
        ))
    }

    /// Refuses to run `app` on a volume a restore broke off on.
    pub fn volumes_are_whole(&self, app: &str) -> Result<(), Refusal> {
        let Some((held, id)) = self
            .volumes
            .broken_of(app)
            .and_then(|held| Some((held, held.broken?)))
        else {
            return Ok(());
        };
        Refusal::err(
            Why::Refused,
            format!(
                "What is on {name}, a volume of {app}, is not whole: a restore over it broke off. Restore a backup over it first. Backup {id} holds what was on it before.",
                name = held.name()
            ),
        )
    }

    /// Why no backup of `held` can be taken until something is changed, to
    /// follow a colon.
    pub fn no_backup_of(&self, held: &Backups) -> Option<String> {
        if self.databases.target.is_none() {
            return Some("no backup target is set up".to_owned());
        }
        if held.volume.lost {
            return Some(format!("{} does not have it any more", held.volume.node));
        }
        if held.broken.is_some() {
            return Some("a restore over it broke off, and what is on it is not whole".to_owned());
        }
        // It can turn out as large as what is on the volume, and one that
        // fills the disk would keep Havn from saving anything.
        let (used, room) = (held.volume.used?, self.volumes.room?);
        (room < used).then(|| {
            format!(
                "the disk of Havn's data directory, where backups are made, has {} free, and it holds {}, which a backup can be as large as",
                format::bytes(room),
                format::bytes(used)
            )
        })
    }

    /// Whether there is room to fetch backup `id` of `volume` from the
    /// target, if it is only there, and for `more` to be written after it.
    pub fn room_to_fetch(&self, volume: &str, id: u32, more: ByteSize) -> Result<(), Refusal> {
        let held = self.volumes.known(volume)?;
        let size = held.backup(id)?.size;
        let needed = ByteSize(size.bytes().saturating_add(more.bytes()));
        match self.volumes.room {
            Some(room) if room < needed && !held.here.contains(&id) => {
                let safety = if more.bytes() > 0 {
                    format!(", and the safety backup can take {}", format::bytes(more))
                } else {
                    String::new()
                };
                Refusal::err(
                    Why::NoRoom,
                    format!(
                        "Backup {id} has to be fetched from the backup target first and is {}{safety}. The disk of Havn's data directory has {} free. Nothing was changed.",
                        format::bytes(size),
                        format::bytes(room)
                    ),
                )
            }
            _ => Ok(()),
        }
    }

    /// Why the server `node` cannot be talked to, to follow its name.
    fn why_away(&self, node: &str) -> Option<&'static str> {
        if self.was_removed(node) {
            return Some("was removed");
        }
        let reports = self.node(node).is_some_and(|n| n.state.is_reporting());
        (!reports).then_some("is not reporting")
    }

    /// Whether the server `held` is on can be talked to.
    pub fn volume_reachable(&self, held: &Backups) -> Result<(), Refusal> {
        let node = &held.volume.node;
        let Some(why) = self.why_away(node) else {
            return Ok(());
        };
        Refusal::err(
            Why::Failed,
            format!(
                "{node} {why}, so {} cannot be reached. Nothing was changed.",
                held.name()
            ),
        )
    }

    /// Whether the app of `held` can be kept from running now.
    fn may_hold_back(&self, held: &Backups) -> Result<(), Refusal> {
        let app = &held.app;
        let deploying = self.active_deploy(app);
        let why = deploying.map(|_| format!("A deploy of {app} is running."));
        match why.or_else(|| self.held_back(app)) {
            Some(why) => Refusal::err(Why::Conflict, format!("{why} Wait for that to finish.")),
            None => Ok(()),
        }
    }

    /// A backup of `volume` that begins now, or why none can.
    pub fn volume_backup(&self, volume: &str, kind: BackupKind) -> Result<Work, Refusal> {
        let held = self.volumes.there(volume)?;
        held.idle()?;
        if self.databases.target.is_none() {
            return Refusal::err(Why::Refused, NOWHERE_TO_BACK_UP);
        }
        if let Some(why) = self.no_backup_of(held) {
            return Refusal::err(
                Why::Refused,
                format!("{volume} cannot be backed up: {why}."),
            );
        }
        if !held.volume.made {
            return Refusal::err(
                Why::Refused,
                format!(
                    "{volume} cannot be backed up: no running container has had it open yet, so there is nothing on it."
                ),
            );
        }
        self.volume_reachable(held)?;
        // Also when the app stands still already: it must not start meanwhile,
        // and what it stands still for may end before the copy does.
        let pauses = held.pause;
        if pauses {
            self.may_hold_back(held)?;
        }
        Ok(Work::BackingUp { kind, pauses })
    }

    /// The restore of backup `backup` of `volume` over the volume `over`, or
    /// why it cannot begin.
    pub fn volume_restore_over(
        &self,
        volume: &str,
        backup: u32,
        over: &str,
    ) -> Result<Work, Refusal> {
        self.volumes.known(volume)?.backup(backup)?;
        let held = self.volumes.there(over)?;
        held.idle()?;
        self.volume_reachable(held)?;
        self.may_hold_back(held)?;
        // What is on it now is backed up first, unless that is worth nothing.
        if held.is_whole()
            && let Some(why) = self.no_backup_of(held)
        {
            return Refusal::err(
                Why::Refused,
                format!(
                    "What is on {over} now cannot be backed up first: {why}. Nothing was changed."
                ),
            );
        }
        let safety = held.volume.used.filter(|_| held.is_whole());
        self.room_to_fetch(volume, backup, safety.unwrap_or_default())?;
        Ok(Work::RestoringOver {
            from: volume.to_owned(),
            backup,
        })
    }

    /// The new volume a person asked for, being filled with backup `backup`
    /// of `volume`, or why they cannot have it.
    pub fn volume_from_backup(
        &self,
        volume: &str,
        backup: u32,
        app: &App,
        process: &str,
        mount: &str,
    ) -> Result<Backups, Refusal> {
        let from = self.volumes.known(volume)?;
        self.room_to_fetch(volume, backup, ByteSize(0))?;
        let gib = from.volume.size.bytes() / ByteSize::gib(1).bytes();
        let size = u32::try_from(gib).unwrap_or(u32::MAX);
        let new = self.new_volume(app, process, mount, size)?;
        if let Some(why) = self.why_away(&new.node) {
            return Refusal::err(
                Why::Failed,
                format!(
                    "A new volume of {process} has to be on {}, which {why}. Nothing was changed.",
                    new.node
                ),
            );
        }
        let mut others = self
            .volumes
            .list
            .iter()
            .filter(|held| held.is_being_filled());
        if others.any(|held| {
            held.app == app.name
                && held.volume.process == new.process
                && held.volume.mount == new.mount
        }) {
            return Refusal::err(
                Why::Conflict,
                format!("A volume for {process} at {mount} is being filled already."),
            );
        }
        let mut held = Backups::new(&app.name, new);
        let from = volume.to_owned();
        held.begin(Work::Filling { from, backup }, self.now);
        Ok(held)
    }

    /// All of a backup is on the volume `name` now, whatever became of it
    /// before.
    pub fn volume_is_whole(&mut self, name: &str) {
        let of_apps = self.config.volumes_mut();
        let held = self.volumes.get_mut(name);
        let held = held.map(|held| {
            held.broken = None;
            &mut held.volume
        });
        for volume in of_apps.filter(|volume| volume.name == name).chain(held) {
            volume.made = true;
            volume.lost = false;
            // It is measured again.
            volume.used = None;
        }
    }

    /// The new volume `name` is whole: its app has it from now on. Or why it
    /// cannot have it any more, to follow a colon.
    pub fn volume_is_filled(&mut self, name: &str) -> Result<(), String> {
        let Some(held) = self.volumes.get(name) else {
            return Err("it is gone".to_owned());
        };
        let made = true;
        let (app, volume) = (
            held.app.clone(),
            Volume {
                made,
                ..held.volume.clone()
            },
        );
        let found = self
            .app(&app)
            .ok_or(format!("{app} was deleted meanwhile"))?;
        if found.process(&volume.process).is_none() {
            return Err(format!("{app} has no process {} any more", volume.process));
        }
        let config = self.config.of_mut(&app);
        if let Some(problem) = config.mount_problem(&volume.process, &volume.mount) {
            return Err(problem.trim_end_matches('.').to_owned());
        }
        config.volumes.push(volume);
        Ok(())
    }

    /// The new volume `name` did not become whole, and goes. Why is said at
    /// the volume whose backup it was made of.
    pub fn volume_not_filled(&mut self, name: &str, why: &str) {
        let list = &mut self.volumes.list;
        let Some(position) = list.iter().position(|held| held.name() == name) else {
            return;
        };
        let held = list.remove(position);
        let work = held.operation.map(|operation| operation.work);
        if let Some(Work::Filling { from, backup }) = work
            && let Some(source) = self.volumes.get_mut(&from)
        {
            source.finished = Some(Finished {
                at: self.now,
                ok: false,
                text: not_filled(&from, backup, why),
            });
        }
        self.config.deleted_volumes.push(DeletedVolume {
            app: held.app,
            volume: held.volume,
            by: "Havn".to_owned(),
            failed: None,
        });
    }

    /// The deleted volumes whose backups were kept long enough by now. One
    /// that something is being restored from stays another night.
    pub fn volumes_kept_long_enough(&self) -> Vec<String> {
        let kept = self.volumes.list.iter().filter(|held| {
            let deleted = held.deleted.as_ref();
            let mut backups = held.backups.iter();
            held.operation.is_none()
                && deleted.is_some_and(|gone| gone.until <= self.now)
                && !backups.any(|backup| self.volumes.is_read(held.name(), backup.id))
        });
        kept.map(|held| held.name().to_owned()).collect()
    }
}

/// When a volume is said to be from, for a list of its backups.
pub(super) fn made_at(held: Option<&Backups>, id: u32) -> Option<Timestamp> {
    let backup = held?.backups.iter().find(|backup| backup.id == id)?;
    Some(backup.at)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::data::databases::Work as DatabaseWork;
    use crate::data::target::Account;

    const NOW: Timestamp = Timestamp::from_millis(1_797_695_880_000);

    fn volume(name: &str) -> Volume {
        Volume {
            name: name.to_owned(),
            process: "web".to_owned(),
            mount: "/data".to_owned(),
            size: ByteSize::gib(1),
            used: None,
            node: "hel1-a".to_owned(),
            made: true,
            lost: false,
        }
    }

    fn backup(id: u32, copied: bool) -> Backup {
        Backup {
            id,
            at: NOW.minus(days(30 - u64::from(id))),
            kind: BackupKind::Nightly,
            size: ByteSize::mib(1),
            state: BackupState::Done,
            tested: None,
            copied: copied.then(|| crate::data::target::Site::new("s3://b", None)),
            version: None,
        }
    }

    /// `shop` with one volume that has `backups`, newest first.
    fn with(backups: Vec<Backup>) -> Snapshot {
        let mut data = Snapshot::empty(NOW);
        data.config
            .of_mut("shop")
            .volumes
            .push(volume("shop-data-1"));
        data.follow_volumes();
        let held = &mut data.volumes.list[0];
        held.here = backups.iter().map(|backup| backup.id).collect();
        held.backups = backups;
        data
    }

    fn ids<'a>(backups: impl IntoIterator<Item = &'a Backup>) -> Vec<u32> {
        backups.into_iter().map(|backup| backup.id).collect()
    }

    /// `volume` reads backup `backup` of shop-data-1.
    fn reads(data: &mut Snapshot, volume: Volume, backup: u32) {
        let mut other = Backups::new("shop", volume);
        let from = "shop-data-1".to_owned();
        other.begin(Work::RestoringOver { from, backup }, NOW);
        data.volumes.list.push(other);
    }

    #[test]
    fn every_volume_is_followed_and_outlived_by_its_backups() {
        let mut data = with(vec![backup(1, false)]);
        assert!(data.volumes.list[0].nightly && !data.volumes.list[0].pause);

        data.config.of_mut("shop").volumes[0].used = Some(ByteSize::mib(3));
        data.config
            .of_mut("shop")
            .volumes
            .push(volume("shop-data-2"));
        data.follow_volumes();
        assert_eq!(data.volumes.list[0].volume.used, Some(ByteSize::mib(3)));
        assert_eq!(data.volumes.list.len(), 2);

        data.config.keep_apps(|_| false, "tora");
        data.follow_volumes();
        let left: Vec<&str> = data.volumes.list.iter().map(Backups::name).collect();
        assert_eq!(left, ["shop-data-1"], "the other one had no backup");
        let gone = data.volumes.list[0].deleted.clone().unwrap();
        assert_eq!((gone.at, gone.until), (NOW, NOW.plus(days(30))));
        assert!(data.volumes.there("shop-data-1").is_err());
        assert!(data.volumes.known("shop-data-1").is_ok());

        assert!(data.volumes_kept_long_enough().is_empty());
        data.now = gone.until;
        assert_eq!(data.volumes_kept_long_enough(), ["shop-data-1"]);
    }

    #[test]
    fn what_was_there_before_a_broken_restore_is_kept_whatever_its_age() {
        let mut data = with(vec![backup(3, false), backup(2, false), backup(1, false)]);
        let held = &mut data.volumes.list[0];
        assert_eq!(held.expired(NOW), [2, 1]);
        held.broken = Some(1);
        assert_eq!(held.expired(NOW), [2]);
        let refusal = data.volumes_are_whole("shop").unwrap_err();
        assert!(refusal.message.contains("Backup 1 holds"), "{refusal:?}");
        assert!(data.volumes_are_whole("booking").is_ok());
    }

    #[test]
    fn leaving_the_target_forgets_what_is_only_there() {
        let mut data = with(vec![
            backup(4, true),
            backup(3, true),
            backup(2, true),
            backup(1, false),
        ]);
        data.volumes.list[0].here = [4, 1].into();
        reads(&mut data, volume("shop-data-2"), 2);
        data.volumes.leave_target();
        assert_eq!(
            ids(&data.volumes.list[0].backups),
            [4, 2, 1],
            "2 is being read, and 1 never left"
        );

        // On a fresh server not even the newest is here.
        let mut data = with(vec![backup(2, true), backup(1, true)]);
        data.volumes.list[0].here.clear();
        data.volumes.leave_target();
        assert!(data.volumes.list[0].backups.is_empty());
    }

    #[test]
    fn an_app_is_held_back_only_while_it_has_to_stand_still() {
        let mut data = with(Vec::new());
        let mut held_back_by = |work: Work| {
            data.volumes.list[0].operation = Some(Operation {
                work,
                started: NOW,
                step: 0,
                paused: false,
            });
            data.held_back("shop")
        };
        let kind = BackupKind::Manual;
        assert_eq!(
            held_back_by(Work::BackingUp {
                kind,
                pauses: false
            }),
            None
        );
        assert_eq!(
            held_back_by(Work::BackingUp { kind, pauses: true }).unwrap(),
            "shop is stopped while its volume shop-data-1 is being backed up."
        );
        let from = "shop-data-1".to_owned();
        assert!(held_back_by(Work::RestoringOver { from, backup: 1 }).is_some());
        assert!(data.config.of("shop").is_some());
    }

    #[test]
    fn of_what_was_copied_only_the_newest_has_to_stay_here() {
        let mut data = with(vec![
            backup(4, true),
            backup(3, true),
            backup(2, true),
            backup(1, false),
        ]);
        data.databases.target = Some("s3://b".to_owned());
        data.databases.account = Some(Account::default());
        let site = data.databases.site();
        for backup in &mut data.volumes.list[0].backups[..3] {
            backup.copied.clone_from(&site);
        }
        reads(&mut data, volume("shop-data-2"), 2);
        let spare = |data: &Snapshot| data.volumes.spare("shop-data-1", &data.databases);
        let lost = |data: &Snapshot| data.volumes.lost("shop-data-1", &data.databases);
        assert_eq!(spare(&data), [3]);
        assert!(lost(&data).is_empty());

        data.volumes.list[0].here.clear();
        assert_eq!(ids(data.volumes.list[0].only_there()), [4, 3, 2, 1]);
        assert!(spare(&data).is_empty());
        assert_eq!(lost(&data), [1], "the others are at the target");
    }

    #[test]
    fn what_has_to_be_fetched_needs_room_too() {
        let mut data = with(vec![backup(2, true), backup(1, true)]);
        data.volumes.list[0].here = [2].into();
        let fits = |data: &Snapshot, id, more| {
            let room = data.room_to_fetch("shop-data-1", id, ByteSize::mib(more));
            room.map_err(|refusal| (refusal.why, refusal.message))
        };
        assert_eq!(fits(&data, 1, 100), Ok(()), "nobody said how much there is");
        data.volumes.room = Some(ByteSize::mib(3));
        assert_eq!(fits(&data, 1, 2), Ok(()));
        assert_eq!(fits(&data, 2, 100), Ok(()), "that one is here");
        let (why, said) = fits(&data, 1, 3).unwrap_err();
        assert_eq!(why, Why::NoRoom);
        assert!(said.contains("the safety backup can take"), "{said}");
    }

    #[test]
    fn what_a_deleted_volume_leaves_stays_while_it_is_restored_from() {
        let mut data = with(vec![backup(1, false)]);
        data.volumes.list[0].deleted = Some(Deleted {
            at: NOW,
            until: NOW,
        });
        reads(&mut data, volume("shop-data-2"), 1);
        assert!(data.volumes_kept_long_enough().is_empty());
        data.volumes.list[1].operation = None;
        assert_eq!(data.volumes_kept_long_enough(), ["shop-data-1"]);
    }

    /// The databases' area asks this one, and the other way round.
    #[test]
    fn a_database_being_restored_holds_back_a_pause() {
        let mut data = with(Vec::new());
        let mut database = databases::Database::new(
            "pg-shop",
            databases::Kind::Postgres,
            "17",
            "hel1-a",
            ByteSize::gib(1),
            ByteSize::gib(1),
            NOW,
        );
        database.apps = vec!["shop".to_owned()];
        database.operation = Some(databases::Operation {
            work: DatabaseWork::RestoringOver {
                to: NOW,
                paused: Vec::new(),
            },
            started: NOW,
            step: 0,
            trouble: None,
        });
        data.databases.list.push(database);
        let held = &data.volumes.list[0];
        let refusal = data.may_hold_back(held).unwrap_err();
        assert_eq!(refusal.why, Why::Conflict);
        assert!(refusal.message.contains("uses pg-shop"), "{refusal:?}");
    }
}

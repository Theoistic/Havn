//! What is refused about databases, in which words, and the rules that
//! follow from a record alone. The simulation and the engine both ask
//! here, so they give the same answers. What only one of them can know (a
//! container engine that is down, something that is not built yet) it refuses
//! itself.

use havn_types::{ByteSize, Timestamp};

use super::{
    Backup, BackupKind, BackupState, DISK_GIB, Data, Database, FREE_FOR_HAVN, KEEP_DAYS,
    KEPT_AFTER_DELETE_DAYS, Kept, Kind, MEMORY_MIB, Precheck, Way, Work,
};
use crate::clock::{Clock, Zone, span};
use crate::data::cluster::Node;
use crate::data::{Refusal, Snapshot, Why};
use crate::format;

/// Said where a backup is wanted while [`Data::target`] is not set.
pub const NOWHERE_TO_BACK_UP: &str =
    "No backup target is set up, so there is nowhere to put a backup.";
/// Said where an upgrade is wanted while [`Data::target`] is not set.
pub const NO_WAY_BACK: &str =
    "No backup target is set up, and an upgrade is not started without a backup to go back to.";
/// Why an app has all its databases on one server, and runs there.
pub const ONLY_BESIDE: &str = "An app runs on the server of its databases, because a database can only be reached from its own server.";
/// Seconds between midnight and the nightly backups: they run at 03:10.
pub const NIGHTLY_AT_SECS: i64 = 3 * 3_600 + 10 * 60;

const DAY_MS: i64 = 86_400_000;

/// The night that `now` belongs to in `zone`, counted in days. It changes
/// when the backups of a new night are due.
pub fn backup_night(zone: Zone, now: Timestamp) -> i64 {
    let offset = i64::from(zone.offset_minutes(now)) * 60_000;
    (now.as_millis() + offset - NIGHTLY_AT_SECS * 1_000).div_euclid(DAY_MS)
}

pub fn missing(name: &str) -> Refusal {
    Refusal::new(
        Why::Missing,
        format!("There is no database called {name}. It may have been deleted."),
    )
}

// ---- a new one ----

/// What is wrong with `name` as the name of a new database, if anything.
pub fn name_problem(name: &str, data: &Data) -> Option<String> {
    let allowed = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
    if name.is_empty() {
        Some("A database needs a name.".to_owned())
    } else if name.len() > 30 {
        Some("At most 30 characters.".to_owned())
    } else if !name.starts_with(|c: char| c.is_ascii_lowercase()) {
        Some("It has to start with a lower-case letter.".to_owned())
    } else if !name.chars().all(allowed) || name.ends_with('-') {
        Some("Only lower-case letters, digits and dashes, and no dash at the end.".to_owned())
    } else if name == "new" {
        Some(
            "A database cannot be called new: its address would be the address of this page."
                .to_owned(),
        )
    } else if data.get(name).is_some() {
        Some(format!("There is already a database called {name}."))
    } else if data.kept.iter().any(|kept| kept.name == name) {
        Some(format!(
            "A deleted database called {name} still has backups. Pick another name until they are gone."
        ))
    } else {
        None
    }
}

/// Why `node` cannot hold a database that wants this much, if it cannot.
/// Finishes the sentence "tor-1 …".
pub fn node_problem(
    data: &Snapshot,
    node: &Node,
    memory: ByteSize,
    disk: ByteSize,
) -> Option<String> {
    if node.os.is_windows() {
        return Some("runs Windows, and databases need Linux".to_owned());
    }
    no_room(data, node, memory, disk)
}

/// Why `node` cannot take anything new that wants this much, if it cannot.
/// Finishes the sentence "tor-1 …".
pub fn no_room(data: &Snapshot, node: &Node, memory: ByteSize, disk: ByteSize) -> Option<String> {
    if !node.state.is_reporting() {
        return Some("is not reporting".to_owned());
    }
    if !node.state.takes_work() {
        return Some("takes nothing new right now".to_owned());
    }
    let short = |free: u64, wanted: u64, what: &str| {
        (free < wanted).then(|| {
            format!(
                "has {} of {what} free, {} short",
                format::bytes(ByteSize(free)),
                format::bytes(ByteSize(wanted - free))
            )
        })
    };
    let free_memory = data.cluster.free_memory(node, &data.databases);
    node.free_disk()
        .and_then(|free| short(free.bytes(), disk.bytes(), "disk"))
        .or_else(|| short(free_memory, memory.bytes(), "memory"))
}

/// What was asked for as sizes, if a database may have that much.
fn sizes(memory_mib: u64, disk_gib: u64) -> Result<(ByteSize, ByteSize), Refusal> {
    if !MEMORY_MIB.contains(&memory_mib) || !DISK_GIB.contains(&disk_gib) {
        return Refusal::err(
            Why::Invalid,
            "The memory or the disk asked for is outside what a database may have.",
        );
    }
    Ok((ByteSize::mib(memory_mib), ByteSize::gib(disk_gib)))
}

/// The record of a new database, or why there cannot be one.
pub fn new_database(
    data: &Snapshot,
    name: &str,
    kind: Kind,
    version: &str,
    node: &str,
    memory_mib: u64,
    disk_gib: u64,
) -> Result<Database, Refusal> {
    if let Some(problem) = name_problem(name, &data.databases) {
        let taken = data.databases.get(name).is_some();
        return Refusal::err(if taken { Why::Conflict } else { Why::Invalid }, problem);
    }
    if !kind.versions().contains(&version) {
        return Refusal::err(
            Why::Invalid,
            format!("Havn does not offer {} {version}.", kind.label()),
        );
    }
    let (memory, disk) = sizes(memory_mib, disk_gib)?;
    let server = data.cluster.known_node(node)?;
    if let Some(problem) = node_problem(data, server, memory, disk) {
        return Refusal::err(
            Why::NoRoom,
            format!("{node} {problem}. The database was not created."),
        );
    }
    Ok(Database::new(
        name, kind, version, node, memory, disk, data.now,
    ))
}

impl Snapshot {
    /// Whether `app` can be linked to `database`, which may be one that is
    /// only just asked for.
    pub fn can_link(&self, app: &str, database: &Database) -> Result<(), Refusal> {
        self.databases.variable_is_free(app, database)?;
        self.can_run_beside(app, database)
    }

    /// Whether `app` can run on the server of `database`, using that in
    /// place of the one it now gets the same variable from.
    fn can_run_beside(&self, app: &str, database: &Database) -> Result<(), Refusal> {
        let (name, node) = (&database.name, &database.node);
        let other = self
            .databases
            .used_by(app)
            .find(|other| other.kind.variable() != database.kind.variable() && other.node != *node);
        let volumes = self.config.of(app).map(|config| &config.volumes);
        let volume = volumes
            .into_iter()
            .flatten()
            .find(|volume| volume.node != *node);
        let why = if let Some(other) = other {
            format!(
                "{app} uses {}, which is on {}, and {name} is on {node}.",
                other.name, other.node
            )
        } else if let Some(volume) = volume {
            format!(
                "{app} has the volume {}, which is on {}, and {name} is on {node}.",
                volume.name, volume.node
            )
        } else if self.app(app).is_some_and(|app| app.windows) {
            format!("{app} is built for Windows, and {name} runs on Linux.")
        } else {
            return Ok(());
        };
        Refusal::err(Why::Refused, format!("{why} {ONLY_BESIDE}"))
    }
}

impl Data {
    /// A linked database gives the app its address in a variable, and each
    /// variable holds one: refused when `app` already gets the variable of
    /// `database` from another one.
    fn variable_is_free(&self, app: &str, database: &Database) -> Result<(), Refusal> {
        let variable = database.kind.variable();
        let other = self.list.iter().find(|other| {
            other.kind.variable() == variable && other.name != database.name && other.is_linked(app)
        });
        match other {
            Some(Database { name: other, .. }) => Refusal::err(
                Why::Conflict,
                format!("{app} already gets its {variable} from {other}. Unlink {other} first."),
            ),
            None => Ok(()),
        }
    }

    /// Whether work on another of `app`'s databases than `name` keeps it
    /// paused. That work then starts the app again, instead of the one on
    /// `name`.
    pub fn leave_to_another(&mut self, name: &str, app: &str) -> bool {
        let others = self.list.iter_mut().filter(|other| other.name != name);
        let mut pausing = others
            .filter(|other| other.is_linked(app))
            .filter_map(|other| other.operation.as_mut()?.work.paused_mut());
        let Some(paused) = pausing.next() else {
            return false;
        };
        paused.push(app.to_owned());
        true
    }

    /// The databases that are [lost](Database::lost) on `server` while
    /// something is under way on them, and what is said of each. It ends:
    /// it would go on with a new, empty volume.
    pub fn lost_at_work(&self, server: &str) -> Vec<(String, String)> {
        let there = self.list.iter().filter(|database| database.node == server);
        let lost = there.filter(|database| database.lost && database.operation.is_some());
        lost.map(|database| (database.name.clone(), database.lost_words()))
            .collect()
    }

    /// A name for a copy of `name` that nothing has yet.
    fn copy_name(&self, name: &str) -> String {
        let base: String = name.chars().take(18).collect();
        let base = base.trim_end_matches('-');
        (1..)
            .map(|n| {
                if n == 1 {
                    format!("{base}-restored")
                } else {
                    format!("{base}-restored-{n}")
                }
            })
            .find(|candidate| name_problem(candidate, self).is_none())
            .unwrap_or_else(|| format!("{base}-restored"))
    }
}

// ---- one that is there ----

/// The `may_…` functions answer a command: `Ok` when it can be carried
/// out, or else the refusal that says why not.
impl Database {
    /// A database does one thing at a time.
    pub fn idle(&self) -> Result<(), Refusal> {
        match &self.operation {
            Some(operation) => Refusal::err(
                Why::Conflict,
                format!(
                    "{} is {}. Wait for that to finish.",
                    self.name,
                    operation.work.label()
                ),
            ),
            None => Ok(()),
        }
    }

    /// Like [`Database::idle`], for what helps one that cannot get past
    /// something: a copy made of a backup, or its deletion.
    pub fn idle_or_stuck(&self) -> Result<(), Refusal> {
        match self.trouble() {
            Some(_) => Ok(()),
            None => self.idle(),
        }
    }

    /// Whether its container may be made again: that would end a backup
    /// being taken in it.
    pub fn may_restart(&self) -> Result<(), Refusal> {
        let mut backups = self.backups.iter();
        if backups.any(|backup| backup.state == BackupState::Running) {
            return Refusal::err(
                Why::Conflict,
                format!(
                    "{} is {}. Wait for that to finish.",
                    self.name,
                    Work::BackingUp.label()
                ),
            );
        }
        Ok(())
    }

    /// Its server was taken out of the cluster, and it is on record only.
    pub fn is_left_behind(&self, data: &Snapshot) -> bool {
        data.was_removed(&self.node)
    }

    /// Whether its server says nothing: then Havn can neither see it nor
    /// touch it.
    pub fn is_silent(&self, data: &Snapshot) -> bool {
        data.node(&self.node)
            .is_none_or(|node| !node.state.is_reporting())
    }

    /// What is said of one that is [lost](Database::lost).
    pub fn lost_words(&self) -> String {
        format!(
            "The server that joined as {node} has none of the data of {name}: that name went to another computer, or to one with another disk.",
            node = self.node,
            name = self.name
        )
    }

    /// Whether it is there, on a server that can be talked to.
    pub fn reachable(&self, data: &Snapshot) -> Result<(), Refusal> {
        if self.lost {
            return Refusal::err(
                Why::Failed,
                format!(
                    "{} Restore a backup of it as a copy, or delete it. Nothing was changed.",
                    self.lost_words()
                ),
            );
        }
        if self.is_left_behind(data) {
            return Refusal::err(
                Why::Failed,
                format!(
                    "{node} was removed, and {name} stayed on its disks, so it cannot be reached. Let {node} join again under that name, or restore a backup of {name} beside it. Nothing was changed.",
                    node = self.node,
                    name = self.name
                ),
            );
        }
        if self.is_silent(data) {
            return Refusal::err(
                Why::Failed,
                format!(
                    "{} is not reporting, so {} cannot be reached. Nothing was changed.",
                    self.node, self.name
                ),
            );
        }
        Ok(())
    }

    pub fn may_show_password(&self) -> Result<(), Refusal> {
        if self.is_new() {
            return Refusal::err(
                Why::Conflict,
                format!(
                    "{} is still being created. It has no password yet.",
                    self.name
                ),
            );
        }
        Ok(())
    }

    pub fn may_link(&self, data: &Snapshot, app: &str) -> Result<(), Refusal> {
        let name = &self.name;
        if self.is_linked(app) {
            return Refusal::err(Why::Conflict, format!("{app} is already linked to {name}."));
        }
        if self.is_new() {
            return Refusal::err(Why::Conflict, format!("{name} is still being created."));
        }
        data.can_link(app, self)
    }

    pub fn may_unlink(&self, app: &str) -> Result<(), Refusal> {
        if !self.is_linked(app) {
            return Refusal::err(
                Why::Conflict,
                format!("{app} is not linked to {}.", self.name),
            );
        }
        Ok(())
    }

    /// Whether `app` may be pointed at it, away from the one it uses now.
    pub fn may_point(&self, data: &Snapshot, app: &str) -> Result<(), Refusal> {
        self.idle()?;
        if self.is_linked(app) {
            return Refusal::err(Why::Conflict, format!("{app} already uses {}.", self.name));
        }
        data.can_run_beside(app, self)
    }

    /// The memory and the disk it is to have, if it may have that much.
    pub fn may_resize(
        &self,
        data: &Snapshot,
        memory_mib: u64,
        disk_gib: u64,
    ) -> Result<(ByteSize, ByteSize), Refusal> {
        self.idle()?;
        self.reachable(data)?;
        let (memory, disk) = sizes(memory_mib, disk_gib)?;
        if memory != self.memory {
            self.may_restart()?;
        }
        if disk < self.used {
            return Refusal::err(
                Why::Invalid,
                format!(
                    "{} holds {}, so its disk cannot go below that.",
                    self.name,
                    format::bytes(self.used)
                ),
            );
        }
        // Only what is asked for on top of what it has must fit.
        let more_memory = ByteSize(memory.bytes().saturating_sub(self.memory.bytes()));
        let more_disk = ByteSize(disk.bytes().saturating_sub(self.disk.bytes()));
        let problem = data
            .node(&self.node)
            .and_then(|server| node_problem(data, server, more_memory, more_disk));
        if let Some(problem) = problem {
            return Refusal::err(
                Why::NoRoom,
                format!("{} {problem}. Nothing was changed.", self.node),
            );
        }
        Ok((memory, disk))
    }

    pub fn may_delete(&self, data: &Snapshot, apps_may_break: bool) -> Result<(), Refusal> {
        // One that was left behind or lost is taken off the record.
        if !self.lost && !self.is_left_behind(data) {
            self.idle_or_stuck()?;
            self.reachable(data)?;
        }
        let linked = data.still_there(&self.apps);
        if !linked.is_empty() && !apps_may_break {
            return Refusal::err(
                Why::Refused,
                format!(
                    "{} is still linked to {}. Unlink first, or confirm that they may break.",
                    self.name,
                    linked.join(" and ")
                ),
            );
        }
        Ok(())
    }

    /// What stays of it when it is deleted now, if it has finished backups.
    pub fn kept(&self, now: Timestamp) -> Option<Kept> {
        let backups = self
            .backups
            .iter()
            .filter(|backup| backup.state.is_done())
            .count();
        (backups > 0).then(|| Kept {
            name: self.name.clone(),
            kind: self.kind,
            deleted: now,
            backups,
            until: now.plus(days(KEPT_AFTER_DELETE_DAYS)),
        })
    }
}

pub(in crate::data) fn days(count: u64) -> std::time::Duration {
    std::time::Duration::from_secs(count * 86_400)
}

// ---- backups and restores ----

impl Database {
    pub fn may_back_up(&self, data: &Snapshot) -> Result<(), Refusal> {
        self.idle()?;
        self.reachable(data)?;
        if data.databases.target.is_none() {
            return Refusal::err(Why::Refused, NOWHERE_TO_BACK_UP);
        }
        Ok(())
    }

    /// Backup `id`, if there is a file of it to download.
    pub fn may_download(&self, id: u32) -> Result<&Backup, Refusal> {
        finished_backup(&self.name, &self.backups, id)
    }

    /// Whether a restore of it may begin, over its live data or into a copy.
    /// What is under way on a silent server may never end, and its backups are
    /// with Havn.
    pub fn free_to_restore(&self, data: &Snapshot, over_live: bool) -> Result<(), Refusal> {
        if over_live {
            self.idle()
        } else if self.is_silent(data) {
            Ok(())
        } else {
            self.idle_or_stuck()
        }
    }

    pub fn may_test_restore(&self, data: &Snapshot) -> Result<(), Refusal> {
        self.idle()?;
        if self.newest_backup().is_none() {
            return Refusal::err(
                Why::Refused,
                format!("{} has no finished backup to test.", self.name),
            );
        }
        self.reachable(data)
    }

    /// The backup a restore starts from: the `chosen` one, or the one that
    /// the moment `to` goes back to. `clock` writes the moments the refusals
    /// name.
    pub fn may_restore(
        &self,
        chosen: Option<u32>,
        to: Timestamp,
        now: Timestamp,
        clock: Clock,
    ) -> Result<&Backup, Refusal> {
        if let Some(id) = chosen {
            return finished_backup(&self.name, &self.backups, id);
        }
        let nothing = || {
            Refusal::new(
                Why::Refused,
                format!(
                    "{} has no finished backup, so there is nothing to restore from.",
                    self.name
                ),
            )
        };
        let oldest = self.oldest_restorable().ok_or_else(nothing)?;
        if to < oldest {
            return Refusal::err(
                Why::Invalid,
                format!(
                    "{} cannot be restored to a moment before its oldest backup, which is from {}.",
                    self.name,
                    clock.stamp(oldest)
                ),
            );
        }
        if to > now {
            return Refusal::err(Why::Invalid, "That moment has not happened yet.");
        }
        self.base_for(to).ok_or_else(nothing)
    }

    /// Whether its live data may be restored over: nothing else is to use
    /// it meanwhile.
    pub fn may_restore_over(&self, data: &Snapshot) -> Result<(), Refusal> {
        self.reachable(data)?;
        self.may_restart()?;
        self.may_pause_apps(data, "restoring over")
    }

    /// Whether the linked apps can be paused. A deploy would start one of
    /// them `before` the work is over.
    fn may_pause_apps(&self, data: &Snapshot, before: &str) -> Result<(), Refusal> {
        let apps = data.still_there(&self.apps);
        if let Some(app) = apps.iter().find(|app| data.active_deploy(app).is_some()) {
            return Refusal::err(
                Why::Conflict,
                format!(
                    "A deploy of {app} is running. Wait for it to finish before {before} {}.",
                    self.name
                ),
            );
        }
        let mut volumes = apps.iter().filter_map(|app| data.volumes.holds_back(app));
        if let Some(why) = volumes.find_map(|held| data.held_back(&held.app)) {
            return Refusal::err(Why::Conflict, format!("{why} Wait for that to finish."));
        }
        Ok(())
    }

    /// The version `backup` was taken on, which is the one a copy made from
    /// it runs.
    pub fn version_of<'a>(&'a self, backup: &'a Backup) -> &'a str {
        backup.version.as_deref().unwrap_or(&self.version)
    }

    /// The record of a copy that is to hold what this one held at `to`, made
    /// from the backup `base`. It goes beside the original if that server can
    /// take it, and otherwise to the first server that can.
    pub fn copy(&self, data: &Snapshot, base: &Backup, to: Timestamp) -> Result<Database, Refusal> {
        let mut servers: Vec<&Node> = data.cluster.nodes.iter().collect();
        servers.sort_by_key(|server| server.name != self.node);
        let mut reasons = Vec::new();
        for server in servers {
            if let Some(problem) = node_problem(data, server, self.memory, self.disk) {
                reasons.push(format!("{} {problem}", server.name));
                continue;
            }
            return Ok(Database {
                nightly: false,
                restored_from: Some((self.name.clone(), to)),
                ..Database::new(
                    &data.databases.copy_name(&self.name),
                    self.kind,
                    self.version_of(base),
                    &server.name,
                    self.memory,
                    self.disk,
                    data.now,
                )
            });
        }
        Refusal::err(
            Why::NoRoom,
            format!(
                "No server has room for a copy of {}: {}. Nothing was changed.",
                self.name,
                reasons.join("; ")
            ),
        )
    }
}

// Of anything that is backed up: a database, a volume.

/// Backup `id` of `name`, which are its `backups`, if there is a file of it.
pub fn finished_backup<'a>(
    name: &str,
    backups: &'a [Backup],
    id: u32,
) -> Result<&'a Backup, Refusal> {
    match backups.iter().find(|backup| backup.id == id) {
        None => Refusal::err(
            Why::Missing,
            format!("{name} has no backup {id}. It may have been removed after {KEEP_DAYS} days."),
        ),
        Some(backup) if !backup.state.is_done() => Refusal::err(
            Why::Conflict,
            format!("Backup {id} did not finish, so there is nothing in it."),
        ),
        Some(backup) => Ok(backup),
    }
}

/// When the last of `backups`, newest first, failed or was missed, and why,
/// to follow a colon. Nothing when it went through.
pub fn last_failed(backups: &[Backup]) -> Option<(Timestamp, &str)> {
    let mut ended = backups.iter();
    let last = ended.find(|backup| backup.state != BackupState::Running)?;
    match &last.state {
        BackupState::Failed(why) | BackupState::Missed(why) => Some((last.at, why)),
        BackupState::Done | BackupState::Running => None,
    }
}

/// Those of `backups`, newest first, that were kept long enough: those older
/// than [`KEEP_DAYS`]. The newest finished one is never among them: when
/// nothing was backed up since, it is all there is.
pub fn expired_backups(backups: &[Backup], now: Timestamp) -> Vec<u32> {
    let oldest = now.minus(days(KEEP_DAYS));
    let newest = backups.iter().find(|backup| backup.state.is_done());
    let newest = newest.map(|backup| backup.id);
    let expired = backups
        .iter()
        .filter(|backup| backup.at < oldest && Some(backup.id) != newest);
    expired.map(|backup| backup.id).collect()
}

// ---- upgrades ----

// Guesses, in seconds, of how long an upgrade keeps a database from its apps.

/// The server stops and starts.
const RESTART_SECS: u64 = 20;
/// The apps stop and start too.
const PAUSE_SECS: u64 = 60;
/// On top of that for each GiB it holds: to build the indexes again, and to
/// write everything out and load it, which builds them too.
const REBUILD_SECS_PER_GIB: u64 = 60;
const COPY_SECS_PER_GIB: u64 = 120;

impl Database {
    /// What an upgrade to `to` would run into, as far as that can be told
    /// without starting a server of that version.
    pub fn check_upgrade(&self, data: &Snapshot, to: &str) -> Precheck {
        let for_each_gib = |secs| self.used.bytes() * secs / ByteSize::gib(1).bytes();
        let downtime = match self.kind.way(&self.version, to) {
            Way::Restart => RESTART_SECS,
            Way::Rebuild => PAUSE_SECS + for_each_gib(REBUILD_SECS_PER_GIB),
            Way::Copy => PAUSE_SECS + for_each_gib(COPY_SECS_PER_GIB),
        };
        Precheck {
            to: to.to_owned(),
            at: data.now,
            problems: self.upgrade_problems(data, to),
            downtime_secs: u32::try_from(downtime).unwrap_or(u32::MAX),
        }
    }

    /// Whether an empty server of version `to` may be started beside it, to
    /// see the rest of what an upgrade would run into.
    pub fn may_check_upgrade(&self, data: &Snapshot) -> Result<(), Refusal> {
        self.idle()?;
        self.reachable(data)
    }

    /// The work of upgrading it to `to`, if that may begin.
    pub fn may_upgrade(&self, data: &Snapshot, to: &str) -> Result<Work, Refusal> {
        self.idle()?;
        self.reachable(data)?;
        if let Some(problem) = self.upgrade_problems(data, to).first() {
            return Refusal::err(Why::Refused, format!("{problem} Nothing was changed."));
        }
        self.may_restart()?;
        let way = self.kind.way(&self.version, to);
        if way.pauses() {
            self.may_pause_apps(data, "upgrading")?;
        }
        if way == Way::Copy && self.old_password_until.is_some() {
            return Refusal::err(
                Why::Conflict,
                format!(
                    "The password that {} had before still works for some minutes, and would stop at once with this upgrade. Wait until it has stopped.",
                    self.name
                ),
            );
        }
        Ok(Work::Upgrading {
            to: to.to_owned(),
            way,
            paused: Vec::new(),
        })
    }

    /// The memory of the server that runs beside it during an upgrade, or a
    /// look at one.
    pub fn memory_beside(&self) -> ByteSize {
        match self.work() {
            Some(Work::Upgrading { way, .. }) => self.memory_to_upgrade(*way),
            Some(Work::CheckingUpgrade { .. }) => self.kind.trial_memory().min(self.memory),
            _ => ByteSize(0),
        }
    }

    /// The same for an upgrade by `way`. A server that is only tried stays
    /// empty; one that takes over what this one holds needs as much as it.
    fn memory_to_upgrade(&self, way: Way) -> ByteSize {
        match way {
            Way::Copy => self.memory,
            Way::Restart | Way::Rebuild => self.kind.trial_memory().min(self.memory),
        }
    }

    fn upgrade_problems(&self, data: &Snapshot, to: &str) -> Vec<String> {
        let newer = self.kind.newer_than(&self.version);
        if !newer.contains(&to) {
            let mut problem = format!(
                "{to} is not a newer version of {} that Havn offers.",
                self.kind.label()
            );
            if !newer.is_empty() {
                let newer = newer.join(", ");
                problem.push_str(&format!(" Newer than {} are: {newer}.", self.version));
            }
            return vec![problem];
        }
        let mut problems = Vec::new();
        if data.databases.target.is_none() {
            problems.push(NO_WAY_BACK.to_owned());
        }
        if let Some(node) = data.node(&self.node) {
            problems.extend(self.no_room_to_upgrade(data, node, to));
        }
        problems
    }

    /// What there is not enough of for an upgrade to `to`, on `node`, which it
    /// is on, and on the server Havn runs on.
    fn no_room_to_upgrade(&self, data: &Snapshot, node: &Node, to: &str) -> Vec<String> {
        let name = &self.name;
        let way = self.kind.way(&self.version, to);
        let needs = |node: &Node, free: ByteSize, wanted: ByteSize, what: &str, why: String| {
            (free < wanted).then(|| {
                let (free, wanted) = (format::bytes(free), format::bytes(wanted));
                format!(
                    "{} has {free} of {what} free, and this upgrade needs {wanted}: {why}",
                    node.name
                )
            })
        };
        let disks = self.disk_to_upgrade(data, node, way).into_iter();
        let disks = disks.filter_map(|(node, wanted, why)| {
            let free = node.free_disk()?;
            needs(node, free, wanted, "disk", why)
        });
        let free = ByteSize(data.cluster.free_memory(node, &data.databases));
        let why = match way {
            Way::Copy => format!("{to} runs beside {name} until it takes its place."),
            Way::Restart | Way::Rebuild => {
                format!("an empty {to} is started beside {name} first.")
            }
        };
        let memory = needs(node, free, self.memory_to_upgrade(way), "memory", why);
        disks.chain(memory).collect()
    }

    /// How much disk an upgrade in this `way` takes on which server, and what
    /// for. It is on `node`. If Havn runs on another one, the backup is kept
    /// there, and what the new server takes over goes by way of it.
    fn disk_to_upgrade<'a>(
        &self,
        data: &'a Snapshot,
        node: &'a Node,
        way: Way,
    ) -> Vec<(&'a Node, ByteSize, String)> {
        let name = &self.name;
        let times = |times: u64| ByteSize(self.used.bytes() * times);
        let and_free = |size: ByteSize| ByteSize(size.bytes() + FREE_FOR_HAVN.bytes());
        let stays_free = format!(
            "{} that stays free for Havn itself",
            format::bytes(FREE_FOR_HAVN)
        );
        let mut others = data.cluster.nodes.iter();
        let havns = others.find(|other| other.control_plane && other.name != node.name);
        match (way, havns) {
            (Way::Restart, _) => Vec::new(),
            (Way::Rebuild, None) => {
                let why = "a backup, and the indexes that are built again.";
                vec![(node, times(1), why.to_owned())]
            }
            (Way::Rebuild, Some(havns)) => {
                let why = "a backup on its way, and the indexes that are built again.";
                let kept = format!("a backup, and {stays_free}.");
                vec![
                    (node, times(1), why.to_owned()),
                    (havns, and_free(times(1)), kept),
                ]
            }
            (Way::Copy, None) => {
                let why = format!(
                    "a backup, a copy on its way and the new files, each of which may take what {name} holds. The files it has stay too."
                );
                vec![(node, times(3), why)]
            }
            (Way::Copy, Some(havns)) => {
                let why = format!(
                    "a copy on its way and the new files, each of which may take what {name} holds. The files it has stay too."
                );
                let kept = format!(
                    "a backup and a copy on its way, each of which may take what {name} holds, and {stays_free}."
                );
                vec![(node, times(2), why), (havns, and_free(times(2)), kept)]
            }
        }
    }

    /// Which extensions a server of version `to` does not have, as a reason
    /// that follows a colon. `used`: those that are installed, each with the
    /// database inside that has it. `there`: the names of those it has.
    pub fn extensions_missing(
        &self,
        to: &str,
        used: &[(&str, &str)],
        there: &[&str],
    ) -> Option<String> {
        let missing = used.iter().filter(|(name, _)| !there.contains(name));
        let missing: Vec<String> = missing
            .map(|&(name, within)| {
                if within == self.user {
                    name.to_owned()
                } else {
                    format!("{name} (in its database {within})")
                }
            })
            .collect();
        (!missing.is_empty()).then(|| {
            format!(
                "the image of {} {to} does not have {}, which {} uses",
                self.kind.label(),
                missing.join(" and "),
                self.name
            )
        })
    }

    /// What a precheck says when it found `reason` with a server of version
    /// `to`.
    pub fn cannot_upgrade(&self, to: &str, reason: &str) -> String {
        format!(
            "It cannot be upgraded to {} {to}: {reason}.",
            self.kind.label()
        )
    }

    /// What is said of an upgrade to `to` that `why` ended before it touched
    /// the database.
    pub fn upgrade_not_begun(&self, to: &str, why: &str) -> String {
        format!("The upgrade to {to} did not begin: {why}. Nothing was changed.")
    }

    /// What is said of one that was taken back.
    pub fn upgrade_undone(&self, to: &str, why: &str) -> String {
        format!(
            "The upgrade to {to} broke off: {why}. {} runs {} again, on the files it had, so nothing was changed.",
            self.name, self.version
        )
    }

    /// It runs `to` from now on. Returns what it ran before, which is what
    /// the backups there are were taken on.
    pub fn now_runs(&mut self, to: &str) -> String {
        let from = std::mem::replace(&mut self.version, to.to_owned());
        self.precheck = None;
        for backup in &mut self.backups {
            backup.version.get_or_insert_with(|| from.clone());
        }
        from
    }

    /// It runs `to` from now on, after `down_secs` in which it did not
    /// answer. Returns what is said of it.
    pub fn upgraded(&mut self, to: &str, down_secs: u64) -> String {
        let from = self.now_runs(to);
        let before = |backup: &&Backup| backup.kind == BackupKind::BeforeUpgrade;
        let backup = self.backups.iter().find(before).map_or(0, |b| b.id);
        format!(
            "{} runs {} {to} now. It did not answer for about {}. To go back, restore backup {backup}, taken just before, into a copy: that runs {from} again. What was written since is not in it.",
            self.name,
            self.kind.label(),
            span(down_secs)
        )
    }

    /// What is said of an upgrade to `to` that `why` ended, while the version
    /// it ran before does not start again, for this `reason`.
    pub fn upgrade_stuck(&self, to: &str, why: &str, reason: &str, backup: u32) -> String {
        format!(
            "The upgrade to {to} broke off: {why}. {} could not be started on {} again: {reason}. Havn keeps trying, and the linked apps wait for that. If it does not help, restore backup {backup}, taken just before, into a copy.",
            self.name, self.version
        )
    }

    /// What is said of its files from before an upgrade, which stay in
    /// `volume` until `until` at the latest.
    pub fn old_files_kept(&self, volume: &str, until: &str) -> String {
        let end = if self.nightly {
            format!("until the next nightly backup has worked, or until {until} if none does")
        } else {
            format!("until {until}")
        };
        format!("Its files from before are kept in the volume {volume} {end}.")
    }
}

// ---- the console ----

/// What was typed in the console, without the semicolon at its end.
pub fn statement(sql: &str) -> &str {
    sql.trim().trim_end_matches(';').trim()
}

impl Database {
    /// Why `sql` is not even sent to it, if it is not. `write`: the session
    /// may change data.
    pub fn query_problem(&self, sql: &str, write: bool) -> Option<String> {
        if !self.kind.speaks_sql() {
            return Some(format!("{} is not a SQL database.", self.kind.label()));
        }
        if let Some(
            work @ (Work::Creating { .. }
            | Work::Resizing { .. }
            | Work::Upgrading { .. }
            | Work::RestoringOver { .. }
            | Work::RestoringFrom { .. }),
        ) = self.work()
        {
            return Some(format!(
                "{} does not answer while it is {}.",
                self.name,
                work.label()
            ));
        }
        if statement(sql).is_empty() {
            return Some("There is nothing to run.".to_owned());
        }
        if write {
            None
        } else {
            reading_problem(self.kind, sql)
        }
    }
}

/// What a PostgreSQL statement that only reads starts with.
const READING: [&str; 6] = ["SELECT", "WITH", "TABLE", "VALUES", "SHOW", "EXPLAIN"];

/// The first word of a PostgreSQL statement, after comments and brackets,
/// in capitals. Empty when that is not clear, as with a comment inside a
/// comment.
fn first_word(statement: &str) -> String {
    let mut rest = statement;
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == '(');
        let after = if let Some(comment) = rest.strip_prefix("--") {
            comment.split_once(['\n', '\r'])
        } else if let Some(comment) = rest.strip_prefix("/*") {
            comment
                .split_once("*/")
                .filter(|(inside, _)| !inside.contains("/*"))
        } else {
            break;
        };
        let Some((_, after)) = after else {
            return String::new();
        };
        rest = after;
    }
    let word = rest.split(|c: char| !c.is_ascii_alphabetic()).next();
    word.unwrap_or_default().to_ascii_uppercase()
}

/// Why a console session that only reads does not run `sql`, if it does
/// not. The database refuses to change its tables by itself; this refuses
/// what could get round that: a second statement, commands to its client
/// program, which can start other programs (`psql` takes those at the
/// beginning only, `mysql` in more places), and in PostgreSQL the likes of
/// `COPY` and `DO`, which can do that inside a transaction that only reads.
fn reading_problem(kind: Kind, sql: &str) -> Option<String> {
    let statement = statement(sql);
    if statement.contains(';') {
        return Some("This session only reads, and takes one statement at a time with no semicolon inside it. Switch on writing to run this.".to_owned());
    }
    let for_the_client = if kind == Kind::MySql {
        (statement.contains('\\')
            || statement.starts_with(['-', '#', '/'])
            || statement.to_lowercase().contains("delimiter"))
        .then_some("a backslash, a comment in front or the word DELIMITER")
    } else {
        statement
            .starts_with('\\')
            .then_some("a backslash in front")
    };
    if let Some(what) = for_the_client {
        return Some(format!(
            "This session only reads, and {what} can be a command to the {} client. Leave it out, or switch on writing to run this.",
            kind.label()
        ));
    }
    let word = first_word(statement);
    (kind == Kind::Postgres && !READING.contains(&word.as_str())).then(|| {
        let what = if word.is_empty() { "this" } else { &word };
        format!("This session only reads. Switch on writing to run {what}.")
    })
}

#[cfg(test)]
mod tests {
    use super::super::Operation;
    use super::*;
    use crate::data::cluster::{History, NodeState, Os};
    use crate::data::config::Volume;

    #[test]
    fn a_reading_session_takes_one_statement_and_no_command_for_the_client() {
        for (kind, sql) in [
            (Kind::Postgres, "select 1;"),
            (Kind::Postgres, "select '\\d' from notes"),
            (Kind::Postgres, "-- all of them\nselect * from orders"),
            (Kind::Postgres, "/* two */ (select 1) union (select 2)"),
            (Kind::Postgres, "With o as (select 1) table o"),
            (Kind::MySql, "select id - 1 from orders;"),
        ] {
            assert_eq!(reading_problem(kind, sql), None, "{sql}");
        }
        for (kind, sql) in [
            (
                Kind::Postgres,
                "set transaction read write; drop table orders",
            ),
            (Kind::Postgres, "\\! id"),
            (Kind::Postgres, "copy (select 1) to program 'id'"),
            (Kind::Postgres, "/**/ -- x\n copy orders to '/tmp/x'"),
            (Kind::Postgres, "do E'begin perform 1\\x3b end'"),
            (Kind::Postgres, "delete from orders"),
            (Kind::Postgres, "alter system set archive_command = 'id'"),
            (Kind::Postgres, "/* no end select 1"),
            (Kind::Postgres, "/* /* */ select */ copy orders to '/tmp/x'"),
            (Kind::Postgres, "-- x\rcopy orders to '/tmp/x'\nselect 1"),
            (Kind::MySql, "select 1; drop table orders"),
            (Kind::MySql, "select 1 \\! id"),
            (Kind::MySql, "-- a comment\nsystem id"),
            (Kind::MySql, "select 1 Delimiter x\nsystem id"),
        ] {
            assert!(reading_problem(kind, sql).is_some(), "{sql}");
        }
    }

    #[test]
    fn an_app_has_one_database_per_variable_and_is_not_started_under_a_restore() {
        let linked = |name: &str, kind: Kind, app: &str| Database {
            apps: vec![app.to_owned()],
            ..Database::new(
                name,
                kind,
                "1",
                "tor-1",
                ByteSize::gib(1),
                ByteSize::gib(10),
                Timestamp::from_millis(0),
            )
        };
        let mut all = Snapshot::empty(Timestamp::from_millis(0));
        all.databases.list = vec![
            linked("pg-shop", Kind::Postgres, "shop"),
            linked("db-shop", Kind::MySql, "blog"),
            linked("redis-shop", Kind::Redis, "blog"),
        ];
        let refused = all.databases.list[1].may_link(&all, "shop").unwrap_err();
        assert_eq!(
            refused.message,
            "shop already gets its DATABASE_URL from pg-shop. Unlink pg-shop first."
        );
        assert!(all.databases.list[2].may_link(&all, "shop").is_ok());
        let data = &mut all.databases;

        // An earlier Havn let an app have both. While one is restored over,
        // the end of a restore of the other does not start the app.
        data.list[1].apps.push("shop".to_owned());
        assert!(!data.leave_to_another("pg-shop", "shop"));
        data.list[1].operation = Some(Operation {
            work: Work::RestoringOver {
                to: Timestamp::from_millis(0),
                paused: vec!["blog".to_owned()],
            },
            started: Timestamp::from_millis(0),
            step: 0,
            trouble: None,
        });
        assert!(!data.leave_to_another("db-shop", "shop"));
        assert!(!data.leave_to_another("pg-shop", "docs"));
        assert!(data.leave_to_another("pg-shop", "shop"));
        let Some(Operation { work, .. }) = &data.list[1].operation else {
            panic!("the restore goes on");
        };
        assert!(matches!(work, Work::RestoringOver { paused, .. } if paused == &["blog", "shop"]));
    }

    fn postgres(version: &str) -> Database {
        Database::new(
            "pg-booking",
            Kind::Postgres,
            version,
            "tor-1",
            ByteSize::gib(1),
            ByteSize::gib(10),
            Timestamp::from_millis(0),
        )
    }

    #[test]
    fn a_version_that_is_no_longer_offered_goes_to_every_newer_one() {
        for (kind, from, newer) in [
            (Kind::Postgres, "17.2", vec!["18.7", "17.12"]),
            (Kind::Postgres, "18.7", vec![]),
            (Kind::MySql, "8.0", vec!["9.7.4", "8.4.13"]),
            (Kind::MySql, "8.4", vec!["9.7.4", "8.4.13"]),
            (Kind::Redis, "7.4", vec!["8.12.2", "7.4.12"]),
            (Kind::Redis, "7.4.12", vec!["8.12.2"]),
        ] {
            assert_eq!(kind.newer_than(from), newer, "{kind:?} {from}");
        }
    }

    #[test]
    fn the_files_stay_within_a_series_only() {
        for (kind, from, to, way) in [
            (Kind::Postgres, "17.2", "17.12", Way::Rebuild),
            (Kind::Postgres, "17.12", "18.7", Way::Copy),
            (Kind::MySql, "8.4", "8.4.13", Way::Restart),
            (Kind::MySql, "8.0", "8.4.13", Way::Copy),
            (Kind::MySql, "8.4", "9.7.4", Way::Copy),
            (Kind::Redis, "7.4", "7.4.12", Way::Restart),
            (Kind::Redis, "7.2", "7.4.12", Way::Copy),
            (Kind::Redis, "7.4", "8.12.2", Way::Copy),
        ] {
            assert_eq!(kind.way(from, to), way, "{kind:?} {from} to {to}");
        }
    }

    #[test]
    fn an_extension_stands_in_the_way_where_the_new_image_does_not_have_it() {
        let there = ["pgcrypto", "pg_trgm"];
        let database = postgres("15.10");
        let own = database.user.as_str();
        let fine = [("pgcrypto", own), ("pg_trgm", "reports")];
        assert_eq!(database.extensions_missing("18.7", &fine, &there), None);
        let missing = [("pgcrypto", own), ("timescaledb", own), ("postgis", "maps")];
        assert_eq!(
            database
                .extensions_missing("18.7", &missing, &there)
                .unwrap(),
            "the image of PostgreSQL 18.7 does not have timescaledb and postgis (in its database maps), which pg-booking uses"
        );
    }

    /// A server with 16 GiB of memory, of which `memory` is free, and `disk`
    /// left on its disk, with `database` on it.
    fn server_of(database: &Database, memory: ByteSize, disk: ByteSize) -> Snapshot {
        let mut data = Snapshot::empty(Timestamp::from_millis(0));
        data.databases.target = Some("backups".to_owned());
        data.databases.list.push(database.clone());
        let all = ByteSize::gib(16);
        let taken = memory.bytes() + database.memory.bytes();
        data.cluster.nodes.push(Node {
            name: database.node.clone(),
            os: Os::Linux {
                distro: "Debian 13".to_owned(),
                kernel: "6.12".to_owned(),
            },
            control_plane: true,
            agent_version: String::new(),
            state: NodeState::Ready,
            cores: 4,
            memory: all,
            disk: ByteSize::gib(100),
            disk_used: ByteSize(ByteSize::gib(100).bytes() - disk.bytes()),
            cpu: History::default(),
            host_memory: ByteSize(all.bytes() - taken),
            labels: Vec::new(),
            builds: true,
        });
        data
    }

    #[test]
    fn an_upgrade_needs_room_for_all_it_makes() {
        let used = ByteSize::gib(10);
        let database = Database {
            used,
            ..postgres("17.2")
        };
        let problems = |to: &str, memory, disk| {
            let data = server_of(&database, memory, disk);
            database.check_upgrade(&data, to).problems
        };
        let gib = ByteSize::gib;
        // A backup, a copy on its way and the new files, and a second server
        // that holds as much as this one.
        assert!(problems("18.7", gib(1), gib(30)).is_empty());
        assert_eq!(
            problems("18.7", ByteSize::mib(512), gib(29)),
            [
                "tor-1 has 29 GiB of disk free, and this upgrade needs 30 GiB: a backup, a copy on its way and the new files, each of which may take what pg-booking holds. The files it has stay too.",
                "tor-1 has 512 MiB of memory free, and this upgrade needs 1 GiB: 18.7 runs beside pg-booking until it takes its place."
            ]
        );
        // On the same files the second server stays empty.
        assert!(problems("17.12", ByteSize::mib(256), gib(10)).is_empty());
        let short = problems("17.12", ByteSize::mib(255), gib(9));
        assert!(short[0].contains("needs 10 GiB: a backup, and the indexes"));
        assert!(short[1].contains("an empty 17.12 is started beside pg-booking first"));
    }

    #[test]
    fn an_upgrade_on_another_server_needs_room_on_havns_own_too() {
        let gib = ByteSize::gib;
        let database = Database {
            used: gib(10),
            ..postgres("17.2")
        };
        let problems = |to: &str, there: ByteSize, own: ByteSize| {
            let mut data = server_of(&database, gib(4), there);
            data.cluster.nodes[0].control_plane = false;
            data.cluster.nodes.push(Node {
                name: "havn-1".to_owned(),
                control_plane: true,
                disk_used: ByteSize(gib(100).bytes() - own.bytes()),
                ..data.cluster.nodes[0].clone()
            });
            database.check_upgrade(&data, to).problems
        };
        // The backup is only on its way there, and stays on Havn's own.
        assert!(problems("18.7", gib(20), gib(21)).is_empty());
        assert_eq!(
            problems("18.7", gib(19), gib(20)),
            [
                "tor-1 has 19 GiB of disk free, and this upgrade needs 20 GiB: a copy on its way and the new files, each of which may take what pg-booking holds. The files it has stay too.",
                "havn-1 has 20 GiB of disk free, and this upgrade needs 21 GiB: a backup and a copy on its way, each of which may take what pg-booking holds, and 1 GiB that stays free for Havn itself."
            ]
        );
        assert!(problems("17.12", gib(10), gib(11)).is_empty());
        let short = problems("17.12", gib(9), gib(10));
        assert!(short[0].starts_with("tor-1 has 9 GiB"), "{short:?}");
        assert!(short[1].starts_with("havn-1 has 10 GiB"), "{short:?}");
    }

    #[test]
    fn the_guess_of_the_downtime_grows_where_the_data_is_worked_through() {
        let secs = |version: &str, to: &str, kind: Kind| {
            let database = Database {
                kind,
                used: ByteSize::gib(50),
                ..postgres(version)
            };
            let data = Snapshot::empty(Timestamp::from_millis(0));
            database.check_upgrade(&data, to).downtime_secs
        };
        assert_eq!(secs("8.4", "8.4.13", Kind::MySql), 20);
        assert_eq!(secs("17.2", "17.12", Kind::Postgres), 60 + 50 * 60);
        assert_eq!(secs("17.2", "18.7", Kind::Postgres), 60 + 50 * 120);
    }

    #[test]
    fn the_server_beside_a_database_has_its_memory_promised() {
        let mut data = Data {
            list: vec![postgres("17.2")],
            ..Data::default()
        };
        let own = ByteSize::gib(1).bytes();
        assert_eq!(data.promised_on("tor-1"), own);
        let mut during = |work| {
            data.list[0].operation = Some(Operation {
                work,
                started: Timestamp::from_millis(0),
                step: 0,
                trouble: None,
            });
            data.promised_on("tor-1") - own
        };
        let upgrading = |way| Work::Upgrading {
            to: "18.7".to_owned(),
            way,
            paused: Vec::new(),
        };
        let trial = ByteSize::mib(256).bytes();
        let to = "18.7".to_owned();
        assert_eq!(during(Work::CheckingUpgrade { to }), trial);
        assert_eq!(during(upgrading(Way::Rebuild)), trial);
        assert_eq!(during(upgrading(Way::Copy)), own);
        assert_eq!(during(Work::BackingUp), 0);
    }

    #[test]
    fn a_copy_runs_the_version_its_backup_was_taken_on() {
        let backup = |id: u32| Backup {
            id,
            at: Timestamp::from_millis(0),
            kind: BackupKind::BeforeUpgrade,
            size: ByteSize(0),
            state: BackupState::Done,
            tested: None,
            copied: None,
            version: None,
        };
        let mut database = postgres("16.6");
        database.backups.push(backup(1));
        assert!(database.upgraded("17.12", 5).contains("restore backup 1,"));
        database.backups.insert(0, backup(2));
        database.upgraded("18.7", 5);
        database.backups.insert(0, backup(3));
        let versions = database.backups.iter().map(|b| database.version_of(b));
        assert_eq!(versions.collect::<Vec<_>>(), ["18.7", "17.12", "16.6"]);
    }

    #[test]
    fn an_app_is_not_linked_to_a_database_it_could_not_run_beside() {
        let on = |name: &str, kind: Kind, node: &str| {
            let (memory, disk) = (ByteSize::gib(1), ByteSize::gib(10));
            Database::new(
                name,
                kind,
                "1",
                node,
                memory,
                disk,
                Timestamp::from_millis(0),
            )
        };
        let mut all = Snapshot::empty(Timestamp::from_millis(0));
        let mut pg = on("pg-shop", Kind::Postgres, "one");
        pg.apps.push("shop".to_owned());
        let away = on("pg-new", Kind::Postgres, "two");
        let redis = on("redis-shop", Kind::Redis, "two");
        all.databases.list = vec![pg];
        assert_eq!(
            redis.may_link(&all, "shop").unwrap_err().message,
            format!("shop uses pg-shop, which is on one, and redis-shop is on two. {ONLY_BESIDE}")
        );
        // Pointed at another one in its place, it moves there with it.
        assert!(away.may_point(&all, "shop").is_ok());
        // Unless something else of it stays behind.
        all.config.of_mut("shop").volumes.push(Volume {
            name: "shop-data".to_owned(),
            process: "web".to_owned(),
            mount: "/data".to_owned(),
            size: ByteSize::gib(1),
            used: None,
            node: "one".to_owned(),
            made: true,
            lost: false,
        });
        assert_eq!(
            away.may_point(&all, "shop").unwrap_err().message,
            format!(
                "shop has the volume shop-data, which is on one, and pg-new is on two. {ONLY_BESIDE}"
            )
        );
    }
}

//! Managed databases and their backups.

use havn_types::{ByteSize, Timestamp};
use serde::{Deserialize, Serialize};

use super::config::Variable;
use super::target::{Account, Login, Site};
use super::{Describe, Described, Outcome, Receipt, Refusal, Snapshot, Why, storage, system};
use crate::clock::{Clock, Zone, span};
use crate::format;

mod rules;

pub(in crate::data) use rules::days;
pub use rules::{
    NIGHTLY_AT_SECS, NO_WAY_BACK, NOWHERE_TO_BACK_UP, ONLY_BESIDE, backup_night, expired_backups,
    finished_backup, last_failed, missing, name_problem, new_database, no_room, node_problem,
    statement,
};

/// Rows a query shows at most. The rest is counted, not sent.
pub const ROW_LIMIT: usize = 100;
/// Characters of one value in an answer that are shown at most.
pub const CELL_LIMIT: usize = 2_000;
/// Days a nightly backup, and the changes after it, are kept.
pub const KEEP_DAYS: u64 = 14;
/// Days the files from before an upgrade are kept at most.
pub const OLD_FILES_DAYS: u64 = 7;
/// Days the backups of a deleted database are kept.
pub const KEPT_AFTER_DELETE_DAYS: u64 = 30;
/// Seconds the old password keeps working after a rotation.
pub const OLD_PASSWORD_SECS: u64 = 600;
/// Seconds a revealed password stays in what the server sends.
pub const REVEAL_SECS: u64 = 30;
/// What stays free on the disk of the server Havn runs on when files of a
/// database on another one come there: Havn keeps its own state on it.
pub const FREE_FOR_HAVN: ByteSize = ByteSize::gib(1);
/// What an app can be told of its database.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Part {
    /// The name and the port, with a colon between them.
    Address,
    Host,
    Port,
    User,
    Password,
    /// What the database is called on its server.
    Name,
}

/// What a database may be given, in MiB of memory and GiB of disk.
pub const MEMORY_MIB: std::ops::RangeInclusive<u64> = 256..=65_536;
pub const DISK_GIB: std::ops::RangeInclusive<u64> = 1..=2_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Kind {
    Postgres,
    MySql,
    Redis,
}

impl Kind {
    pub const ALL: [Kind; 3] = [Self::Postgres, Self::MySql, Self::Redis];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Postgres => "PostgreSQL",
            Self::MySql => "MySQL",
            Self::Redis => "Redis",
        }
    }

    /// The name in addresses and commands.
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Postgres => "postgres",
            Self::MySql => "mysql",
            Self::Redis => "redis",
        }
    }

    pub fn from_slug(slug: &str) -> Option<Kind> {
        Self::ALL.into_iter().find(|kind| kind.slug() == slug)
    }

    /// The versions Havn offers, newest first.
    pub const fn versions(self) -> &'static [&'static str] {
        match self {
            Self::Postgres => &["18.7", "17.12", "16.16", "15.20"],
            Self::MySql => &["9.7.4", "8.4.13"],
            Self::Redis => &["8.12.2", "7.4.12"],
        }
    }

    /// The offered versions that are newer than `current`, newest first.
    pub fn newer_than(self, current: &str) -> Vec<&'static str> {
        self.versions()
            .iter()
            .copied()
            .filter(|offered| version_number(offered) > version_number(current))
            .collect()
    }

    /// How one of version `from` is upgraded to `to`. The files stay where
    /// the old version can use what the new one makes of them, or there would
    /// be no way back: Redis 7.2 cannot read a snapshot that 7.4 wrote.
    pub fn way(self, from: &str, to: &str) -> Way {
        let numbers = match self {
            Self::Postgres => 1,
            Self::MySql | Self::Redis => 2,
        };
        let series = |version| version_number(version).into_iter().take(numbers);
        match self {
            _ if series(from).ne(series(to)) => Way::Copy,
            Self::Postgres => Way::Rebuild,
            Self::MySql | Self::Redis => Way::Restart,
        }
    }

    /// The memory an empty server of it is tried with.
    const fn trial_memory(self) -> ByteSize {
        match self {
            Self::Postgres | Self::Redis => ByteSize::mib(256),
            Self::MySql => ByteSize::mib(768),
        }
    }

    pub const fn port(self) -> u16 {
        match self {
            Self::Postgres => 5432,
            Self::MySql => 3306,
            Self::Redis => 6379,
        }
    }

    /// Whether it can be restored to any moment, or only to a backup.
    pub const fn point_in_time(self) -> bool {
        !matches!(self, Self::Redis)
    }

    pub const fn speaks_sql(self) -> bool {
        !matches!(self, Self::Redis)
    }

    /// The variable a linked app gets the address in. Redis has one of its
    /// own, so an app can use a SQL database and a Redis at once.
    pub const fn variable(self) -> &'static str {
        match self {
            Self::Postgres | Self::MySql => "DATABASE_URL",
            Self::Redis => "REDIS_URL",
        }
    }

    /// Whether the password before a change keeps working for
    /// [`OLD_PASSWORD_SECS`]. PostgreSQL has one password per user.
    pub const fn keeps_old_password(self) -> bool {
        !matches!(self, Self::Postgres)
    }
}

/// The numbers of a version, to compare it by: 8.4 comes before 8.4.13.
fn version_number(version: &str) -> Vec<u32> {
    let parts = version.split('.');
    parts.map(|part| part.parse().unwrap_or(0)).collect()
}

/// How a database gets to another version. The versions say it, and no person.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Way {
    /// The new version starts on the files there are. The apps run on, and
    /// get errors for that moment.
    Restart,
    /// It does too, and builds the indexes again before an app can reach it:
    /// its image may sort text in another way than the one before.
    Rebuild,
    /// It cannot use the files: what the database holds is copied into new
    /// ones, while nothing writes to it.
    Copy,
}

impl Way {
    /// Whether the linked apps are paused meanwhile.
    pub const fn pauses(self) -> bool {
        !matches!(self, Self::Restart)
    }
}

/// Something that takes a while and that a database does one of at a time.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Work {
    Creating {
        /// The app to link once it is up.
        link: Option<String>,
        /// Whether a first backup can be taken: there is somewhere to put it.
        backup: bool,
    },
    Rotating,
    /// Its container is made again, with this much memory.
    Resizing {
        from: ByteSize,
        to: ByteSize,
    },
    /// An empty server of version `to` is started beside it, to see what an
    /// upgrade would run into.
    CheckingUpgrade {
        to: String,
    },
    Upgrading {
        to: String,
        way: Way,
        /// The apps this upgrade paused, to let go again.
        paused: Vec<String>,
    },
    /// Its own data is being replaced by what it held at `to`.
    RestoringOver {
        to: Timestamp,
        /// The apps this restore paused, to let go again.
        paused: Vec<String>,
    },
    /// It is a new database being filled with what `from` held at `to`.
    RestoringFrom {
        from: String,
        to: Timestamp,
    },
    BackingUp,
    /// The newest backup is restored into a throwaway copy and checked.
    TestingRestore,
}

impl Work {
    /// What is going on, to finish the sentence "pg-shop is …".
    pub fn label(&self) -> String {
        match self {
            Work::Creating { .. } => "being created".to_owned(),
            Work::Rotating => "getting a new password".to_owned(),
            Work::Resizing { to, .. } => {
                format!("being restarted with {} of memory", format::bytes(*to))
            }
            Work::CheckingUpgrade { to } => format!("being checked for an upgrade to {to}"),
            Work::Upgrading { to, .. } => format!("being upgraded to {to}"),
            Work::RestoringOver { .. } => "being restored over its live data".to_owned(),
            Work::RestoringFrom { from, .. } => format!("being filled from the backups of {from}"),
            Work::BackingUp => "being backed up".to_owned(),
            Work::TestingRestore => "having a restore tested".to_owned(),
        }
    }

    /// The version an upgrade, or a look at one, is about.
    pub fn new_version(&self) -> Option<&str> {
        match self {
            Work::CheckingUpgrade { to } | Work::Upgrading { to, .. } => Some(to),
            _ => None,
        }
    }

    /// The apps it paused, if it is work that pauses the linked apps: none
    /// of them is started before it ends.
    pub fn paused(&self) -> Option<&Vec<String>> {
        match self {
            Work::RestoringOver { paused, .. } => Some(paused),
            Work::Upgrading { way, paused, .. } if way.pauses() => Some(paused),
            _ => None,
        }
    }

    pub fn paused_mut(&mut self) -> Option<&mut Vec<String>> {
        match self {
            Work::RestoringOver { paused, .. } => Some(paused),
            Work::Upgrading { way, paused, .. } if way.pauses() => Some(paused),
            _ => None,
        }
    }

    /// The steps, in order. An operation's `step` is an index into these.
    pub fn steps(&self) -> Vec<String> {
        let own = |steps: &[&str]| {
            steps
                .iter()
                .map(|step| (*step).to_owned())
                .collect::<Vec<_>>()
        };
        match self {
            Work::Creating { link, backup } => {
                let mut steps = own(&[
                    "Reserve the disk",
                    "Start the server",
                    "Create the database and its user",
                ]);
                steps.push(if *backup {
                    "Take the first backup".to_owned()
                } else {
                    "Skip the first backup".to_owned()
                });
                if let Some(app) = link {
                    steps.push(format!("Give {app} its address and restart it"));
                }
                steps
            }
            Work::Rotating => own(&["Set the new password", "Restart the linked apps"]),
            Work::Resizing { to, .. } => vec![
                format!(
                    "Make its container again with {} of memory",
                    format::bytes(*to)
                ),
                "Check that it answers".to_owned(),
            ],
            Work::CheckingUpgrade { to } => vec![
                format!("Start an empty {to} beside it"),
                "Compare the extensions, if there are any".to_owned(),
            ],
            // The image is fetched and has shown that it runs here before
            // anything is stopped.
            Work::Upgrading {
                to,
                way: Way::Restart,
                ..
            } => vec![
                format!("Start an empty {to} beside it, to see that it runs here"),
                "Take a backup to go back to".to_owned(),
                format!("Stop it, and start {to} on its files"),
                "Check that it answers".to_owned(),
            ],
            Work::Upgrading {
                to,
                way: Way::Rebuild,
                ..
            } => vec![
                format!("Start an empty {to} beside it, to see that it runs here"),
                "Take a backup to go back to".to_owned(),
                "Pause the linked apps".to_owned(),
                format!("Start {to} on its files, and build its indexes again if they need it"),
                "Check that it answers, and start the apps again".to_owned(),
            ],
            Work::Upgrading {
                to, way: Way::Copy, ..
            } => vec![
                format!("Start an empty {to} beside it"),
                "Take a backup to go back to".to_owned(),
                "Pause the linked apps".to_owned(),
                "Write out everything it holds".to_owned(),
                format!("Load that into {to}"),
                format!("Check that {to} holds as much"),
                format!("Let {to} take its place, and start the apps again"),
            ],
            // What may take long, or not work at all, comes before the apps
            // are stopped.
            Work::RestoringOver { .. } => own(&[
                "Fetch the backup the moment starts from",
                "Pause the linked apps",
                "Take a safety backup of what is there now",
                "Replay the changes up to the moment",
                "Start the database and the apps again",
            ]),
            Work::RestoringFrom { .. } => own(&[
                "Reserve the disk",
                "Fetch the backup the moment starts from",
                "Replay the changes up to the moment",
                "Start the copy",
            ]),
            Work::BackingUp => own(&["Take the backup"]),
            Work::TestingRestore => own(&[
                "Fetch the newest backup",
                "Restore it into a throwaway copy",
                "Check the restored copy with a query",
            ]),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Operation {
    pub work: Work,
    pub started: Timestamp,
    /// Which of [`Work::steps`] is running.
    pub step: usize,
    /// What it cannot get past, and goes on trying.
    #[serde(default)]
    pub trouble: Option<String>,
}

/// How the last operation ended. Stays until dismissed or the next one.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Finished {
    pub at: Timestamp,
    pub ok: bool,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BackupKind {
    Nightly,
    Manual,
    BeforeUpgrade,
    /// Taken just before a restore over the live data.
    Safety,
    /// The Havn this one was restored from made it, after the backup it was
    /// restored from: all that is known of it is its file at the target.
    Found,
}

impl BackupKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Nightly => "Nightly",
            Self::Manual => "By hand",
            Self::BeforeUpgrade => "Before an upgrade",
            Self::Safety => "Safety, before a restore",
            Self::Found => "Found at the backup target",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BackupState {
    Done,
    Running,
    /// It was tried and did not work.
    Failed(String),
    /// It was due and never started.
    Missed(String),
}

impl BackupState {
    pub fn is_done(&self) -> bool {
        *self == BackupState::Done
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Backup {
    pub id: u32,
    pub at: Timestamp,
    pub kind: BackupKind,
    pub size: ByteSize,
    pub state: BackupState,
    /// Whether a restore of it was tried, and how that went.
    pub tested: Option<bool>,
    /// The place elsewhere it was copied to last.
    #[serde(default)]
    pub copied: Option<Site>,
    /// The version it was taken on, if the database was upgraded since.
    #[serde(default)]
    pub version: Option<String>,
}

/// The weekly proof that a backup can be restored.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RestoreTest {
    pub at: Timestamp,
    /// The backup that was restored.
    pub backup: u32,
    pub ok: bool,
    pub note: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Answer {
    Rows {
        columns: Vec<String>,
        /// At most [`ROW_LIMIT`] of them.
        rows: Vec<Vec<String>>,
        /// How many the query matched.
        total: u64,
    },
    Changed {
        rows: u64,
    },
    Error(String),
}

/// What the last query in the console came back with.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QueryResult {
    pub sql: String,
    pub at: Timestamp,
    pub by: String,
    pub millis: u32,
    pub answer: Answer,
}

/// What a look before an upgrade found.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Precheck {
    pub to: String,
    pub at: Timestamp,
    /// What stands in the way. Empty means nothing does.
    pub problems: Vec<String>,
    /// A guess.
    pub downtime_secs: u32,
}

impl Precheck {
    /// How long the database does not answer: "about 8 min".
    pub fn downtime(&self) -> String {
        format!("about {}", span(u64::from(self.downtime_secs)))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Database {
    pub name: String,
    pub kind: Kind,
    pub version: String,
    /// The server its disk is on. A database cannot move by itself.
    pub node: String,
    /// Its server was taken out, and the one that joined under that name has
    /// none of its data. What is left of it is its backups.
    #[serde(default)]
    pub lost: bool,
    pub memory: ByteSize,
    /// What its container held of that when it was last measured.
    #[serde(default)]
    pub memory_used: ByteSize,
    /// The size it is warned at. Nothing on a server stops it there.
    pub disk: ByteSize,
    pub used: ByteSize,
    /// The apps that get its address, as [`Kind::variable`].
    pub apps: Vec<String>,
    pub created: Timestamp,
    pub user: String,
    /// Only present for a short while after it was asked for.
    pub password: Option<String>,
    /// After a rotation, how long the password before it still works.
    pub old_password_until: Option<Timestamp>,
    /// Where connections come from that are not Havn's apps, if any do.
    pub outside_use: Option<String>,
    pub extensions: Vec<String>,
    /// Whether nightly backups are wanted.
    pub nightly: bool,
    pub operation: Option<Operation>,
    pub finished: Option<Finished>,
    /// Newest first.
    pub backups: Vec<Backup>,
    pub restore_test: Option<RestoreTest>,
    /// Set on a copy made by a restore: the database and the moment.
    pub restored_from: Option<(String, Timestamp)>,
    pub precheck: Option<Precheck>,
    /// The answer to the viewer's own last query, and nobody else's.
    pub console: Option<QueryResult>,
}

impl Database {
    /// One that was just asked for: nothing in it, nothing uses it, and it
    /// is backed up every night.
    pub fn new(
        name: &str,
        kind: Kind,
        version: &str,
        node: &str,
        memory: ByteSize,
        disk: ByteSize,
        created: Timestamp,
    ) -> Self {
        Self {
            name: name.to_owned(),
            kind,
            version: version.to_owned(),
            node: node.to_owned(),
            lost: false,
            memory,
            memory_used: ByteSize(0),
            disk,
            used: ByteSize(0),
            apps: Vec::new(),
            created,
            user: user_of(name),
            password: None,
            old_password_until: None,
            outside_use: None,
            extensions: Vec::new(),
            nightly: true,
            operation: None,
            finished: None,
            backups: Vec::new(),
            restore_test: None,
            restored_from: None,
            precheck: None,
            console: None,
        }
    }

    /// What it is doing, if anything.
    pub fn work(&self) -> Option<&Work> {
        self.operation.as_ref().map(|operation| &operation.work)
    }

    /// What it cannot get past, if anything.
    pub fn trouble(&self) -> Option<&str> {
        self.operation.as_ref()?.trouble.as_deref()
    }

    /// Whether it is still being created.
    pub fn is_new(&self) -> bool {
        matches!(self.work(), Some(Work::Creating { .. }))
    }

    /// Whether its data is being put in or carried over, so that a backup of
    /// it now would hold half or break off.
    pub fn is_being_filled(&self) -> bool {
        matches!(
            self.work(),
            Some(
                Work::Creating { .. }
                    | Work::RestoringFrom { .. }
                    | Work::RestoringOver { .. }
                    | Work::Upgrading { .. }
            )
        )
    }

    pub fn is_linked(&self, app: &str) -> bool {
        self.apps.iter().any(|linked| linked == app)
    }

    pub fn host(&self) -> String {
        format!("{}.db.havn.internal", self.name)
    }

    /// The user apps sign in as, and the database they use. Redis has one
    /// user and numbered databases.
    pub fn sign_in(&self) -> (&str, &str) {
        match self.kind {
            Kind::Postgres | Kind::MySql => (&self.user, &self.user),
            Kind::Redis => ("default", "0"),
        }
    }

    /// The address apps connect to, with `password` in the place of the
    /// password.
    pub fn url(&self, password: &str) -> String {
        let (user, database) = self.sign_in();
        format!(
            "{}://{user}:{password}@{}:{}/{database}",
            self.kind.slug(),
            self.host(),
            self.kind.port()
        )
    }

    /// What an app is told as `part` of it, with `password` as the password.
    pub fn part(&self, part: Part, password: &str) -> String {
        let (user, name) = self.sign_in();
        match part {
            Part::Address => format!("{}:{}", self.host(), self.kind.port()),
            Part::Host => self.host(),
            Part::Port => self.kind.port().to_string(),
            Part::User => user.to_owned(),
            Part::Password => password.to_owned(),
            Part::Name => name.to_owned(),
        }
    }

    /// The earliest moment it can be restored to.
    pub fn oldest_restorable(&self) -> Option<Timestamp> {
        self.backups
            .iter()
            .filter(|backup| backup.state.is_done())
            .map(|backup| backup.at)
            .min()
    }

    /// The backup a restore to `moment` starts from: the newest one that
    /// was finished by then.
    pub fn base_for(&self, moment: Timestamp) -> Option<&Backup> {
        self.backups
            .iter()
            .filter(|backup| backup.state.is_done() && backup.at <= moment)
            .max_by_key(|backup| backup.at)
    }

    pub fn newest_backup(&self) -> Option<&Backup> {
        self.backups.iter().find(|backup| backup.state.is_done())
    }

    /// Whether the last restore test failed.
    pub fn test_failed(&self) -> bool {
        self.restore_test.as_ref().is_some_and(|test| !test.ok)
    }

    /// The share of its disk that is used, 0 to 1.
    pub fn fullness(&self) -> f64 {
        self.used.bytes() as f64 / self.disk.bytes().max(1) as f64
    }
}

/// The user and database name inside: `shop` for `pg-shop`.
fn user_of(name: &str) -> String {
    let short = ["pg-", "mysql-", "redis-"]
        .iter()
        .find_map(|prefix| name.strip_prefix(prefix))
        .unwrap_or(name);
    short.replace('-', "_")
}

/// A deleted database whose backups are still there.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Kept {
    pub name: String,
    pub kind: Kind,
    pub deleted: Timestamp,
    pub backups: usize,
    pub until: Timestamp,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Data {
    pub list: Vec<Database>,
    /// Where backups are kept, on this server until a person names another.
    /// `None` for a Havn that keeps nothing on disk.
    pub target: Option<String>,
    /// How Havn gets in there, when it is on another server: a backup is
    /// taken on the database's own, and copied there next. `None` while
    /// backups stay where they were taken.
    #[serde(default)]
    pub account: Option<Account>,
    /// Since when nothing can be copied there, and why, in words that
    /// follow a colon.
    #[serde(default)]
    pub copy_failing: Option<(Timestamp, String)>,
    /// Since when backups that are no longer kept cannot be deleted there,
    /// and why, in the same way. Copying goes on meanwhile.
    #[serde(default)]
    pub tidying_failing: Option<(Timestamp, String)>,
    pub kept: Vec<Kept>,
}

impl Data {
    /// The databases `app` gets the address of.
    pub fn used_by<'a>(&'a self, app: &'a str) -> impl Iterator<Item = &'a Database> {
        self.list
            .iter()
            .filter(move |database| database.is_linked(app))
    }

    /// The address on another server that backups are copied to, if any.
    pub fn elsewhere(&self) -> Option<&str> {
        self.account.as_ref().and(self.target.as_deref())
    }

    /// The place on another server that backups are copied to, if any.
    pub fn site(&self) -> Option<Site> {
        let address = self.elsewhere()?;
        Some(Site::new(address, self.account.as_ref()))
    }

    /// Whether `backup` is at the place backups are copied to now.
    pub fn is_copied(&self, backup: &Backup) -> bool {
        backup.copied.is_some() && backup.copied == self.site()
    }

    /// Whether `backup` has yet to be copied there.
    pub fn awaits_copy(&self, backup: &Backup) -> bool {
        backup.state.is_done() && self.elsewhere().is_some() && !self.is_copied(backup)
    }

    /// Copies backups nowhere from now on.
    pub fn stop_copying(&mut self) -> Outcome {
        let Some(address) = self.elsewhere().map(str::to_owned) else {
            return Refusal::err(Why::Conflict, "Backups are not copied to another server.");
        };
        self.target = None;
        self.account = None;
        self.copy_failing = None;
        self.tidying_failing = None;
        Ok(Receipt::note(format!(
            "Backups are no longer copied to {address}. What is there stays there."
        )))
    }

    pub fn get(&self, name: &str) -> Option<&Database> {
        self.list.iter().find(|database| database.name == name)
    }

    /// Memory promised to the databases on `node`, in bytes: nothing else
    /// may be placed on it, however little of it they use.
    pub fn promised_on(&self, node: &str) -> u64 {
        self.list
            .iter()
            .filter(|database| database.node == node && !database.lost)
            .map(|database| database.memory.bytes() + database.memory_beside().bytes())
            .sum()
    }

    /// Memory the databases on `node` hold now, in bytes.
    pub fn used_on(&self, node: &str) -> u64 {
        self.list
            .iter()
            .filter(|database| database.node == node)
            .map(|database| database.memory_used.bytes())
            .sum()
    }

    /// The database that keeps `app` from starting, and what is done to it:
    /// the app uses it, and nothing is to write to it meanwhile.
    pub fn holds_back(&self, app: &str) -> Option<(&Database, &Work)> {
        let linked = self.list.iter().filter(|database| database.is_linked(app));
        linked
            .filter_map(|database| Some((database, database.work()?)))
            .find(|(_, work)| work.paused().is_some())
    }

    /// The database that is being created for `app`.
    pub fn being_created_for(&self, app: &str) -> Option<&Database> {
        let link_of = |database: &&Database| match database.work() {
            Some(Work::Creating { link, .. }) => link.as_deref() == Some(app),
            _ => false,
        };
        self.list.iter().find(link_of)
    }
}

impl Snapshot {
    /// The variables that databases give `app`, as its page shows them.
    pub fn variables_from_databases(&self, app: &str) -> Vec<Variable> {
        let config = self.config.get(app);
        let mut variables = Vec::new();
        for database in self.databases.used_by(app) {
            let managed = format!(
                "Havn sets it from the linked database {}. It changes when the database's password is changed or the link is removed, on the Databases page.",
                database.name
            );
            let given = |name: &str, shown: Option<String>| Variable {
                name: name.to_owned(),
                // Of a secret the value is Havn's to keep.
                secret: shown.is_none(),
                value: shown.unwrap_or_default(),
                managed: Some(managed.clone()),
                changed_by: "Havn".to_owned(),
                changed_at: self.now,
            };
            variables.push(given(database.kind.variable(), None));
            let parts = config.from_database.iter();
            variables.extend(parts.filter(|one| one.kind == database.kind).map(|one| {
                let shown = one.part != Part::Password;
                given(&one.name, shown.then(|| database.part(one.part, "")))
            }));
        }
        variables
    }

    /// Every name a variable of `app` may have that databases give it.
    pub fn names_from_databases(&self, app: &str) -> Vec<String> {
        let own = self.config.of(app).into_iter();
        let own = own.flat_map(|config| &config.from_database);
        let kinds = Kind::ALL.map(|kind| kind.variable().to_owned());
        kinds
            .into_iter()
            .chain(own.map(|one| one.name.clone()))
            .collect()
    }

    /// The address on another server that backups and buckets are copied to,
    /// or why nothing is copied now.
    pub fn copies_go_to(&self) -> Result<&str, &'static str> {
        if self.system.holds_back() {
            return Err(system::HELD_BACK);
        }
        self.databases.elsewhere().ok_or(storage::NO_TARGET)
    }

    /// Copies backups to `address` from now on, getting in with `account`.
    pub fn copy_backups_to(&mut self, address: &str, account: Option<Account>) -> Receipt {
        let data = &mut self.databases;
        data.target = Some(address.to_owned());
        data.account = account;
        data.copy_failing = None;
        data.tidying_failing = None;
        Receipt::note(if self.system.holds_back() {
            format!(
                "Backups are copied to {address} once this Havn has taken over from the old one. Until then it only reads there."
            )
        } else {
            format!(
                "Backups of databases and volumes are copied to {address} from now on, each as soon as it is done, and those already made first. Buckets are copied every night."
            )
        })
    }

    /// What is said when backup `id` of a database or a volume is done.
    pub fn backup_done(&self, id: u32) -> String {
        match self.copies_go_to() {
            Ok(address) => format!("Backup {id} is done. It is copied to {address} next."),
            Err(_) => format!("Backup {id} is done."),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Cmd {
    Create {
        name: String,
        kind: Kind,
        version: String,
        node: String,
        memory_mib: u64,
        disk_gib: u64,
        nightly: bool,
        /// The app to link, or empty for none.
        link: String,
    },
    /// Puts the password into what the server sends, for a short while.
    RevealPassword {
        name: String,
    },
    RotatePassword {
        name: String,
    },
    /// Looks at what an upgrade would run into: starts an empty server of
    /// that version beside the database, and changes nothing in it.
    Precheck {
        name: String,
        to: String,
    },
    Upgrade {
        name: String,
        to: String,
    },
    /// Restores what `name` held at `to`: into a new database beside it,
    /// or over its live data. Who chose one of its backups names it in
    /// `backup`, and then `to` is not looked at: two can be of one minute.
    Restore {
        name: String,
        to: Timestamp,
        #[serde(default)]
        backup: Option<u32>,
        over_live: bool,
    },
    /// Makes `app` use `database` in place of the one it uses now.
    PointApp {
        app: String,
        database: String,
    },
    Backup {
        name: String,
    },
    Download {
        name: String,
        backup: u32,
    },
    TestRestore {
        name: String,
    },
    Query {
        name: String,
        sql: String,
        write: bool,
    },
    Link {
        name: String,
        app: String,
    },
    Unlink {
        name: String,
        app: String,
    },
    Resize {
        name: String,
        memory_mib: u64,
        disk_gib: u64,
    },
    SetNightly {
        name: String,
        on: bool,
    },
    /// Takes the note about the last operation off the page.
    Dismiss {
        name: String,
    },
    Delete {
        name: String,
        apps_may_break: bool,
    },
    SetTarget {
        url: String,
        /// What to sign in with there.
        #[serde(default)]
        login: Option<Login>,
    },
    /// Copies backups nowhere from now on: they stay on the server.
    DropTarget,
}

impl Describe for Cmd {
    fn describe(&self) -> Described {
        match self {
            Cmd::Create { name, kind, .. } => {
                Described::new("create_database", format!("{name}, {}", kind.label()))
            }
            Cmd::RevealPassword { name } => Described::new("reveal_database_password", name),
            Cmd::RotatePassword { name } => {
                Described::new("rotate_database_password", name).destructive()
            }
            Cmd::Precheck { name, to } => {
                Described::new("check_database_upgrade", format!("{name} to {to}"))
            }
            Cmd::Upgrade { name, to } => {
                Described::new("upgrade_database", format!("{name} to {to}")).destructive()
            }
            Cmd::Restore {
                name,
                to,
                backup,
                over_live,
            } => {
                let utc = Clock {
                    zone: Zone::Utc,
                    twelve_hour: false,
                };
                let target = match backup {
                    Some(backup) => format!("{name}, backup {backup}"),
                    None => format!("{name}, back to {} UTC", utc.stamp(*to)),
                };
                if *over_live {
                    Described::new("restore_database_over_live", target).destructive()
                } else {
                    Described::new("restore_database_as_copy", target)
                }
            }
            Cmd::PointApp { app, database } => {
                Described::new("point_app_at_database", format!("{app} at {database}"))
                    .destructive()
            }
            Cmd::Backup { name } => Described::new("backup_database", name),
            Cmd::Download { name, backup } => {
                Described::new("download_backup", format!("{name}, backup {backup}"))
            }
            Cmd::TestRestore { name } => Described::new("test_database_restore", name),
            Cmd::Query { name, sql, write } => Described::new(
                if *write {
                    "query_database_writing"
                } else {
                    "query_database"
                },
                format!("{name}: {}", sql.chars().take(120).collect::<String>()),
            ),
            Cmd::Link { name, app } => Described::new("link_database", format!("{name} to {app}")),
            Cmd::Unlink { name, app } => {
                Described::new("unlink_database", format!("{name} from {app}")).destructive()
            }
            Cmd::Resize { name, .. } => Described::new("resize_database", name),
            Cmd::SetNightly { name, on } => {
                let described = Described::new(
                    if *on {
                        "nightly_backups_on"
                    } else {
                        "nightly_backups_off"
                    },
                    name,
                );
                // Switching backups off is how data gets lost later.
                if *on {
                    described
                } else {
                    described.destructive()
                }
            }
            Cmd::Dismiss { name } => Described::new("dismiss_database_note", name),
            Cmd::Delete { name, .. } => Described::new("delete_database", name).destructive(),
            Cmd::SetTarget { url, .. } => Described::new("set_backup_target", url),
            // From then on a lost server takes the backups with it.
            Cmd::DropTarget => {
                Described::new("drop_backup_target", "backups of databases").destructive()
            }
        }
    }
}

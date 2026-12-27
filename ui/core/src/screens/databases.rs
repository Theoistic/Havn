//! Managed databases: the list, a new one, and one in detail.

mod backups;
mod connection;
mod console;
mod create;
mod detail;
mod dialogs;
mod limits;
mod list;
mod restore;

use havn_types::ByteSize;

use crate::data::databases::{
    Backup, BackupState, Cmd, DISK_GIB, Database, Kind, MEMORY_MIB, Work,
};
use crate::data::target::parse_elsewhere;
use crate::data::{Command, Outcome, Why};
use crate::kit::{Chip, Meter, Text, Tone, text};
use crate::route::Route;
use crate::screens::number;
use crate::ui::{Cx, View};
use crate::{Pressure, format};

use super::target;

use self::limits::limits_problem;
use self::restore::{Goal, goal, moment_text};

pub(super) use self::backups::backup_state;
pub use self::create::{Draft, new};
pub use self::detail::detail;
pub(super) use self::detail::progress_steps;
pub use self::list::view;

/// From this share of its disk a database counts as nearly full.
const NEARLY_FULL: f64 = 0.9;

/// A question that is open on a database's page.
#[derive(Clone, Debug, PartialEq)]
pub enum Asking {
    Rotate,
    Upgrade(String),
    /// Restore over the live data.
    RestoreOver(Goal),
    /// Make this app use the database in place of the one it uses now.
    Point(String),
    Unlink(String),
    StopNightly,
    /// Let the console change data for as long as the page is open.
    AllowWriting,
    Delete,
}

#[derive(Clone, Debug, Default)]
pub struct State {
    pub draft: Draft,
    /// The backup target while it is being edited on the list page.
    pub target: Option<target::Draft>,
    /// The question whether to stop copying backups is open.
    pub stop_copying: bool,
    /// The database a question is about, and the question.
    pub asking: Option<(String, Asking)>,
    /// What was typed to confirm a question that wants the name typed.
    pub typed: String,
    pub may_break: bool,
    /// The version picked to upgrade to. Empty offers the next one.
    pub upgrade_to: String,
    /// The moment to restore to, as typed: `2026-12-19T15:40`.
    pub moment: String,
    pub selected_backup: Option<(String, u32)>,
    pub over_live: bool,
    pub sql: String,
    /// The database whose console may write, while its page is open.
    pub writing: Option<String>,
    /// The database whose password was asked for on this visit.
    pub revealed: Option<String>,
    /// The app picked to link.
    pub link: String,
    /// New limits while they are being edited: memory in MiB, disk in GiB.
    pub limits: Option<(String, String)>,
    /// Every backup is listed, not only the newest few.
    pub all_backups: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    // The list.
    EditTarget,
    Target(target::Msg),
    SaveTarget,
    CancelTarget,
    AskStopCopying,
    StopCopying,
    KeepCopying,
    // The form for a new one.
    Kind(String),
    Version(String),
    Name(String),
    Memory(String),
    Disk(String),
    Node(String),
    LinkTo(String),
    Nightly(bool),
    Create,
    // One database.
    Reveal {
        name: String,
    },
    Hide,
    Ask {
        name: String,
        what: Asking,
    },
    Typed(String),
    MayBreak(bool),
    Yes,
    No,
    UpgradeTo(String),
    Check {
        name: String,
        to: String,
    },
    Moment(String),
    SelectBackup(String, u32),
    /// Fills in a moment this many seconds before now.
    Back {
        seconds: u64,
    },
    /// Fills in the earliest moment `name` can be restored to.
    Earliest {
        name: String,
    },
    OverLive(bool),
    RestoreCopy {
        name: String,
    },
    /// Restores the newest backup of `name` as a copy.
    RestoreNewest {
        name: String,
    },
    Sql(String),
    Run {
        name: String,
    },
    StopWriting,
    BackupNow {
        name: String,
    },
    Download {
        name: String,
        backup: u32,
    },
    TestRestore {
        name: String,
    },
    Dismiss {
        name: String,
    },
    PickApp(String),
    Link {
        name: String,
        app: String,
    },
    NightlyOn {
        name: String,
    },
    EditLimits {
        name: String,
    },
    LimitMemory(String),
    LimitDisk(String),
    SaveLimits {
        name: String,
    },
    CancelLimits,
    AllBackups,
}

// ---- what the pages share ----

/// What is the matter with the server a database is on, if anything:
/// "tor-1 is not reporting". A database there may well be answering, but
/// Havn cannot see it or touch it.
fn away(database: &Database, v: &View) -> Option<String> {
    match v.data.node(&database.node) {
        None => Some(format!(
            "{} is no longer part of the cluster",
            database.node
        )),
        Some(node) if !node.state.is_reporting() => Some(format!("{} is not reporting", node.name)),
        Some(_) => None,
    }
}

/// The server's name, as a link while the server is there.
pub(super) fn node_link(name: &str, v: &View) -> Text {
    match v.data.node(name) {
        Some(node) => Text::new().link(node.name.clone(), Route::Node(node.name.clone())),
        None => Text::new().mono(name).muted("  gone"),
    }
}

/// What `database` is doing, when it has to finish that first.
fn busy(database: &Database) -> Option<String> {
    database.idle().err().map(|refusal| refusal.message)
}

/// Why nothing can be done to `database` right now, if that is so.
fn blocked(database: &Database, v: &View) -> Option<String> {
    if database.lost {
        return Some(format!("Its data is not on {}.", database.node));
    }
    busy(database).or_else(|| {
        away(database, v).map(|matter| format!("{matter}, so {} cannot be reached.", database.name))
    })
}

/// Where a database stands, as a chip. A database on a silent server is
/// unknown: it may well be answering.
fn standing(database: &Database, v: &View) -> Chip {
    if database.lost {
        return Chip::new(Tone::Bad, "Data lost");
    }
    if away(database, v).is_some() {
        return Chip::new(Tone::Warn, "Unknown");
    }
    if database.trouble().is_some() {
        let restored = matches!(database.work(), Some(Work::RestoringOver { .. }));
        let label = if restored {
            "Cannot go on"
        } else {
            "Does not start"
        };
        return Chip::new(Tone::Bad, label);
    }
    if let Some(operation) = &database.operation {
        let label = match operation.work {
            Work::Creating { .. } => "Being created",
            Work::Rotating => "New password",
            Work::Resizing { .. } => "Restarting",
            Work::CheckingUpgrade { .. } => "Checking an upgrade",
            Work::Upgrading { .. } => "Upgrading",
            Work::RestoringOver { .. } | Work::RestoringFrom { .. } => "Restoring",
            Work::BackingUp => "Backing up",
            Work::TestingRestore => "Testing a restore",
        };
        return Chip::new(Tone::Info, label);
    }
    if database.test_failed() {
        return Chip::new(Tone::Bad, "Restore test failed");
    }
    if database.fullness() >= NEARLY_FULL {
        return Chip::new(Tone::Warn, "Disk nearly full");
    }
    match database.backups.first().map(|backup| &backup.state) {
        Some(BackupState::Failed(_)) => Chip::new(Tone::Warn, "Last backup failed"),
        Some(BackupState::Missed(_)) => Chip::new(Tone::Warn, "Last backup missed"),
        _ => Chip::new(Tone::Good, "Ready"),
    }
}

/// When `backup` was taken, or how it failed.
pub(super) fn backup_words(backup: &Backup, v: &View) -> Text {
    let when = v.at(backup.at);
    match &backup.state {
        BackupState::Done => text(when),
        BackupState::Running => Text::new().toned(Tone::Info, "running now"),
        BackupState::Failed(why) => Text::new()
            .toned(Tone::Warn, format!("failed {when}: "))
            .and(why.clone()),
        BackupState::Missed(why) => Text::new()
            .toned(Tone::Warn, format!("missed {when}: "))
            .and(why.clone()),
    }
}

fn disk_meter(database: &Database) -> Meter {
    Meter {
        ratio: database.fullness(),
        label: format!(
            "{} of {}",
            format::bytes(database.used),
            format::bytes(database.disk)
        ),
        tone: Pressure::of(Some(database.fullness())).tone(),
    }
}

fn backup_time(database: &Database, id: u32, v: &View) -> String {
    database
        .backups
        .iter()
        .find(|backup| backup.id == id)
        .map_or_else(
            || "that backup".to_owned(),
            |backup| v.clock().stamp(backup.at),
        )
}

// ---- update ----

impl From<target::Msg> for Msg {
    fn from(msg: target::Msg) -> Self {
        Msg::Target(msg)
    }
}

pub fn update(state: &mut State, msg: Msg, cx: &mut Cx) {
    let data = &cx.data.databases;
    match msg {
        Msg::EditTarget => state.target = Some(list::target_draft(data)),
        Msg::Target(msg) => {
            if let Some(draft) = &mut state.target {
                draft.update(msg);
            }
        }
        Msg::CancelTarget => state.target = None,
        Msg::AskStopCopying => state.stop_copying = true,
        Msg::KeepCopying => state.stop_copying = false,
        Msg::StopCopying => {
            state.stop_copying = false;
            cx.send(Cmd::DropTarget);
        }
        Msg::SaveTarget => {
            if let Some(draft) = &mut state.target
                && let Some((url, login)) = draft.save(parse_elsewhere)
            {
                cx.send(Cmd::SetTarget { url, login });
            }
        }

        Msg::Kind(slug) => {
            if let Some(kind) = Kind::from_slug(&slug) {
                state.draft.kind = kind;
                // A version of another kind means nothing here.
                state.draft.version = kind.versions()[0].to_owned();
                state.draft.refused = None;
            }
        }
        Msg::Version(version) => {
            if state.draft.kind.versions().contains(&version.as_str()) {
                state.draft.version = version;
            }
        }
        Msg::Name(name) => {
            // Names are lower case; a capital should not be an error.
            state.draft.name = name.trim().to_lowercase();
            state.draft.refused_name = None;
        }
        Msg::Memory(memory) => {
            state.draft.memory = memory;
            state.draft.refused = None;
        }
        Msg::Disk(disk) => {
            state.draft.disk = disk;
            state.draft.refused = None;
        }
        Msg::Node(node) => {
            state.draft.node = node;
            state.draft.refused = None;
        }
        Msg::LinkTo(app) => {
            state.draft.link = app;
            state.draft.refused = None;
        }
        Msg::Nightly(on) => state.draft.nightly = on,
        Msg::Create => create::send(&mut state.draft, cx),

        Msg::Reveal { name } => cx.send(Cmd::RevealPassword { name }),
        Msg::Hide => state.revealed = None,
        Msg::Ask { name, what } => {
            state.asking = Some((name, what));
            state.typed.clear();
            state.may_break = false;
        }
        Msg::Typed(typed) => state.typed = typed,
        Msg::MayBreak(on) => state.may_break = on,
        Msg::No => {
            state.asking = None;
            state.typed.clear();
            state.may_break = false;
        }
        Msg::Yes => answered_yes(state, cx),
        Msg::UpgradeTo(version) => state.upgrade_to = version,
        Msg::Check { name, to } => cx.send(Cmd::Precheck { name, to }),
        Msg::SelectBackup(name, id) => {
            state.selected_backup = Some((name, id));
            state.over_live = false;
        }
        Msg::Moment(moment) => state.moment = moment,
        Msg::Back { seconds } => {
            let at = cx.now().minus(std::time::Duration::from_secs(seconds));
            state.moment = moment_text(cx.data.session.clock, at);
        }
        Msg::Earliest { name } => {
            if let Some(oldest) = data.get(&name).and_then(Database::oldest_restorable) {
                // To the minute, and never before the backup itself.
                let at = oldest.plus(std::time::Duration::from_secs(59));
                state.moment = moment_text(cx.data.session.clock, at);
            }
        }
        Msg::OverLive(on) => state.over_live = on,
        Msg::RestoreCopy { name } => {
            if let Some(database) = data.get(&name)
                && let Ok(goal) = goal(state, database, cx.data)
            {
                cx.send(goal.restore(name, false));
            }
        }
        Msg::RestoreNewest { name } => {
            let newest = data.get(&name).and_then(Database::newest_backup);
            if let Some(newest) = newest {
                cx.send(Goal::from(newest).restore(name, false));
            }
        }
        Msg::Sql(sql) => state.sql = sql,
        Msg::Run { name } => {
            if !state.sql.trim().is_empty() {
                cx.send(Cmd::Query {
                    write: state.writing.as_deref() == Some(name.as_str()),
                    name,
                    sql: state.sql.trim().to_owned(),
                });
            }
        }
        Msg::StopWriting => state.writing = None,
        Msg::BackupNow { name } => cx.send(Cmd::Backup { name }),
        Msg::Download { name, backup } => cx.send(Cmd::Download { name, backup }),
        Msg::TestRestore { name } => cx.send(Cmd::TestRestore { name }),
        Msg::Dismiss { name } => cx.send(Cmd::Dismiss { name }),
        Msg::PickApp(app) => state.link = app,
        Msg::Link { name, app } => cx.send(Cmd::Link { name, app }),
        Msg::NightlyOn { name } => cx.send(Cmd::SetNightly { name, on: true }),
        Msg::EditLimits { name } => {
            if let Some(database) = data.get(&name) {
                state.limits = Some((
                    (database.memory.bytes() / ByteSize::mib(1).bytes()).to_string(),
                    (database.disk.bytes() / ByteSize::gib(1).bytes()).to_string(),
                ));
            }
        }
        Msg::LimitMemory(memory) => {
            if let Some(limits) = &mut state.limits {
                limits.0 = memory;
            }
        }
        Msg::LimitDisk(disk) => {
            if let Some(limits) = &mut state.limits {
                limits.1 = disk;
            }
        }
        Msg::CancelLimits => state.limits = None,
        Msg::AllBackups => state.all_backups = true,
        Msg::SaveLimits { name } => {
            if let (Some((memory, disk)), Some(database)) = (&state.limits, data.get(&name))
                && limits_problem(memory, disk, database) == (None, None)
                && let (Ok(memory_mib), Ok(disk_gib)) = (
                    number(memory, &MEMORY_MIB, "MiB"),
                    number(disk, &DISK_GIB, "GiB"),
                )
            {
                cx.send(Cmd::Resize {
                    name,
                    memory_mib,
                    disk_gib,
                });
            }
        }
    }
}

/// The open question was answered with yes.
fn answered_yes(state: &mut State, cx: &mut Cx) {
    let Some((name, what)) = state.asking.take() else {
        return;
    };
    let typed = std::mem::take(&mut state.typed);
    let may_break = std::mem::take(&mut state.may_break);
    // Questions that want the name typed are not answered without it,
    // whatever the button on screen looked like.
    let needs_name = matches!(what, Asking::RestoreOver(_) | Asking::Delete);
    if needs_name && typed.trim() != name {
        state.asking = Some((name, what));
        return;
    }
    match what {
        Asking::Rotate => cx.send(Cmd::RotatePassword { name }),
        Asking::Upgrade(to) => cx.send(Cmd::Upgrade { name, to }),
        Asking::RestoreOver(goal) => cx.send(goal.restore(name, true)),
        Asking::Point(app) => cx.send(Cmd::PointApp {
            app,
            database: name,
        }),
        Asking::Unlink(app) => cx.send(Cmd::Unlink { name, app }),
        Asking::StopNightly => cx.send(Cmd::SetNightly { name, on: false }),
        Asking::AllowWriting => state.writing = Some(name),
        Asking::Delete => cx.send(Cmd::Delete {
            name,
            apps_may_break: may_break,
        }),
    }
}

pub fn done(state: &mut State, command: &Command, outcome: &Outcome, cx: &mut Cx) {
    let Command::Databases(command) = command else {
        return;
    };
    match (command, outcome) {
        (Cmd::Create { name, .. }, Ok(_)) => cx.go(Route::Database(name.clone())),
        (Cmd::Create { .. }, Err(refusal)) => {
            // The name is the usual culprit; anything else is said beside
            // the button, where it cannot be missed.
            if matches!(refusal.why, Why::Conflict | Why::Invalid)
                && refusal.message.contains("called")
            {
                state.draft.refused_name = Some(refusal.message.clone());
            } else {
                state.draft.refused = Some(refusal.message.clone());
            }
        }
        (Cmd::RevealPassword { name }, Ok(_)) => state.revealed = Some(name.clone()),
        (Cmd::SetTarget { .. }, Ok(_)) => state.target = None,
        (Cmd::SetTarget { .. }, Err(refusal)) => {
            if let Some(draft) = &mut state.target {
                draft.refuse(refusal);
            }
        }
        (Cmd::Resize { .. }, Ok(_)) => state.limits = None,
        (Cmd::Delete { .. }, Ok(_)) => cx.go(Route::Databases),
        (Cmd::Link { .. }, Ok(_)) => state.link.clear(),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_number_field_takes_whole_numbers_in_range_only() {
        assert_eq!(number(" 1024 ", &MEMORY_MIB, "MiB"), Ok(1024));
        for typed in ["", "12.5", "-4", "lots", "1", "99999999999999999999999"] {
            assert!(number(typed, &MEMORY_MIB, "MiB").is_err(), "{typed}");
        }
    }
}

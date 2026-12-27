//! What the advisor suggests, and what became of past advice.
//!
//! One list holds both: a piece of advice is open until someone applies,
//! snoozes or dismisses it, or until the advisor withdraws it because its
//! reason is gone. After that it is history, with what was measured.

mod decisions;

pub use decisions::{Unfit, check_apply, check_undo, not_now, nothing_to_change};

use havn_types::{ByteSize, Timestamp};
use serde::{Deserialize, Serialize};

use super::apps::Process;
use super::{Describe, Described};
use crate::format;

/// Seconds of unbroken figures an app needs before the advisor says
/// anything about it.
pub const WATCH_SECS: u64 = 15 * 60;
/// Seconds a snooze lasts.
pub const SNOOZE_SECS: u64 = 86_400;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Kind {
    ScaleOut,
    ScaleIn,
    MoreMemory,
    LessCpu,
    Schedule,
    Rebalance,
    Capacity,
    RestartLoop,
}

impl Kind {
    pub const ALL: [Kind; 8] = [
        Self::ScaleOut,
        Self::ScaleIn,
        Self::MoreMemory,
        Self::LessCpu,
        Self::Schedule,
        Self::Rebalance,
        Self::Capacity,
        Self::RestartLoop,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::ScaleOut => "Scale out",
            Self::ScaleIn => "Scale in",
            Self::MoreMemory => "Right-size memory",
            Self::LessCpu => "Right-size CPU",
            Self::Schedule => "Scheduled scaling",
            Self::Rebalance => "Rebalance",
            Self::Capacity => "Capacity",
            Self::RestartLoop => "Restart loop",
        }
    }

    /// How much worse things must get before advice that was dismissed is
    /// given again. `None`: not before the day is over.
    pub const fn worse_by(self) -> Option<f64> {
        match self {
            Self::MoreMemory | Self::RestartLoop => Some(3.0),
            Self::ScaleOut => Some(0.08),
            _ => None,
        }
    }
}

/// What applying a piece of advice changes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Change {
    Replicas {
        from: u32,
        to: u32,
    },
    /// Memory each replica may use.
    Memory {
        from: ByteSize,
        to: ByteSize,
    },
    /// Cores each replica may use.
    Cpu {
        from: f64,
        to: f64,
    },
    /// `busy` replicas on weekdays between the two hours, `quiet` otherwise.
    Schedule {
        from: u32,
        busy: u32,
        quiet: u32,
        from_hour: u32,
        to_hour: u32,
    },
    /// One replica moves to another server.
    Move {
        container: String,
        from: String,
        to: String,
    },
    /// Nothing Havn can do by itself: a person has to look, or buy a server.
    Nothing,
}

impl Change {
    /// Whether `other` offers the same: from the same value, in the same
    /// direction. How far it goes follows the figures and may differ.
    pub fn same_offer(&self, other: &Change) -> bool {
        fn alike<T: PartialOrd>((from, to): (T, T), (start, end): (T, T)) -> bool {
            from == start && (to > from) == (end > start)
        }
        match (self, other) {
            (
                Self::Replicas { from, to },
                Self::Replicas {
                    from: start,
                    to: end,
                },
            ) => alike((from, to), (start, end)),
            (
                Self::Memory { from, to },
                Self::Memory {
                    from: start,
                    to: end,
                },
            ) => alike((from, to), (start, end)),
            (
                Self::Cpu { from, to },
                Self::Cpu {
                    from: start,
                    to: end,
                },
            ) => alike((from, to), (start, end)),
            _ => self == other,
        }
    }

    /// Whether `process` still is as the advice found it.
    fn still_fits(&self, process: &Process) -> bool {
        match self {
            Self::Replicas { from, .. } | Self::Schedule { from, .. } => process.replicas == *from,
            Self::Memory { from, .. } => process.memory == *from,
            Self::Cpu { from, .. } => (process.cpu - from).abs() < 0.001,
            Self::Move { .. } | Self::Nothing => true,
        }
    }

    /// What `process` has now of what this changes.
    fn as_it_is(&self, process: &Process) -> String {
        match self {
            Self::Memory { .. } => {
                format!("its memory is now {}", format::bytes(process.memory))
            }
            Self::Cpu { .. } => {
                format!("its CPU limit is now {} cores", format::cores(process.cpu))
            }
            _ => format!("it now has {} replicas", process.replicas),
        }
    }

    /// Whether `process` still is as this change left it.
    pub fn in_place(&self, process: &Process) -> bool {
        match self {
            Self::Replicas { to, .. } => process.replicas == *to,
            Self::Memory { to, .. } => process.memory == *to,
            Self::Cpu { to, .. } => (process.cpu - to).abs() < 0.001,
            Self::Schedule { .. } | Self::Move { .. } | Self::Nothing => true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Status {
    Open,
    Snoozed {
        until: Timestamp,
        by: String,
    },
    Applied {
        at: Timestamp,
        by: String,
    },
    Dismissed {
        at: Timestamp,
        by: String,
    },
    /// Taken back by the advisor: its reason is gone, or it no longer fits.
    Withdrawn {
        at: Timestamp,
        why: String,
    },
}

impl Status {
    /// Still asking for a decision, now or once a snooze ends.
    pub fn is_pending(&self) -> bool {
        matches!(self, Self::Open | Self::Snoozed { .. })
    }
}

/// What the figures said after advice was acted on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Verdict {
    /// Nothing to judge: it was not applied, or it was undone first.
    NotMeasured,
    /// Applied; the figures after are still being collected.
    Measuring,
    Helped,
    NoChange,
    /// It made things worse, and Havn undid it.
    Worse,
    /// It was dismissed, and what it warned of happened.
    CameTrue,
}

impl Verdict {
    pub const fn label(self) -> &'static str {
        match self {
            Self::NotMeasured => "Not measured",
            Self::Measuring => "Measuring",
            Self::Helped => "Helped",
            Self::NoChange => "No change",
            Self::Worse => "Made it worse, undone",
            Self::CameTrue => "Came true",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Advice {
    pub id: u32,
    pub kind: Kind,
    /// Empty when the advice is about the cluster as a whole.
    pub app: String,
    pub process: String,
    pub title: String,
    /// Why, in a sentence.
    pub why: String,
    /// The figures behind it: a name and a value each.
    pub evidence: Vec<(String, String)>,
    /// The figure it rests on over time, oldest first, and what it is.
    pub trend: Vec<f64>,
    pub trend_label: String,
    pub trend_unit: String,
    /// A line across the trend, such as the limit.
    pub trend_limit: Option<f64>,
    pub change: Change,
    /// Something is going wrong now, rather than could be better.
    pub urgent: bool,
    pub raised: Timestamp,
    pub status: Status,
    /// Applied by Havn without a person, where the process allows that.
    pub by_itself: bool,
    /// The figure before it was acted on, and after.
    pub before: String,
    pub after: String,
    pub verdict: Verdict,
    /// Anything else worth saying: that it was dismissed before, that it
    /// was undone and by whom.
    pub note: String,
}

impl Advice {
    /// `booking-api / worker`, or `the cluster`.
    pub fn subject(&self) -> String {
        match (self.app.is_empty(), self.process.is_empty()) {
            (true, _) => "the cluster".to_owned(),
            (false, true) => self.app.clone(),
            (false, false) => format!("{} / {}", self.app, self.process),
        }
    }

    /// Tells what one piece of advice is about from what another is.
    pub fn key(&self) -> String {
        key(self.kind, &self.app, &self.process)
    }

    /// Why it is taken back once its reason has been gone for a while.
    pub fn reason_gone(&self) -> &'static str {
        match self.kind {
            Kind::ScaleOut => "The load went back down by itself.",
            Kind::ScaleIn => "The load went up again, so the replica is needed after all.",
            Kind::MoreMemory if matches!(self.change, Change::Memory { from, to } if to < from) => {
                "It started using more of its memory."
            }
            Kind::MoreMemory | Kind::RestartLoop => "It stopped restarting.",
            Kind::LessCpu => "It started using more of its CPU.",
            Kind::Rebalance => "Its replicas are no longer all on one server.",
            Kind::Capacity => "There is room again.",
            Kind::Schedule => "The pattern is no longer there.",
        }
    }
}

/// What advice of `kind` about this process is known by.
pub fn key(kind: Kind, app: &str, process: &str) -> String {
    format!("{kind:?}:{app}/{process}")
}

/// Why the advisor says nothing about an app yet.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Waiting {
    /// It has not run long enough.
    New,
    /// A server it runs on is silent, so its figures have a hole right now.
    Gap { node: String },
    /// A hole in its figures ended; advice needs unbroken figures again.
    AfterGap,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Watching {
    pub app: String,
    pub why: Waiting,
    /// From when its figures are unbroken.
    pub since: Timestamp,
}

/// A schedule that advice put in place.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Schedule {
    pub app: String,
    pub process: String,
    pub busy: u32,
    pub quiet: u32,
    pub from_hour: u32,
    pub to_hour: u32,
    /// What the schedule wanted when it was last looked at.
    pub wanted: u32,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Data {
    /// Newest first, open and settled alike.
    pub advice: Vec<Advice>,
    pub watching: Vec<Watching>,
    pub schedules: Vec<Schedule>,
    /// Seconds after applying advice until its effect is judged, and the
    /// same for a memory limit.
    #[serde(default)]
    pub measure_secs: u64,
    #[serde(default)]
    pub measure_memory_secs: u64,
}

impl Data {
    /// How many are open. Shown beside the menu entry.
    pub fn open_count(&self) -> usize {
        self.advice
            .iter()
            .filter(|advice| advice.status == Status::Open)
            .count()
    }

    pub fn get(&self, id: u32) -> Option<&Advice> {
        self.advice.iter().find(|advice| advice.id == id)
    }

    pub fn get_mut(&mut self, id: u32) -> Option<&mut Advice> {
        self.advice.iter_mut().find(|advice| advice.id == id)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Cmd {
    Apply {
        id: u32,
    },
    Snooze {
        id: u32,
    },
    Dismiss {
        id: u32,
    },
    /// Takes back whatever was done with it: an applied change is reversed,
    /// a snoozed or dismissed piece of advice is open again.
    Undo {
        id: u32,
    },
}

impl Describe for Cmd {
    fn describe(&self) -> Described {
        match self {
            Cmd::Apply { id } => Described::new("apply_advice", format!("advice {id}")),
            Cmd::Snooze { id } => Described::new("snooze_advice", format!("advice {id}")),
            Cmd::Dismiss { id } => Described::new("dismiss_advice", format!("advice {id}")),
            Cmd::Undo { id } => Described::new("undo_advice", format!("advice {id}")),
        }
    }
}

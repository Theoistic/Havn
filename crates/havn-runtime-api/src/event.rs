use futures_core::stream::BoxStream;
use havn_types::{ContainerId, HealthState, Timestamp};

use crate::Result;

/// Something that happened to a container.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    pub at: Timestamp,
    pub container: ContainerId,
    pub kind: EventKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum EventKind {
    Created,
    Started,
    /// The main process ended, for any reason.
    Died {
        exit_code: i64,
    },
    /// The kernel killed the container for exceeding its memory limit.
    OomKilled,
    HealthChanged(HealthState),
    Removed,
}

impl EventKind {
    /// True when the set of running containers may have changed.
    pub fn changes_running_set(&self) -> bool {
        matches!(self, Self::Started | Self::Died { .. } | Self::Removed)
    }
}

pub type EventStream = BoxStream<'static, Result<Event>>;

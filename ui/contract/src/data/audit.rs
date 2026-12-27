//! The record of who did what. Written by the backend for every command
//! that changes something; nobody can edit or delete an entry.

use havn_types::Timestamp;
use serde::{Deserialize, Serialize};

/// How the request arrived.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Via {
    WebUi,
    Cli,
    Api,
    GitPush,
    /// An AI agent, with its token.
    Agent,
    /// Havn itself: the advisor applying advice, a schedule.
    Havn,
}

impl Via {
    pub const ALL: [Via; 6] = [
        Self::WebUi,
        Self::Cli,
        Self::Api,
        Self::GitPush,
        Self::Agent,
        Self::Havn,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::WebUi => "Web UI",
            Self::Cli => "CLI",
            Self::Api => "API",
            Self::GitPush => "git push",
            Self::Agent => "Agent",
            Self::Havn => "Havn",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Result {
    Succeeded,
    Failed(String),
    /// Held until a person approves.
    Waiting,
    Denied(String),
}

impl Result {
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Succeeded => "Succeeded",
            Self::Failed(_) => "Failed",
            Self::Waiting => "Waiting",
            Self::Denied(_) => "Denied",
        }
    }

    /// Why it failed or was denied; empty otherwise.
    pub fn reason(&self) -> &str {
        match self {
            Self::Failed(reason) | Self::Denied(reason) => reason,
            Self::Succeeded | Self::Waiting => "",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    pub id: u64,
    pub at: Timestamp,
    pub who: String,
    pub via: Via,
    /// The command's name, as the API spells it.
    pub action: String,
    pub target: String,
    pub result: Result,
    /// What explains the entry beyond the command itself, such as who
    /// approved it and the reason that was given. Often empty: what was
    /// there before a change is not written down.
    pub detail: String,
    pub address: String,
}

/// Which entries are shown, and go into an export. Each part lets
/// everything through while it is empty.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Filter {
    /// Text in who, what, to what, the detail or the reason.
    pub query: String,
    pub who: String,
    /// A [`Via::label`].
    pub via: String,
    /// A [`Result::label`].
    pub outcome: String,
    /// Only what was done in the last so many seconds.
    pub within_secs: Option<u64>,
}

impl Filter {
    pub fn lets_through(&self, entry: &Entry, now: Timestamp) -> bool {
        let needle = self.query.trim().to_lowercase();
        (needle.is_empty()
            || [
                entry.who.as_str(),
                &entry.action,
                &entry.target,
                &entry.detail,
                entry.result.reason(),
            ]
            .iter()
            .any(|field| field.to_lowercase().contains(&needle)))
            && (self.who.is_empty() || entry.who == self.who)
            && (self.via.is_empty() || entry.via.label() == self.via)
            && (self.outcome.is_empty() || entry.result.label() == self.outcome)
            && self
                .within_secs
                .is_none_or(|within| now.duration_since(entry.at).as_secs() <= within)
    }
}

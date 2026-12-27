//! Versions of Havn, and how an update of it goes: fetched while everything
//! runs, a restart into the new version, a while in which that must prove
//! itself, and then the agents.

use havn_types::Timestamp;
use serde::{Deserialize, Serialize};

use super::Data;
use crate::data::deploys::Deploy;
use crate::data::{Outcome, Receipt, Refusal, Why};

/// About how long Havn is away while it restarts.
pub const AWAY_SECS: i64 = 20;
/// What nothing answers at meanwhile: the proxy and the object store are part
/// of Havn.
pub const AWAY: &str =
    "the web UI, the API, object storage and the apps' addresses that Havn's proxy serves";
/// A new version that ran for this many seconds stays. If it stops before
/// that, the one before it is put back.
pub const PROVEN_AFTER_SECS: i64 = 30;

/// How Havn is updated where it cannot do it itself.
pub const UPDATE_BY_HAND: &str = "To update, stop Havn, replace the havn executable with the newer one and start it again; where install.sh set Havn up, run the install.sh of the newer archive. Containers keep running and the state is kept, but the apps' addresses that Havn's proxy serves do not answer until it is back.";
/// Why a build that knows no key to trust releases by never looks for any.
pub const NO_RELEASE_KEY: &str = "it was built without a release key";

/// What an update interrupts, and what it does not.
pub fn interruption() -> String {
    format!(
        "Containers keep running. For about {AWAY_SECS} seconds, while Havn restarts, nothing answers at {AWAY}."
    )
}

fn numbers(version: &str) -> Option<[u32; 3]> {
    let mut parts = version
        .trim()
        .split('.')
        .map(|part| part.parse::<u32>().ok());
    let numbers = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(numbers)
}

/// Which agents of other servers Havn works with ([`agent_age`]).
pub const MIXED: &str = "An agent of Havn's own series, or of the one before, keeps working: any 0.1 or 0.2 with a Havn of 0.2. An older one is refused until it is updated, and so is one of another major version, such as 0.9 with a Havn of 1.0.";

/// How the agent of another server goes with Havn itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentAge {
    /// As new as Havn, or newer.
    Current,
    /// Older, and Havn works with it.
    Behind,
    /// Its reports are refused until it is updated.
    TooOld,
}

/// How an agent of version `agent` goes with a Havn of version `havn`. Havn is
/// updated first and its agents after it, one by one, so no update to the next
/// version may cut them off: any version of the same series works, and any of
/// the series before. One that cannot be read counts as too old. So does one
/// from another major version, of which nobody can say what it understands.
pub fn agent_age(agent: &str, havn: &str) -> AgentAge {
    match (numbers(agent), numbers(havn)) {
        (Some(agent), Some(havn)) if agent[0] == havn[0] => {
            if agent >= havn {
                AgentAge::Current
            } else if agent[1] + 1 >= havn[1] {
                AgentAge::Behind
            } else {
                AgentAge::TooOld
            }
        }
        _ => AgentAge::TooOld,
    }
}

/// Whether `version` came after `running`. One that cannot be read did not:
/// nothing is ever replaced by what may be older.
pub fn is_newer(version: &str, running: &str) -> bool {
    matches!((numbers(version), numbers(running)), (Some(new), Some(old)) if new > old)
}

/// A version of Havn that came after the one that runs.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Available {
    pub version: String,
    /// What it brings, in a line.
    pub note: String,
    /// Why Havn cannot install it here, if it cannot, such as `0.2.0 was
    /// published without a program for linux-aarch64`.
    #[serde(default)]
    pub not_here: Option<String>,
}

/// Where an update of Havn stands.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Update {
    #[default]
    Idle,
    /// Fetching the new version. Nothing is interrupted yet.
    Downloading { to: String, since: Timestamp },
    /// The control plane restarts, and is away: see [`interruption`].
    Restarting { to: String, since: Timestamp },
    /// The new version runs, and stays once it has for
    /// [`PROVEN_AFTER_SECS`].
    Proving { to: String, since: Timestamp },
    /// Agents are brought up to date, one server at a time.
    Agents {
        to: String,
        /// The server being updated now.
        node: String,
        since: Timestamp,
    },
}

impl Update {
    pub fn is_running(&self) -> bool {
        *self != Update::Idle
    }

    /// The version it leads to, while one runs.
    pub fn to(&self) -> Option<&str> {
        match self {
            Update::Idle => None,
            Update::Downloading { to, .. }
            | Update::Restarting { to, .. }
            | Update::Proving { to, .. }
            | Update::Agents { to, .. } => Some(to),
        }
    }
}

/// How the last update ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastUpdate {
    pub to: String,
    pub at: Timestamp,
    pub by: String,
    /// Why it was not completed: another version runs, put back if need be.
    pub failed: Option<String>,
    /// Servers whose agent could not be updated, and why.
    pub skipped: Vec<(String, String)>,
}

impl Data {
    /// What the last look for a newer version found.
    pub fn newest(&self) -> String {
        match &self.available {
            Some(available) => format!("{} is available: {}", available.version, available.note),
            None => format!(
                "Havn is up to date: {} is the newest version.",
                self.version
            ),
        }
    }

    /// Why this Havn cannot update itself, if it cannot, and what to do
    /// instead.
    pub fn update_refused(&self) -> Option<String> {
        let not_here = || self.available.as_ref()?.not_here.as_deref();
        let why = if self.connected.release_feed {
            self.by_hand.as_deref().or_else(not_here)?
        } else {
            NO_RELEASE_KEY
        };
        Some(format!(
            "Havn cannot update itself here: {why}. {UPDATE_BY_HAND}"
        ))
    }

    /// What an update would cut off, or must wait for, right now.
    pub fn update_blocked(&self, deploys: &[Deploy]) -> Option<String> {
        if let Some(deploy) = deploys.iter().find(|deploy| deploy.state.is_active()) {
            return Some(format!(
                "Deploy {} of {} is running. Updating would cut it off: update once it is done, or cancel it first.",
                deploy.id, deploy.app
            ));
        }
        if let Some((node, _)) = self.agent_updates.first() {
            return Some(format!(
                "The agent on {node} is being updated. Wait a few seconds for it."
            ));
        }
        self.no_backup_runs().err().map(|refusal| refusal.message)
    }

    /// Begins an update to the version on offer, or says why not. Fetching it
    /// is the caller's. `started_by` started the one that runs, if one does.
    pub fn begin_update(
        &mut self,
        deploys: &[Deploy],
        started_by: &str,
        now: Timestamp,
    ) -> Outcome {
        if let Some(refused) = self.update_refused() {
            return Refusal::err(Why::Refused, refused);
        }
        let problem = if self.update.is_running() {
            Some(format!(
                "An update is already running, started by {started_by}."
            ))
        } else if self.available.is_none() {
            Some(format!(
                "Havn is already on the newest version, {}.",
                self.version
            ))
        } else {
            self.update_blocked(deploys)
        };
        let Some(available) = self.available.as_ref().filter(|_| problem.is_none()) else {
            return Refusal::err(Why::Conflict, problem.unwrap_or_default());
        };
        let to = available.version.clone();
        let note = format!(
            "Updating Havn to {to}. {} It comes back by itself.",
            interruption()
        );
        self.update = Update::Downloading { to, since: now };
        Ok(Receipt::note(note))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_agent_of_this_series_or_the_one_before_works_and_no_other_does() {
        let ages = |agents: &[&str], havn: &str| {
            let ages = agents.iter().map(|agent| agent_age(agent, havn));
            ages.collect::<Vec<_>>()
        };
        assert_eq!(
            ages(&["0.9.7", "0.9.8", "0.10.0"], "0.9.7"),
            [AgentAge::Current; 3],
            "one ahead is not behind"
        );
        assert_eq!(
            ages(&["0.9.6", "0.9.0", "0.8.12", "0.8.0"], "0.9.7"),
            [AgentAge::Behind; 4]
        );
        for refused in [
            "0.7.9",
            "0.0.1",
            "1.0.0",
            "",
            "nonsense",
            "0.9",
            "0.9.7.1",
            "0.9.7-rc1",
        ] {
            assert_eq!(agent_age(refused, "0.9.7"), AgentAge::TooOld, "{refused}");
        }
        assert_eq!(agent_age("0.9.7", "1.0.0"), AgentAge::TooOld);
        assert_eq!(agent_age("0.9.7", "1.10.0"), AgentAge::TooOld);
        assert_eq!(agent_age("0.9.7", "nonsense"), AgentAge::TooOld);
    }

    #[test]
    fn only_a_later_version_is_newer() {
        for newer in ["0.9.3", "0.10.0", "1.0.0"] {
            assert!(is_newer(newer, "0.9.2"), "{newer}");
        }
        for not in ["0.9.2", "0.9.1", "0.8.9", "", "latest", "0.9.3-rc1", "1.0"] {
            assert!(!is_newer(not, "0.9.2"), "{not:?}");
        }
        assert!(!is_newer("0.9.3", "nonsense"));
    }

    #[test]
    fn an_installation_that_cannot_update_itself_says_why_and_what_to_do() {
        let mut data = Data::default();
        let refused = data.update_refused().unwrap();
        assert!(refused.contains(NO_RELEASE_KEY), "{refused}");
        assert!(refused.contains(UPDATE_BY_HAND));
        data.connected.release_feed = true;
        assert_eq!(data.update_refused(), None);
        data.by_hand = Some("it was not started by systemd".to_owned());
        let refused = data
            .begin_update(&[], "", Timestamp::default())
            .unwrap_err();
        assert_eq!(refused.why, Why::Refused);
        assert!(refused.message.contains("not started by systemd"));
    }

    #[test]
    fn a_version_that_was_not_published_for_this_system_is_only_told_about() {
        let mut data = Data::default();
        data.connected.release_feed = true;
        data.available = Some(Available {
            version: "0.2.0".to_owned(),
            note: "A fix".to_owned(),
            not_here: Some("0.2.0 was published without a program for linux-aarch64".to_owned()),
        });
        assert_eq!(data.newest(), "0.2.0 is available: A fix");
        let refused = data
            .begin_update(&[], "", Timestamp::default())
            .unwrap_err();
        assert_eq!(refused.why, Why::Refused);
        assert!(
            refused
                .message
                .contains("without a program for linux-aarch64. To update"),
            "{}",
            refused.message
        );
    }
}

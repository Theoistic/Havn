//! Things that need a person, the rules that raise them, and where they
//! are sent.
//!
//! An alert is raised by a rule from what the cluster looks like, and
//! closes by itself when that is no longer so. A person can only say
//! "I have seen it" (acknowledge) or "not now" (mute); nobody can close
//! an alert whose cause is still there.

pub mod causes;
pub mod channels;
mod lifecycle;
pub mod telling;

use havn_types::Timestamp;
use serde::{Deserialize, Serialize};

use self::channels::MailServer;
use super::config::EXPIRY_WARNING_DAYS;
use super::{Describe, Described};

/// Seconds a muted alert stays quiet.
pub const MUTE_SECS: u64 = 86_400;
/// Seconds a critical alert may go unacknowledged before the person on
/// call is phoned.
pub const ESCALATE_SECS: u64 = 15 * 60;
/// Seconds within which a cause that comes back reopens the same alert
/// rather than raising a new one. Until then nobody is told that it is over.
pub const FLAP_SECS: u64 = 10 * 60;
/// Where the open alerts are in the UI, and those that are seen or over: a
/// message links there.
pub const PAGE: &str = "/attention";
pub const EARLIER_PAGE: &str = "/attention/alerts";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Level {
    Critical,
    Warning,
}

impl Level {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Critical => "Critical",
            Self::Warning => "Warning",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RuleKind {
    ServerSilent,
    AppDown,
    RestartLoop,
    DeployFailed,
    DiskFilling,
    AgentBehind,
    JobFailed,
    BackupFailing,
    CertificateEnding,
}

impl RuleKind {
    pub const ALL: [RuleKind; 9] = [
        Self::ServerSilent,
        Self::AppDown,
        Self::RestartLoop,
        Self::DeployFailed,
        Self::DiskFilling,
        Self::AgentBehind,
        Self::JobFailed,
        Self::BackupFailing,
        Self::CertificateEnding,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::ServerSilent => "Server not reporting",
            Self::AppDown => "App down",
            Self::RestartLoop => "Restart loop",
            Self::DeployFailed => "Deploy failed",
            Self::DiskFilling => "Disk filling",
            Self::AgentBehind => "Agent behind",
            Self::JobFailed => "Job failed",
            Self::BackupFailing => "Backups failing",
            Self::CertificateEnding => "Certificate ending",
        }
    }

    pub const fn level(self) -> Level {
        match self {
            Self::ServerSilent | Self::AppDown | Self::RestartLoop | Self::BackupFailing => {
                Level::Critical
            }
            Self::DeployFailed
            | Self::DiskFilling
            | Self::AgentBehind
            | Self::JobFailed
            | Self::CertificateEnding => Level::Warning,
        }
    }

    /// The number a person can change: what it counts, its default, and
    /// the least and most that make sense. `None` for a rule with no number.
    pub const fn threshold(self) -> Option<(&'static str, u32, u32, u32)> {
        match self {
            Self::ServerSilent => Some(("seconds without a heartbeat", 60, 10, 3_600)),
            Self::AppDown => Some(("seconds with nothing running", 60, 10, 3_600)),
            Self::RestartLoop => Some(("restarts within 10 minutes", 3, 2, 50)),
            Self::DiskFilling => Some(("days until the disk is full", 30, 1, 365)),
            // Havn renews its own certificates `EXPIRY_WARNING_DAYS` before
            // they end: from the day after on, one that is left is late.
            Self::CertificateEnding => Some((
                "days until a certificate ends",
                14,
                1,
                EXPIRY_WARNING_DAYS as u32 - 1,
            )),
            Self::DeployFailed | Self::AgentBehind | Self::JobFailed | Self::BackupFailing => None,
        }
    }

    /// When the rule fires, with its number filled in.
    pub fn fires_when(self, threshold: u32) -> String {
        match self {
            Self::ServerSilent => format!("its agent sends no heartbeat for {threshold} s"),
            Self::AppDown => format!("no container of the app runs for {threshold} s"),
            Self::RestartLoop => format!("a container restarts {threshold} times within 10 minutes"),
            Self::DeployFailed => "a build, a release command or a health check fails".to_owned(),
            Self::DiskFilling => {
                format!("a disk is full within {threshold} days at the current rate")
            }
            Self::AgentBehind => "a server's agent is older than Havn itself".to_owned(),
            Self::JobFailed => {
                "a scheduled job fails with its tries used up, or cannot start".to_owned()
            }
            Self::BackupFailing => {
                "a database or a volume cannot be backed up; a backup of a database cannot be restored; Havn's own data, backups or buckets cannot be copied to their backup target; Havn's own data cannot be read back from it; or a restored Havn has not taken over for 2 days"
                    .to_owned()
            }
            Self::CertificateEnding => {
                format!("the certificate of a domain ends within {threshold} days")
            }
        }
    }

    pub const fn tells(self) -> &'static str {
        match self {
            Self::DeployFailed => "whoever deployed, or every admin if a token did",
            _ => "every admin",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rule {
    pub kind: RuleKind,
    pub on: bool,
    /// Unused by rules that have no number.
    pub threshold: u32,
}

impl Rule {
    /// The rule as a fresh installation has it: on, with its usual number.
    pub fn standard(kind: RuleKind) -> Self {
        Self {
            kind,
            on: true,
            threshold: kind.threshold().map_or(0, |(_, default, _, _)| default),
        }
    }
}

/// What an alert is about, so the page can link to it while it exists.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Subject {
    Server(String),
    App(String),
    Deploy { app: String, id: u32 },
    Nothing,
}

/// What an alert about backups is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackupsOf {
    /// Havn's own data.
    Havn,
    /// The copies of databases' backups on another server.
    Databases,
    /// The copies of buckets there.
    Buckets,
    /// The backups of apps' volumes.
    Volumes,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Status {
    Open,
    /// Seen by a person. With `until`, also muted: it stays quiet until
    /// then, and opens again if the cause is still there.
    Acknowledged {
        by: String,
        at: Timestamp,
        until: Option<Timestamp>,
    },
    Resolved {
        at: Timestamp,
        how: String,
    },
}

/// One attempt to tell someone.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Told {
    pub at: Timestamp,
    /// A person, or for the webhook whoever the alert is for.
    pub who: String,
    /// The channel it went through.
    pub how: String,
    /// Empty when it was delivered; otherwise why it was not.
    pub failure: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Alert {
    pub id: u32,
    /// The rule and what it is about. One alert per key at a time.
    pub key: String,
    pub rule: RuleKind,
    pub level: Level,
    pub subject: Subject,
    pub title: String,
    pub text: String,
    pub since: Timestamp,
    pub status: Status,
    pub told: Vec<Told>,
    /// How often the cause went away and came back within ten minutes.
    pub flapped: u32,
    /// It began during planned work, so nobody was told.
    pub planned: bool,
    /// The person on call was phoned.
    pub escalated: bool,
}

impl Alert {
    /// What it says is not backed up, if it is about backups.
    pub fn backups_of(&self) -> Option<BackupsOf> {
        match self.key.as_str() {
            causes::HOLDS_BACK | causes::BACKUP | causes::RESTORE_TEST => Some(BackupsOf::Havn),
            causes::COPIES | causes::DATABASES | causes::DATABASE_TESTS => {
                Some(BackupsOf::Databases)
            }
            causes::BUCKETS => Some(BackupsOf::Buckets),
            causes::VOLUMES => Some(BackupsOf::Volumes),
            _ => None,
        }
    }

    /// Its cause is gone, and it was closed.
    pub fn is_over(&self) -> bool {
        matches!(self.status, Status::Resolved { .. })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Channel {
    pub name: String,
    /// Where it sends to, shortened, or empty when it is not set up.
    pub target: String,
    /// It was given when Havn started, so it is changed there and not here.
    #[serde(default)]
    pub at_start: bool,
    pub on: bool,
    /// Why nothing is delivered through it, since the last message was not.
    /// One reader who cannot be reached is no failure of the channel.
    pub failing: String,
    /// The last test: when, and whether it arrived.
    pub tested: Option<(Timestamp, bool)>,
    /// Why the last test did not arrive. The channel may still work: a
    /// mail server can refuse one address and take the others.
    #[serde(default)]
    pub test_failure: String,
}

impl Channel {
    pub fn is_set_up(&self) -> bool {
        !self.target.is_empty()
    }
}

/// Work on a server that is known in advance. Alerts that begin while it
/// lasts are recorded and tell nobody.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Planned {
    pub server: String,
    pub from: Timestamp,
    pub to: Timestamp,
    pub what: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Data {
    /// Newest first.
    pub alerts: Vec<Alert>,
    pub rules: Vec<Rule>,
    pub channels: Vec<Channel>,
    /// The email server, once there is one. Invitations go through it too.
    #[serde(default)]
    pub mail: Option<MailServer>,
    pub planned: Vec<Planned>,
    pub on_call: String,
}

impl Data {
    /// How many are open. Shown beside the menu entry.
    pub fn open_count(&self) -> usize {
        self.alerts
            .iter()
            .filter(|alert| alert.status == Status::Open)
            .count()
    }

    pub fn rule(&self, kind: RuleKind) -> Option<&Rule> {
        self.rules.iter().find(|rule| rule.kind == kind)
    }

    /// The number the rule fires at, while it is on.
    pub fn threshold(&self, kind: RuleKind) -> Option<i64> {
        let rule = self.rule(kind)?;
        rule.on.then_some(i64::from(rule.threshold))
    }

    /// Whether a message sent now would reach anyone.
    pub fn reaches_someone(&self) -> bool {
        self.channels
            .iter()
            .any(|channel| channel.on && channel.is_set_up() && channel.failing.is_empty())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Cmd {
    Acknowledge {
        id: u32,
    },
    /// Acknowledge, and keep it quiet for a day.
    Mute {
        id: u32,
    },
    /// Take back an acknowledgement or a mute.
    Reopen {
        id: u32,
    },
    SetThreshold {
        rule: RuleKind,
        value: u32,
    },
    SetRule {
        rule: RuleKind,
        on: bool,
    },
    SetChannel {
        name: String,
        on: bool,
    },
    /// Send a test message through one channel.
    TestChannel {
        name: String,
    },
    /// The server email goes out through. An empty password keeps the one
    /// there is.
    SetUpEmail {
        server: MailServer,
        password: String,
    },
    /// Where a chat channel or the webhook posts to. The address is a
    /// secret: whoever has it can post there.
    SetAddress {
        name: String,
        address: String,
    },
    /// Forget where a channel goes, and its secret.
    RemoveChannel {
        name: String,
    },
}

impl Describe for Cmd {
    fn describe(&self) -> Described {
        match self {
            Cmd::Acknowledge { id } => Described::new("acknowledge_alert", format!("alert {id}")),
            Cmd::Mute { id } => Described::new("mute_alert", format!("alert {id}")),
            Cmd::Reopen { id } => Described::new("reopen_alert", format!("alert {id}")),
            Cmd::SetThreshold { rule, value } => {
                Described::new("set_alert_threshold", format!("{}: {value}", rule.label()))
            }
            Cmd::SetRule { rule, on } => Described::new(
                if *on {
                    "alert_rule_on"
                } else {
                    "alert_rule_off"
                },
                rule.label(),
            ),
            Cmd::SetChannel { name, on } => Described::new(
                if *on {
                    "alert_channel_on"
                } else {
                    "alert_channel_off"
                },
                name,
            ),
            Cmd::TestChannel { name } => Described::new("test_alert_channel", name),
            // Neither the password nor the address: both are secrets.
            Cmd::SetUpEmail { server, .. } => Described::new("set_up_email", server.shown()),
            Cmd::SetAddress { name, .. } => Described::new("set_alert_channel_address", name),
            Cmd::RemoveChannel { name } => {
                Described::new("remove_alert_channel", name).destructive()
            }
        }
    }
}

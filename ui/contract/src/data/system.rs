//! Havn itself: its version, its own backup, its key, the rules every deploy
//! must pass, and what belongs to the person who is signed in.
//!
//! The checks that decide whether something typed is acceptable live here
//! as plain functions, so the screen that shows the problem under the field
//! and the server that refuses the command cannot disagree.

use havn_types::Timestamp;
use serde::{Deserialize, Serialize};

use crate::clock::{Clock, Zone};
use crate::format;

use super::deploys::scan;
use super::{Describe, Described, Outcome, Receipt, Refusal, Why, target};

mod backup;
mod freezes;
mod notify;
mod registries;
mod update;

pub use backup::*;
pub use freezes::*;
pub use notify::*;
pub use registries::*;
pub use update::*;

// ---- the installation ----

/// What an installation is set up with when Havn starts (`havn.toml` on a
/// server). Nothing here changes while it runs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Installation {
    /// The address domains must point to: the server's public IP address
    /// or a name that resolves to it.
    pub address: String,
    /// Every app is reachable at `<app>.<suffix>` without setting anything up.
    pub suffix: String,
    /// Freeze windows, schedules and nightly work are read in this zone,
    /// whatever zone the person looking at them has chosen.
    pub zone: Zone,
    /// Where Havn keeps its own data on its server.
    pub data_dir: String,
    /// The address people and programs open Havn at, without a slash at
    /// the end.
    #[serde(default)]
    pub url: String,
}

impl Installation {
    /// Whether the address is one the world can reach this server at, so
    /// that a domain can be checked against it: set to something other
    /// than this machine's own loopback address.
    pub fn address_is_public(&self) -> bool {
        match self.address.parse::<std::net::IpAddr>() {
            Ok(ip) => !(ip.is_loopback() || ip.is_unspecified()),
            Err(_) => self.address != "localhost",
        }
    }

    /// The installation's clock, for what is kept in its time.
    pub fn clock(&self) -> Clock {
        Clock {
            zone: self.zone,
            twelve_hour: false,
        }
    }
}

impl Default for Installation {
    /// A server on this machine, before anything is set.
    fn default() -> Self {
        Self {
            address: "127.0.0.1".to_owned(),
            suffix: "localhost".to_owned(),
            zone: Zone::Utc,
            data_dir: "havn-data".to_owned(),
            url: "http://localhost:7080".to_owned(),
        }
    }
}

/// What this installation has connected that some checks need.
/// Where something is missing, the screens say so rather than pretend.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Connected {
    /// A feed of released versions of Havn, to look for updates in: this
    /// build has a release key to trust them by.
    pub release_feed: bool,
}

// ---- rules every deploy must pass ----

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Rule {
    NoPrivileged,
    AllowedRegistries,
    SecondAdmin,
    SecretScan,
    CriticalFindings,
}

impl Rule {
    pub const ALL: [Rule; 5] = [
        Self::NoPrivileged,
        Self::AllowedRegistries,
        Self::SecondAdmin,
        Self::SecretScan,
        Self::CriticalFindings,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::NoPrivileged => "No privileged containers",
            Self::AllowedRegistries => "Images only from the registries listed here",
            Self::SecondAdmin => "Production deploys need a second admin",
            Self::SecretScan => "A secret in the image blocks the deploy",
            Self::CriticalFindings => "Critical image findings block the deploy",
        }
    }

    /// What the rule checks while it is on.
    pub const fn checks(self) -> &'static str {
        match self {
            Self::NoPrivileged => "A container never gets host privileges or the engine's socket.",
            Self::AllowedRegistries => {
                "An image from anywhere else is refused before it is pulled."
            }
            Self::SecondAdmin => {
                "The person who deploys cannot approve it. Agents can never approve."
            }
            Self::SecretScan => {
                "The files in every layer of the image are scanned before anything of it runs, also files that a later layer deletes. Private keys are found, and keys and tokens of well-known services, by their form. An ordinary password is not. What is in the repository and not put in the image is not scanned."
            }
            Self::CriticalFindings => {
                "The packages in the image are compared with the list of known holes before anything of it runs. A critical one that a newer version fixes blocks the deploy. The others are listed with the release and do not block."
            }
        }
    }

    /// What switching it off means.
    pub const fn off_means(self) -> &'static str {
        match self {
            Self::NoPrivileged => {
                "Containers still get no such rights: Havn has no setting that gives them any."
            }
            Self::AllowedRegistries => {
                "Any image from anywhere on the internet could then be deployed."
            }
            Self::SecondAdmin => {
                "One person, or one agent with a deploy token, could then put a release live alone."
            }
            Self::SecretScan => {
                "A key put in the image by mistake would then be deployed, for whoever has the image to read."
            }
            Self::CriticalFindings => {
                "An image with a known critical hole would then go live without anyone being asked."
            }
        }
    }

    /// Whether the rule is kept by scanning the image of each deploy.
    pub const fn scans_images(self) -> bool {
        matches!(self, Self::SecretScan | Self::CriticalFindings)
    }

    /// The rule's name in commands and in the audit log.
    pub const fn name(self) -> &'static str {
        match self {
            Self::NoPrivileged => "no_privileged",
            Self::AllowedRegistries => "allowed_registries",
            Self::SecondAdmin => "second_admin",
            Self::SecretScan => "secret_scan",
            Self::CriticalFindings => "critical_findings",
        }
    }
}

// ---- your account ----

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Passkey {
    pub id: u32,
    pub name: String,
    pub added: Timestamp,
    pub last_used: Option<Timestamp>,
}

pub fn passkey_name_problem(name: &str, existing: &[Passkey]) -> Option<String> {
    let name = name.trim();
    if name.is_empty() {
        Some("Give it a name you will recognise, such as the device it is on.".to_owned())
    } else if name.chars().count() > 40 {
        Some("Keep the name to 40 characters.".to_owned())
    } else if existing
        .iter()
        .any(|passkey| passkey.name.eq_ignore_ascii_case(name))
    {
        Some(format!("You already have a passkey called {name}."))
    } else {
        None
    }
}

/// A place the person is signed in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Login {
    pub id: u32,
    pub device: String,
    pub address: String,
    pub started: Timestamp,
    pub last_active: Timestamp,
    /// The browser this page is open in.
    pub current: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliLogin {
    pub machine: String,
    pub since: Timestamp,
    pub last_used: Timestamp,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Data {
    // Havn itself
    /// How this installation is set up.
    #[serde(default)]
    pub installation: Installation,
    #[serde(default)]
    pub connected: Connected,
    /// The version of the control plane.
    pub version: String,
    pub running_since: Timestamp,
    pub available: Option<Available>,
    /// When the feed last said what the newest version is.
    pub checked: Option<Timestamp>,
    /// Why the last look for a newer version got no answer.
    #[serde(default)]
    pub check_failed: Option<String>,
    /// The feed is being asked now.
    #[serde(default)]
    pub checking: bool,
    /// Why a new version cannot be put in place by Havn itself here.
    #[serde(default)]
    pub by_hand: Option<String>,
    pub update: Update,
    pub last_update: Option<LastUpdate>,
    /// Agents being updated on their own: the server, and since when.
    pub agent_updates: Vec<(String, Timestamp)>,
    /// Servers whose reports are refused because their agent is too old.
    pub refused_agents: Vec<String>,
    /// This Havn was restored from a backup, and nobody has said yet that it
    /// is the one that counts: see [`Data::holds_back`].
    #[serde(default)]
    pub restored: Option<Restored>,
    pub backup: Backup,
    pub key: Key,
    pub metrics: MetricsDisk,
    // rules
    pub registries: Vec<Registry>,
    pub rules_on: Vec<Rule>,
    pub freezes: Vec<Freeze>,
    // your account
    pub passkeys: Vec<Passkey>,
    pub logins: Vec<Login>,
    pub notify: Notify,
    pub cli: Option<CliLogin>,
    // signing in
    /// After too many failed attempts nothing is tried until this moment.
    pub locked_until: Option<Timestamp>,
}

impl Data {
    pub fn rule_on(&self, rule: Rule) -> bool {
        self.rules_on.contains(&rule)
    }

    /// Whether a rule that is on has images scanned.
    pub fn scans_images(&self) -> bool {
        self.rules_on.iter().any(|rule| rule.scans_images())
    }

    /// Switches `rule` on or off, and says what that means.
    pub fn set_rule(&mut self, rule: Rule, on: bool) -> Outcome {
        if self.rule_on(rule) == on {
            return Refusal::err(
                Why::Conflict,
                format!(
                    "\"{}\" was already {}. Someone else may have switched it.",
                    rule.label(),
                    if on { "on" } else { "off" }
                ),
            );
        }
        if !on {
            self.rules_on.retain(|other| *other != rule);
            return Ok(Receipt::note(format!(
                "Switched off: {}. From now on, {}",
                rule.label(),
                format::lower_first(rule.off_means())
            )));
        }
        let first_to_scan = rule.scans_images() && !self.scans_images();
        self.rules_on.push(rule);
        Ok(if first_to_scan {
            Receipt::note(format!(
                "Switched on: {}. The next deploy scans its image. {}",
                rule.label(),
                scan::COSTS
            ))
        } else {
            Receipt::silent()
        })
    }
}

// ---- commands ----

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Cmd {
    // Havn itself
    /// Asks whether a newer version of Havn exists.
    CheckUpdates,
    /// Updates Havn to the available version.
    Update,
    /// Updates the agent on one server to the control plane's version.
    UpdateAgent {
        node: String,
    },
    BackUpNow,
    SetBackupTarget {
        address: String,
        /// What to sign in with, where the address is on another server.
        #[serde(default)]
        login: Option<target::Login>,
    },
    /// "The old Havn is off for good": this one, which was restored from its
    /// backup, holds nothing back any more.
    TakeOver,
    /// "I have stored a copy of the encryption key somewhere else."
    ConfirmKeyCopy,
    /// "That copy is lost or out of date."
    ForgetKeyCopy,
    ChangeKey,
    // rules
    AddRegistry {
        address: String,
        user: String,
        token: String,
        /// When the token ends, if the person knows.
        #[serde(default)]
        expires: Option<Timestamp>,
    },
    RotateRegistry {
        address: String,
        token: String,
        /// When the new token ends, if the person knows.
        #[serde(default)]
        expires: Option<Timestamp>,
    },
    RemoveRegistry {
        address: String,
    },
    SetRule {
        rule: Rule,
        on: bool,
    },
    /// Adds a freeze window, or changes the one with this id.
    SaveFreeze {
        id: Option<u32>,
        name: String,
        when: When,
    },
    RemoveFreeze {
        id: u32,
    },
    // your account
    AddPasskey {
        name: String,
    },
    RemovePasskey {
        id: u32,
    },
    SignOutLogin {
        id: u32,
    },
    SignOutOthers,
    SetNotify {
        email: bool,
        chat: bool,
    },
    SetQuietHours {
        on: bool,
        from: u32,
        to: u32,
    },
    SignOutCli,
    // signing in
    /// Proves who is at the keyboard. A session starts only once this
    /// succeeded.
    Attempt,
}

impl Describe for Cmd {
    fn describe(&self) -> Described {
        match self {
            Cmd::CheckUpdates => Described::new("check_updates", "Havn").reading(),
            // The web UI and the API are away while it restarts.
            Cmd::Update => Described::new("update_havn", "Havn").destructive(),
            Cmd::UpdateAgent { node } => Described::new("update_agent", node),
            Cmd::BackUpNow => Described::new("back_up_havn", "Havn's own data"),
            Cmd::SetBackupTarget { address, .. } => Described::new("set_backup_target", address),
            // Two that write to the same targets spoil each other's backups.
            Cmd::TakeOver => Described::new("take_over", "Havn").destructive(),
            Cmd::ConfirmKeyCopy => Described::new("confirm_key_copy", "encryption key"),
            Cmd::ForgetKeyCopy => Described::new("forget_key_copy", "encryption key"),
            // The copy stored elsewhere stops being enough.
            Cmd::ChangeKey => Described::new("change_key", "encryption key").destructive(),
            // The token is never part of what is written down.
            Cmd::AddRegistry { address, .. } => Described::new("add_registry", address),
            Cmd::RotateRegistry { address, .. } => Described::new("rotate_registry_token", address),
            Cmd::RemoveRegistry { address } => {
                Described::new("remove_registry", address).destructive()
            }
            Cmd::SetRule { rule, on } => {
                Described::new(if *on { "rule_on" } else { "rule_off" }, rule.name())
            }
            Cmd::SaveFreeze { name, when, .. } => Described::new(
                "save_freeze_window",
                format!("{name}: {}", when.audit_line()),
            ),
            Cmd::RemoveFreeze { id } => {
                Described::new("remove_freeze_window", format!("window {id}"))
            }
            Cmd::AddPasskey { name } => Described::new("add_passkey", name),
            Cmd::RemovePasskey { id } => {
                Described::new("remove_passkey", format!("passkey {id}")).destructive()
            }
            Cmd::SignOutLogin { id } => {
                Described::new("sign_out_session", format!("session {id}")).destructive()
            }
            Cmd::SignOutOthers => Described::new("sign_out_other_sessions", "").destructive(),
            Cmd::SetNotify { email, chat } => Described::new(
                "set_notifications",
                format!(
                    "email {}, chat {}",
                    if *email { "on" } else { "off" },
                    if *chat { "on" } else { "off" }
                ),
            ),
            Cmd::SetQuietHours { on, from, to } => Described::new(
                "set_quiet_hours",
                if *on {
                    format!("{from:02}:00 to {to:02}:00")
                } else {
                    "off".to_owned()
                },
            ),
            Cmd::SignOutCli => Described::new("sign_out_cli", "").destructive(),
            Cmd::Attempt => Described::new("sign_in_attempt", "passkey"),
        }
    }
}

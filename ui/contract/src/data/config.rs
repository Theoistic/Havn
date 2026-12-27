//! Per-app settings: variables, domains, scaling bounds, health checks, access.
//!
//! The rules for what a valid name, host or address looks like live here,
//! so the screens and the backend give the same answer.

use std::net::IpAddr;

use havn_types::Timestamp;
use serde::{Deserialize, Serialize};

use super::apps::{ProcessChange, command_problem};
use super::audit::Via;
use super::databases::{Kind, Part};
use super::deploys::brings_code;
use super::{Describe, Described, Outcome, Receipt, Refusal, Why};

mod processes;
mod volumes;

pub use processes::Changed;
pub use volumes::{DeletedVolume, VOLUME_GIB, Volume, mount_problem};

mod default_address;
mod dns;

pub use default_address::*;
pub use dns::*;

/// How long a revealed secret stays readable, in seconds.
pub const REVEALED_FOR_SECS: u64 = 30;
/// A certificate with fewer days left than this is called out.
pub const EXPIRY_WARNING_DAYS: i64 = 30;
/// The largest value a variable holds.
const MOST_VALUE_BYTES: usize = 32 * 1024;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Data {
    /// One entry per app that has settings; an app without one has the
    /// defaults of [`AppConfig::new`].
    pub apps: Vec<AppConfig>,
    /// The secret that was last asked for, readable for a short while.
    pub revealed: Option<Revealed>,
    /// Let's Encrypt has stopped issuing until then.
    pub rate_limited_until: Option<Timestamp>,
    /// Havn's own addresses that its proxy serves over https: the one
    /// people open it at, and that of object storage. They come from the
    /// server's settings and get certificates as an app's domains do. The
    /// wildcard over the apps' default addresses stands here too.
    #[serde(default)]
    pub own: Vec<Domain>,
    /// What that wildcard is proven with.
    #[serde(default)]
    pub own_dns: DnsCredential,
    /// Volumes that were deleted and are not gone yet.
    #[serde(default)]
    pub deleted_volumes: Vec<DeletedVolume>,
}

impl Data {
    /// Every domain that gets a certificate, what matters most first:
    /// Havn's own, the apps' domains, then the apps' default addresses.
    pub fn domains(&self) -> impl Iterator<Item = &Domain> {
        let of_apps = self.apps.iter().flat_map(|config| &config.domains);
        let addresses = self.apps.iter().flat_map(|config| &config.address);
        self.own.iter().chain(of_apps).chain(addresses)
    }

    pub fn domains_mut(&mut self) -> impl Iterator<Item = &mut Domain> {
        let of_apps = self.apps.iter_mut();
        let of_apps =
            of_apps.flat_map(|config| config.domains.iter_mut().chain(&mut config.address));
        self.own.iter_mut().chain(of_apps)
    }

    /// The domain `host` of `owner`: a domain or the default address of an
    /// app, or an address of Havn itself ([`HAVN`]). Or the refusal when
    /// there is none such.
    pub fn known_domain(&self, owner: &str, host: &str) -> Result<&Domain, Refusal> {
        let theirs = self.owner_of(host) == Some(owner);
        let mut domains = self.domains().filter(|_| theirs);
        domains
            .find(|domain| domain.host == host)
            .ok_or_else(|| no_domain(owner, host))
    }

    /// The domain `host` of `owner`, to change it.
    pub fn known_domain_mut(&mut self, owner: &str, host: &str) -> Result<&mut Domain, Refusal> {
        let theirs = self.owner_of(host) == Some(owner);
        let mut domains = self.domains_mut().filter(|_| theirs);
        domains
            .find(|domain| domain.host == host)
            .ok_or_else(|| no_domain(owner, host))
    }

    pub fn of(&self, app: &str) -> Option<&AppConfig> {
        self.apps.iter().find(|config| config.app == app)
    }

    /// A copy of the settings of `app`, or of the defaults.
    pub fn get(&self, app: &str) -> AppConfig {
        self.of(app).cloned().unwrap_or_else(|| AppConfig::new(app))
    }

    /// The settings of `app`, to change them; the defaults if it never
    /// changed any.
    pub fn of_mut(&mut self, app: &str) -> &mut AppConfig {
        let apps = &mut self.apps;
        let index = match apps.iter().position(|config| config.app == app) {
            Some(index) => index,
            None => {
                apps.push(AppConfig::new(app));
                apps.len() - 1
            }
        };
        &mut apps[index]
    }

    /// What a deploy of `app` from `source` that begins now runs before
    /// anything goes live. Empty for nothing.
    pub fn release_command(&self, app: &str, source: &str) -> String {
        let config = self.of(app).filter(|_| brings_code(source));
        config.map_or_else(String::new, |config| config.release_command.clone())
    }

    /// Whether a deploy of `app` stops the old containers before the new
    /// ones start.
    pub fn stops_first(&self, app: &str) -> bool {
        self.of(app).is_some_and(|config| config.stop_first)
    }

    /// Refuses `host` as a new domain of `app`: it is none, or some app has
    /// it. `suffix` is what the default addresses end in.
    pub fn check_new_domain(&self, app: &str, host: &str, suffix: &str) -> Result<(), Refusal> {
        if let Some(problem) = host_problem(host, suffix) {
            return Refusal::err(Why::Invalid, problem);
        }
        match self.owner_of(host) {
            None => Ok(()),
            Some(owner) if owner == app => Refusal::err(
                Why::Conflict,
                format!("{host} is already a domain of {app}."),
            ),
            Some(HAVN) => Refusal::err(
                Why::Conflict,
                format!("{host} is Havn's own address. Give the app another one."),
            ),
            Some(owner) => Refusal::err(
                Why::Conflict,
                format!("{host} belongs to {owner}. Remove it there first."),
            ),
        }
    }

    /// The app that has `host` among its domains or as its default
    /// address, or Havn itself.
    pub fn owner_of(&self, host: &str) -> Option<&str> {
        let is_it = |domain: &Domain| domain.host == host;
        let mut apps = self.apps.iter();
        apps.find(|config| config.domains.iter().chain(&config.address).any(is_it))
            .map(|config| config.app.as_str())
            .or_else(|| self.own.iter().any(is_it).then_some(HAVN))
    }
}

fn no_domain(owner: &str, host: &str) -> Refusal {
    let what = if owner == HAVN {
        "an address"
    } else {
        "a domain"
    };
    Refusal::new(
        Why::Missing,
        format!("{host} is not {what} of {owner} (any more)."),
    )
}

/// Whose Havn's own addresses are. No app can be called this: names are in
/// lower case.
pub const HAVN: &str = "Havn";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Revealed {
    pub app: String,
    pub name: String,
    pub value: String,
    pub until: Timestamp,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AppConfig {
    pub app: String,
    /// What the running release uses.
    pub variables: Vec<Variable>,
    /// Changes saved by anyone and not released yet.
    pub staged: Vec<Staged>,
    /// Counts up with every change to `staged`. A release names the count
    /// it saw, so two people never release over each other unknowingly.
    pub staged_rev: u32,
    /// Changes on their way to going live with a deploy.
    pub releasing: Option<Releasing>,
    /// The last release of changes that did not go live.
    pub failed: Option<FailedRelease>,
    pub domains: Vec<Domain>,
    /// Its default address, once it is or can be served over https
    /// ([`Data::arrange_default_addresses`]).
    #[serde(default)]
    pub address: Option<Domain>,
    pub redirects: Vec<Redirect>,
    pub dns: DnsCredential,
    /// The last change of a process that did not go live, and why.
    #[serde(default)]
    pub process_failed: Option<(ProcessChange, FailedRelease)>,
    /// Processes whose advice the advisor applies without asking.
    pub advisor_applies: Vec<String>,
    pub health: Health,
    pub volumes: Vec<Volume>,
    pub access: Access,
    /// Runs once with each deploy that brings new code, before anything
    /// goes live. Empty for none.
    #[serde(default)]
    pub release_command: String,
    /// Each deploy stops the old containers before the new ones start, for
    /// a program that locks its files ([`super::deploys::stop_first`]).
    #[serde(default)]
    pub stop_first: bool,
    /// The entry of the marketplace it was installed from
    /// ([`super::market::Item::id`]).
    #[serde(default)]
    pub market: Option<String>,
    /// Variables it gets from its databases besides the address of each.
    #[serde(default)]
    pub from_database: Vec<FromDatabase>,
}

/// A variable that holds something of the database of this kind an app is
/// linked to, for a program that wants it apart or under a name of its own.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FromDatabase {
    pub name: String,
    pub kind: Kind,
    pub part: Part,
}

impl AppConfig {
    pub fn new(app: &str) -> Self {
        Self {
            app: app.to_owned(),
            variables: Vec::new(),
            staged: Vec::new(),
            staged_rev: 0,
            releasing: None,
            failed: None,
            domains: Vec::new(),
            address: None,
            redirects: Vec::new(),
            dns: DnsCredential::None,
            process_failed: None,
            advisor_applies: Vec::new(),
            health: Health::default(),
            volumes: Vec::new(),
            access: Access::Public,
            release_command: String::new(),
            stop_first: false,
            market: None,
            from_database: Vec::new(),
        }
    }

    /// Runs `command` as the release command from now on, or nothing when it
    /// is empty.
    pub fn set_release_command(&mut self, command: &str) -> Outcome {
        let command = command.trim();
        if let Some(problem) = command_problem(command) {
            return Err(Refusal::new(Why::Invalid, problem));
        }
        if self.release_command == command {
            return Ok(Receipt::note("Nothing changed."));
        }
        command.clone_into(&mut self.release_command);
        Ok(Receipt::note(if command.is_empty() {
            "Removed. From the next deploy on, new code goes live without a release command."
        } else {
            "Saved. From the next deploy on, it runs once with each deploy that brings new code, before anything goes live."
        }))
    }

    /// Whether each deploy stops the old containers before the new ones
    /// start, from the next one on.
    pub fn set_stop_first(&mut self, on: bool) -> Outcome {
        if self.stop_first == on {
            return Ok(Receipt::note("Nothing changed."));
        }
        self.stop_first = on;
        Ok(Receipt::note(if on {
            "Saved. From the next deploy on, the old containers stop before the new ones start."
        } else {
            "Saved. From the next deploy on, the new containers start beside the old ones."
        }))
    }

    pub fn variable(&self, name: &str) -> Option<&Variable> {
        self.variables.iter().find(|variable| variable.name == name)
    }

    pub fn staged(&self, name: &str) -> Option<&Staged> {
        self.staged
            .iter()
            .find(|staged| staged.change.name() == name)
    }

    /// What the release under way does with the variable `name`, if anything.
    pub fn coming(&self, name: &str) -> Option<&Change> {
        let releasing = self.releasing.iter().flat_map(|release| &release.changes);
        let mut changes = releasing.map(|staged| &staged.change);
        changes.find(|change| change.name() == name)
    }

    /// Whether a new value of `name` is kept as a secret, when nobody says
    /// so: what is there stays what it is, and a new one goes by its name.
    pub fn is_kept_secret(&self, name: &str) -> bool {
        let staged = self.staged(name).map(|staged| &staged.change);
        for change in [staged, self.coming(name)] {
            if let Some(Change::Set { secret, .. }) = change {
                return *secret;
            }
        }
        self.variable(name)
            .map_or_else(|| looks_secret(name), |live| live.secret)
    }

    /// Refuses a `change` that cannot be saved for this app.
    pub fn check_change(&self, change: &Change) -> Result<(), Refusal> {
        let name = change.name();
        if let Some(problem) = variable_name_problem(name) {
            let shown: String = name.chars().take(40).collect();
            return Err(Refusal::new(
                Why::Invalid,
                format!("\"{shown}\": {problem}"),
            ));
        }
        if let Some(reason) = self
            .variable(name)
            .and_then(|variable| variable.managed.as_ref())
        {
            return Err(Refusal::new(
                Why::Refused,
                format!("{name} cannot be changed here. {reason}"),
            ));
        }
        match change {
            Change::Set { value, secret, .. } => {
                if *secret && value.is_empty() {
                    return Err(Refusal::new(
                        Why::Invalid,
                        format!(
                            "{name}: a secret with no value protects nothing. Remove it instead."
                        ),
                    ));
                }
                if value.len() > MOST_VALUE_BYTES {
                    return Err(Refusal::new(
                        Why::Invalid,
                        format!("{name}: a value holds at most 32 KiB."),
                    ));
                }
            }
            Change::Remove { .. } => {
                let is_known = self.variable(name).is_some()
                    || self.staged(name).is_some()
                    || self.coming(name).is_some();
                if !is_known {
                    return Err(Refusal::new(
                        Why::Missing,
                        format!("There is no variable called {name} (any more)."),
                    ));
                }
            }
        }
        Ok(())
    }

    /// Whether `change` leaves things as they are, or as they will be once
    /// the release under way is live: it takes back a variable that was only
    /// pending, or sets the value it has.
    pub fn is_pointless(&self, change: &Change) -> bool {
        if let Some(coming) = self.coming(change.name()) {
            // Of a secret nobody can tell: its value is not in here.
            return coming == change && !matches!(change, Change::Set { secret: true, .. });
        }
        match (change, self.variable(change.name())) {
            (Change::Remove { .. }, None) => true,
            (Change::Set { value, secret, .. }, Some(live)) => {
                !secret && !live.secret && live.value == *value
            }
            _ => false,
        }
    }

    /// The release with `changes` never went live: they are pending again,
    /// behind anything saved for the same variable since. What was saved only
    /// to undo one of them has nothing to do any more.
    pub fn pending_again(&mut self, changes: Vec<Staged>) {
        for staged in changes.into_iter().rev() {
            if self.staged(staged.change.name()).is_none() {
                self.staged.insert(0, staged);
            }
        }
        let mut staged = std::mem::take(&mut self.staged);
        staged.retain(|staged| !self.is_pointless(&staged.change));
        self.staged = staged;
        self.staged_rev += 1;
    }

    /// Refuses to release what is pending unless something is, and it is
    /// what `me` acted on: the changes counted `seen`.
    pub fn check_release(&self, seen: u32, me: &str, now: Timestamp) -> Result<(), Refusal> {
        if self.staged.is_empty() {
            return Refusal::err(
                Why::Invalid,
                format!("Nothing is pending for {}.", self.app),
            );
        }
        if self.staged_rev != seen {
            let what = self.others_text(me, now).unwrap_or_else(|| {
                "The pending changes were changed while you were looking".to_owned()
            });
            return Refusal::err(Why::Conflict, format!("{what}. Nothing was released."));
        }
        Ok(())
    }

    /// Refuses to show the value of `name` unless it is a secret.
    pub fn check_reveal(&self, name: &str) -> Result<(), Refusal> {
        match self.variable(name) {
            None => Refusal::err(
                Why::Missing,
                format!("{} has no variable called {name}.", self.app),
            ),
            Some(variable) if !variable.secret => Refusal::err(
                Why::Invalid,
                format!("{name} is not a secret: its value is already shown."),
            ),
            Some(_) => Ok(()),
        }
    }

    /// Pending changes made by anyone but `me`.
    pub fn theirs<'a>(&'a self, me: &'a str) -> impl Iterator<Item = &'a Staged> {
        self.staged.iter().filter(move |staged| staged.by != me)
    }

    /// What other people did to the pending changes: `Marin J. changed
    /// LOG_LEVEL 20 seconds ago`. `None` when nothing pending is theirs.
    pub fn others_text(&self, me: &str, now: Timestamp) -> Option<String> {
        let theirs: Vec<String> = self
            .theirs(me)
            .map(|staged| {
                let through = match staged.via {
                    Via::WebUi => String::new(),
                    other => format!(" through the {}", other.label()),
                };
                let over = match &staged.replaced {
                    Some(whose) if whose == me => ", replacing your pending change to it",
                    _ => "",
                };
                format!(
                    "{} changed {}{through} {}{over}",
                    staged.by,
                    staged.change.name(),
                    fine_ago(now, staged.at)
                )
            })
            .collect();
        (!theirs.is_empty()).then(|| theirs.join("; "))
    }

    pub fn domain(&self, host: &str) -> Option<&Domain> {
        self.domains.iter().find(|domain| domain.host == host)
    }

    /// The domain `host`, or the refusal when it is not one of the app.
    pub fn known_domain(&self, host: &str) -> Result<&Domain, Refusal> {
        self.domain(host).ok_or_else(|| no_domain(&self.app, host))
    }

    pub fn redirect_from(&self, host: &str) -> Option<&Redirect> {
        self.redirects.iter().find(|redirect| redirect.from == host)
    }

    /// Refuses to send the visitors of `from` on to `to` unless both are
    /// the app's (`fallback` is the address it always has) and nobody is
    /// sent on twice.
    pub fn check_redirect(&self, from: &str, to: &str, fallback: &str) -> Result<(), Refusal> {
        self.known_domain(from)?;
        if to != fallback {
            self.known_domain(to)?;
        }
        if from == to {
            return Refusal::err(Why::Invalid, "A domain cannot redirect to itself.");
        }
        if to.starts_with("*.") {
            return Refusal::err(
                Why::Invalid,
                format!("{to} is a wildcard, not one address visitors can be sent to."),
            );
        }
        if let Some(Redirect { to: already, .. }) = self.redirect_from(from) {
            return Refusal::err(
                Why::Conflict,
                format!("{from} already redirects to {already}. Remove that redirect first."),
            );
        }
        if let Some(Redirect { to: onward, .. }) = self.redirect_from(to) {
            return Refusal::err(
                Why::Refused,
                format!("{to} itself redirects to {onward}. Point {from} at {onward} directly."),
            );
        }
        if let Some(inbound) = self.redirects.iter().find(|redirect| redirect.to == from) {
            return Refusal::err(
                Why::Refused,
                format!(
                    "{} redirects to {from}. Visitors would be sent on twice: change that redirect first.",
                    inbound.from
                ),
            );
        }
        Ok(())
    }
}

// ---- variables ----

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Variable {
    pub name: String,
    /// Empty for a secret: the server keeps those to itself.
    pub value: String,
    pub secret: bool,
    /// Set when Havn writes this variable itself, with the reason. Such a
    /// variable cannot be changed here.
    pub managed: Option<String>,
    pub changed_by: String,
    pub changed_at: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Change {
    Set {
        name: String,
        value: String,
        secret: bool,
    },
    Remove {
        name: String,
    },
}

impl Change {
    pub fn name(&self) -> &str {
        match self {
            Change::Set { name, .. } | Change::Remove { name } => name,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Staged {
    pub change: Change,
    pub by: String,
    pub via: Via,
    pub at: Timestamp,
    /// Whose pending change to the same variable this one took the place of.
    pub replaced: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Releasing {
    pub deploy: u32,
    pub release: u32,
    pub changes: Vec<Staged>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FailedRelease {
    pub deploy: u32,
    pub reason: String,
}

/// `20 seconds ago`, `8 min ago`: finer than screens need elsewhere,
/// because who changed something just now is the whole point.
pub fn fine_ago(now: Timestamp, then: Timestamp) -> String {
    match now.duration_since(then).as_secs() {
        seconds if seconds < 5 => "just now".to_owned(),
        seconds if seconds < 60 => format!("{seconds} seconds ago"),
        _ => crate::clock::ago(now, then),
    }
}

/// Names Havn sets for every app.
pub const RESERVED: [&str; 1] = ["PORT"];

/// What is wrong with `name` as the name of a variable, if anything.
pub fn variable_name_problem(name: &str) -> Option<String> {
    if name.is_empty() {
        Some("A variable needs a name.".to_owned())
    } else if name.len() > 64 {
        Some("At most 64 characters.".to_owned())
    } else if name.starts_with(|c: char| c.is_ascii_digit()) {
        Some("A name cannot start with a digit.".to_owned())
    } else if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        Some("Letters, digits and underscores only.".to_owned())
    } else if RESERVED.contains(&name) || name.starts_with("HAVN_") {
        Some(format!("{name} is set by Havn itself."))
    } else {
        None
    }
}

/// Whether a name looks like it holds something to hide.
pub fn looks_secret(name: &str) -> bool {
    let name = name.to_uppercase();
    [
        "SECRET",
        "TOKEN",
        "PASSWORD",
        "PASSWD",
        "KEY",
        "DSN",
        "CREDENTIAL",
    ]
    .iter()
    .any(|word| name.contains(word))
}

/// One line of pasted `.env` text, read.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum EnvLine {
    Set {
        line: usize,
        name: String,
        value: String,
    },
    Problem {
        line: usize,
        text: String,
        why: String,
    },
}

/// Reads `.env` text as docker compose and dotenv do: `NAME=value` per line,
/// `export` allowed in front, quotes around the value dropped, blank lines
/// and `#` comments skipped. Between quotes a value may have several lines.
/// A name given twice keeps its last value.
pub fn parse_env(text: &str) -> Vec<EnvLine> {
    let mut lines: Vec<EnvLine> = Vec::new();
    let mut rest = (1..).zip(text.lines());
    while let Some((line, raw)) = rest.next() {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let shown: String = trimmed.chars().take(40).collect();
        let body = raw.trim_start();
        let body = body.strip_prefix("export ").unwrap_or(body);
        let Some((name, value)) = body.split_once('=') else {
            lines.push(EnvLine::Problem {
                line,
                text: shown,
                why: "There is no = between a name and a value.".to_owned(),
            });
            continue;
        };
        let name = name.trim();
        // Read first: the other lines of a value that is left out are too.
        let value = unquoted(value, &mut rest);
        let value = variable_name_problem(name).map_or(value, Err);
        let value = match value {
            Ok(value) => value,
            Err(why) => {
                lines.push(EnvLine::Problem {
                    line,
                    text: shown,
                    why,
                });
                continue;
            }
        };
        lines.retain(|earlier| !matches!(earlier, EnvLine::Set { name: seen, .. } if seen == name));
        lines.push(EnvLine::Set {
            line,
            name: name.to_owned(),
            value,
        });
    }
    lines
}

/// The value `written` behind a `=`, without the quotes around it and without
/// a comment behind it. While the quotes are not closed it goes on with the
/// lines of `rest`, as in a private key.
fn unquoted<'a>(
    written: &str,
    rest: &mut impl Iterator<Item = (usize, &'a str)>,
) -> Result<String, String> {
    let is_all = |behind: &str| behind.trim().is_empty() || behind.trim().starts_with('#');
    // What it is without quotes around it.
    let plain = written.split(" #").next().unwrap_or_default().trim();
    let Some(quote) = plain.chars().next().filter(|c| ['"', '\''].contains(c)) else {
        return Ok(plain.to_owned());
    };
    let mut value = String::new();
    if let Some(behind) = up_to(quote, &written.trim_start()[1..], &mut value) {
        if !is_all(behind) {
            // The quotes in `"{"a": 1}"` are part of it, but for the outer two.
            // What stands between those may look like a comment, and a
            // comment may end in a quote.
            let mut wholes = [plain, written.trim()].into_iter();
            let inside = wholes.find_map(|whole| whole[1..].strip_suffix(quote));
            value = inside.unwrap_or(plain).to_owned();
        }
        return Ok(value);
    }
    for (line, text) in rest {
        value.push('\n');
        return match up_to(quote, text, &mut value) {
            None => continue,
            Some(behind) if is_all(behind) => Ok(value),
            Some(_) => Err(format!(
                "Its quotes close on line {line}, and more follows them there."
            )),
        };
    }
    Err("The quote its value begins with is never closed, so nothing after it was read.".to_owned())
}

/// Adds what `text` has before the closing `quote` to `value`, and answers
/// what is behind it; `None` when it is not closed there. In double quotes
/// `\n` is a line break, and `\"` and the like stand for the character.
fn up_to<'a>(quote: char, text: &'a str, value: &mut String) -> Option<&'a str> {
    let is_double = quote == '"';
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == quote {
            return Some(chars.as_str());
        }
        if c != '\\' {
            value.push(c);
            continue;
        }
        match chars.next() {
            Some('n') if is_double => value.push('\n'),
            Some('r') if is_double => value.push('\r'),
            Some('t') if is_double => value.push('\t'),
            Some(c @ ('\\' | '$')) if is_double => value.push(c),
            Some(c) if c == quote => value.push(c),
            other => {
                value.push('\\');
                value.extend(other);
            }
        }
    }
    None
}

// ---- domains ----

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum DomainState {
    /// Waiting to see the domain point at the cluster.
    CheckingDns {
        since: Timestamp,
    },
    /// It answers with another address.
    PointsElsewhere {
        found: String,
        checked: Timestamp,
    },
    /// A wildcard, and no DNS provider credential to prove it with.
    NeedsCredential,
    CredentialRejected,
    /// The name is right; its first certificate is on the way.
    Issuing {
        since: Timestamp,
        /// The last attempt failed, and when the next one is.
        #[serde(default)]
        failing: Option<Failing>,
    },
    Serving,
    /// A default address that the wildcard over all of them covers: it
    /// needs no certificate of its own.
    Covered,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Failing {
    pub since: Timestamp,
    pub reason: String,
    pub next_try: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Cert {
    None,
    /// Issued and renewed by Havn.
    LetsEncrypt {
        expires: Timestamp,
        failing: Option<Failing>,
    },
    /// Uploaded by a person. Havn does not renew it.
    Own {
        issuer: String,
        expires: Timestamp,
    },
}

impl Cert {
    pub fn expires(&self) -> Option<Timestamp> {
        match self {
            Cert::None => None,
            Cert::LetsEncrypt { expires, .. } | Cert::Own { expires, .. } => Some(*expires),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Domain {
    pub host: String,
    pub added: Timestamp,
    pub state: DomainState,
    pub cert: Cert,
    /// Let's Encrypt was asked to take over from an uploaded certificate,
    /// which stays in use until the new one arrives.
    pub switching: bool,
    /// The last attempt to take over failed, and when the next one is.
    #[serde(default)]
    pub switch_failing: Option<Failing>,
    /// Plain http visitors are sent on to https while the name has a
    /// certificate. On unless switched off.
    #[serde(default = "on")]
    pub to_https: bool,
}

fn on() -> bool {
    true
}

impl Domain {
    /// One that was just added.
    pub fn new(host: impl Into<String>, added: Timestamp, state: DomainState) -> Self {
        Self {
            host: host.into(),
            added,
            state,
            cert: Cert::None,
            switching: false,
            switch_failing: None,
            to_https: true,
        }
    }

    pub fn is_wildcard(&self) -> bool {
        self.host.starts_with("*.")
    }

    /// Why Let's Encrypt last refused to renew its certificate, or to take
    /// over from an uploaded one, while that still stands.
    pub fn last_failure(&self) -> Option<&Failing> {
        match &self.cert {
            Cert::LetsEncrypt { failing, .. } => failing.as_ref(),
            _ => self.switch_failing.as_ref(),
        }
    }
}

/// Visitors of `from` are sent on to `to`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Redirect {
    pub from: String,
    pub to: String,
}

/// Tidies what was typed as a host name: no spaces, lower case.
pub fn clean_host(typed: &str) -> String {
    typed.trim().to_lowercase()
}

/// What is wrong with `host` as a domain name, if anything. Expects it
/// cleaned by [`clean_host`]. Names under the installation's `suffix` are
/// Havn's to give out.
pub fn host_problem(host: &str, suffix: &str) -> Option<String> {
    if host.is_empty() {
        return Some("Type a domain name, such as booking.example.com.".to_owned());
    }
    if host.contains("://") || host.contains('/') {
        return Some("Only the name: leave out https:// and anything after the name.".to_owned());
    }
    if host.len() > 253 {
        return Some("A domain name has at most 253 characters.".to_owned());
    }
    let name = host.strip_prefix("*.").unwrap_or(host);
    if name.contains('*') {
        return Some("A wildcard can only be the first part, as in *.example.com.".to_owned());
    }
    let labels: Vec<&str> = name.split('.').collect();
    if labels.len() < 2 {
        return Some("A domain name has at least two parts, as in example.com.".to_owned());
    }
    for label in &labels {
        let fine = !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if !fine {
            return Some(
                "Each part between the dots is 1 to 63 letters, digits or dashes, and does not start or end with a dash."
                    .to_owned(),
            );
        }
    }
    if labels
        .last()
        .is_some_and(|last| last.chars().all(|c| c.is_ascii_digit()))
    {
        return Some("That is an address, not a name. A certificate needs a name.".to_owned());
    }
    if name == suffix || name.ends_with(&format!(".{suffix}")) {
        return Some(format!(
            "Names under {suffix} are given out by Havn and cannot be added."
        ));
    }
    None
}

// ---- how it runs ----

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Health {
    /// The path asked of every replica.
    pub path: String,
    /// Seconds between two checks.
    pub interval: u32,
    /// Seconds a check may take.
    pub timeout: u32,
    /// Failed checks in a row of a new replica before its deploy fails. One
    /// that serves is taken out at the first.
    pub failures: u32,
    /// Seconds a replica gets to finish its requests when it is stopped.
    pub grace: u32,
}

impl Default for Health {
    fn default() -> Self {
        Self {
            path: "/".to_owned(),
            interval: 10,
            timeout: 3,
            failures: 3,
            grace: 30,
        }
    }
}

impl Health {
    /// What is wrong with these settings, by field: path, interval,
    /// timeout, failures, grace.
    pub fn problems(&self) -> [Option<String>; 5] {
        let path = if !self.path.starts_with('/') {
            Some("A path starts with /.".to_owned())
        } else if self.path.len() > 200
            || self
                .path
                .chars()
                .any(|c| c.is_whitespace() || c.is_control())
        {
            Some("At most 200 characters, without spaces.".to_owned())
        } else {
            None
        };
        let within = |value: u32, low: u32, high: u32, unit: &str| {
            (value < low || value > high).then(|| format!("Between {low} and {high} {unit}."))
        };
        let timeout = within(self.timeout, 1, 60, "seconds").or_else(|| {
            (self.timeout >= self.interval)
                .then(|| "Shorter than the time between checks, or checks pile up.".to_owned())
        });
        [
            path,
            within(self.interval, 2, 300, "seconds"),
            timeout,
            within(self.failures, 1, 10, "checks"),
            within(self.grace, 0, 600, "seconds"),
        ]
    }

    pub fn is_valid(&self) -> bool {
        self.problems().iter().all(Option::is_none)
    }
}

/// Who can reach an app's web address.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Access {
    Public,
    /// Only people who can sign in to Havn.
    SignIn,
    /// Only these addresses or ranges.
    Addresses(Vec<String>),
}

/// What is wrong with one line of an address list: `203.0.113.7` or
/// `10.0.0.0/8`, and the same of IPv6.
pub fn address_problem(line: &str) -> Option<String> {
    let (address, prefix) = match line.split_once('/') {
        Some((address, prefix)) => (address, Some(prefix)),
        None => (line, None),
    };
    let Ok(address) = address.parse::<IpAddr>() else {
        return Some(format!(
            "\"{}\" is not an address like 203.0.113.7 or 2001:db8::7.",
            shorten(line)
        ));
    };
    let most = if address.is_ipv4() { 32 } else { 128 };
    match prefix.map(str::parse::<u8>) {
        None => None,
        Some(Ok(bits)) if bits <= most => None,
        Some(_) => Some(format!(
            "\"{}\": after the / comes a number from 0 to {most}.",
            shorten(line)
        )),
    }
}

fn shorten(text: &str) -> String {
    let short: String = text.chars().take(24).collect();
    if short.len() < text.len() {
        format!("{short}…")
    } else {
        short
    }
}

/// Reads an address list, one per line or separated by commas. Returns
/// the addresses, or what is wrong with the first line that is not one.
pub fn parse_addresses(text: &str) -> Result<Vec<String>, String> {
    let mut addresses: Vec<String> = Vec::new();
    for line in text
        .split(['\n', ','])
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        if let Some(problem) = address_problem(line) {
            return Err(problem);
        }
        if !addresses.iter().any(|known| known == line) {
            addresses.push(line.to_owned());
        }
    }
    if addresses.is_empty() {
        return Err(
            "With no address on the list nobody could reach the app. Add at least one.".to_owned(),
        );
    }
    Ok(addresses)
}

// ---- commands ----

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Cmd {
    /// Save changes to variables as pending.
    Stage {
        app: String,
        changes: Vec<Change>,
    },
    /// Take one pending change back.
    Unstage {
        app: String,
        name: String,
    },
    /// Take back every pending change that is one's own.
    DropMine {
        app: String,
    },
    /// Make a release with everything pending. `seen` is the count of
    /// [`AppConfig::staged_rev`] the person acted on.
    Release {
        app: String,
        seen: u32,
    },
    /// Show a secret's value for a short while.
    Reveal {
        app: String,
        name: String,
    },

    AddDomain {
        app: String,
        host: String,
    },
    RemoveDomain {
        app: String,
        host: String,
    },
    /// Look at the domain's DNS again now.
    CheckDomain {
        app: String,
        host: String,
    },
    /// Try to renew the domain's certificate now.
    Renew {
        app: String,
        host: String,
    },
    AddRedirect {
        app: String,
        from: String,
        to: String,
    },
    RemoveRedirect {
        app: String,
        from: String,
    },
    /// What Havn proves the wildcards of `app` with; those over the
    /// default addresses when `app` is [`HAVN`].
    SetDnsCredential {
        app: String,
        provider: String,
        token: String,
    },
    RemoveDnsCredential {
        app: String,
    },
    UploadCertificate {
        app: String,
        host: String,
        certificate: String,
        key: String,
    },
    /// Drop an uploaded certificate and let Havn issue one.
    UseLetsEncrypt {
        app: String,
        host: String,
    },
    /// Whether plain http visitors of the domain are sent on to https.
    SetToHttps {
        app: String,
        host: String,
        on: bool,
    },

    /// Bounds and limits of one process. CPU in thousandths of a core.
    SetProcess {
        app: String,
        process: String,
        min: u32,
        max: u32,
        cpu_millis: u32,
        memory_mib: u64,
    },
    /// Give the app another process, which works in the background.
    AddProcess {
        app: String,
        process: String,
        command: String,
    },
    /// What a process runs. Empty for the image's own command.
    SetCommand {
        app: String,
        process: String,
        command: String,
    },
    RemoveProcess {
        app: String,
        process: String,
    },
    SetAdvisorApplies {
        app: String,
        process: String,
        on: bool,
    },
    SetHealth {
        app: String,
        health: Health,
    },
    AddVolume {
        app: String,
        process: String,
        mount: String,
        size_gib: u32,
    },
    RemoveVolume {
        app: String,
        name: String,
    },
    SetAccess {
        app: String,
        access: Access,
    },
    /// What runs once before new code goes live. Empty for nothing.
    SetReleaseCommand {
        app: String,
        command: String,
    },
    /// Whether a deploy stops the old containers before the new ones start.
    SetStopFirst {
        app: String,
        on: bool,
    },
}

impl Describe for Cmd {
    fn describe(&self) -> Described {
        match self {
            Cmd::Stage { app, changes } => {
                let names: Vec<&str> = changes.iter().map(Change::name).collect();
                Described::new("stage_variables", format!("{app}: {}", names.join(", ")))
            }
            Cmd::Unstage { app, name } => {
                Described::new("unstage_variable", format!("{app}: {name}"))
            }
            Cmd::DropMine { app } => Described::new("unstage_variables", app),
            Cmd::Release { app, .. } => Described::new("release_variables", app).destructive(),
            Cmd::Reveal { app, name } => Described::new("reveal_secret", format!("{app}: {name}")),
            Cmd::AddDomain { app, host } => Described::new("add_domain", format!("{app}: {host}")),
            Cmd::RemoveDomain { app, host } => {
                Described::new("remove_domain", format!("{app}: {host}")).destructive()
            }
            Cmd::CheckDomain { app, host } => {
                Described::new("check_domain", format!("{app}: {host}")).reading()
            }
            Cmd::Renew { app, host } => {
                Described::new("renew_certificate", format!("{app}: {host}"))
            }
            Cmd::AddRedirect { app, from, to } => {
                Described::new("add_redirect", format!("{app}: {from} to {to}"))
            }
            Cmd::RemoveRedirect { app, from } => {
                Described::new("remove_redirect", format!("{app}: {from}"))
            }
            // The token is never written anywhere a person can read it.
            Cmd::SetDnsCredential { app, provider, .. } => {
                Described::new("set_dns_credential", format!("{app}: {provider}"))
            }
            Cmd::RemoveDnsCredential { app } => {
                Described::new("remove_dns_credential", app).destructive()
            }
            Cmd::UploadCertificate { app, host, .. } => {
                Described::new("upload_certificate", format!("{app}: {host}"))
            }
            Cmd::UseLetsEncrypt { app, host } => {
                Described::new("use_lets_encrypt", format!("{app}: {host}")).destructive()
            }
            Cmd::SetToHttps { app, host, on } => Described::new(
                "set_https_redirect",
                format!("{app}: {host} {}", if *on { "on" } else { "off" }),
            ),
            Cmd::SetProcess {
                app,
                process,
                min,
                max,
                cpu_millis,
                memory_mib,
            } => Described::new(
                "set_process",
                format!(
                    "{app} / {process}: {min} to {max} replicas, {cpu_millis} mCPU, {memory_mib} MiB"
                ),
            ),
            // What a process runs can have a password in it, and the audit
            // log is kept for good.
            Cmd::AddProcess { app, process, .. } => {
                Described::new("add_process", format!("{app} / {process}"))
            }
            Cmd::SetCommand { app, process, .. } => {
                Described::new("set_command", format!("{app} / {process}"))
            }
            Cmd::RemoveProcess { app, process } => {
                Described::new("remove_process", format!("{app} / {process}")).destructive()
            }
            Cmd::SetAdvisorApplies { app, process, on } => Described::new(
                if *on {
                    "advisor_applies_on"
                } else {
                    "advisor_applies_off"
                },
                format!("{app} / {process}"),
            ),
            Cmd::SetHealth { app, .. } => Described::new("set_health_check", app),
            Cmd::AddVolume {
                app,
                process,
                mount,
                ..
            } => Described::new("add_volume", format!("{app} / {process}: {mount}")),
            Cmd::RemoveVolume { app, name } => {
                Described::new("remove_volume", format!("{app}: {name}")).destructive()
            }
            Cmd::SetAccess { app, access } => Described::new(
                "set_access",
                format!(
                    "{app}: {}",
                    match access {
                        Access::Public => "public".to_owned(),
                        Access::SignIn => "Havn sign-in".to_owned(),
                        Access::Addresses(list) => format!("{} addresses", list.len()),
                    }
                ),
            )
            .destructive(),
            Cmd::SetReleaseCommand { app, command } => Described::new(
                "set_release_command",
                match command.trim() {
                    "" => format!("{app}: none"),
                    _ => app.clone(),
                },
            ),
            Cmd::SetStopFirst { app, on } => Described::new(
                "set_stop_first",
                format!("{app}: {}", if *on { "on" } else { "off" }),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variable_names() {
        for good in ["LOG_LEVEL", "http_proxy", "_X", "A1"] {
            assert_eq!(variable_name_problem(good), None, "{good}");
        }
        for bad in [
            "",
            "1UP",
            "WITH SPACE",
            "DASH-ED",
            "PORT",
            "HAVN_RELEASE",
            "É",
        ] {
            assert!(variable_name_problem(bad).is_some(), "{bad}");
        }
        assert!(variable_name_problem(&"X".repeat(65)).is_some());
    }

    #[test]
    fn a_variable_stays_the_secret_it_is_and_a_new_one_goes_by_its_name() {
        let mut config = AppConfig::new("shop");
        assert!(config.is_kept_secret("API_KEY"));
        assert!(!config.is_kept_secret("LOG_LEVEL"));

        let live = |name: &str, secret| Variable {
            name: name.to_owned(),
            value: String::new(),
            secret,
            managed: None,
            changed_by: "Tóra S.".to_owned(),
            changed_at: Timestamp::from_millis(0),
        };
        config.variables = vec![live("TOKEN_TTL", false), live("SIGNATURE", true)];
        assert!(!config.is_kept_secret("TOKEN_TTL"));
        assert!(config.is_kept_secret("SIGNATURE"));

        // What someone saved since counts for more.
        config.staged.push(Staged {
            change: Change::Set {
                name: "TOKEN_TTL".to_owned(),
                value: String::new(),
                secret: true,
            },
            by: "Tóra S.".to_owned(),
            via: Via::WebUi,
            at: Timestamp::from_millis(0),
            replaced: None,
        });
        assert!(config.is_kept_secret("TOKEN_TTL"));

        // The same goes for what is being released, and may be new.
        let mut change = config.staged.remove(0);
        change.change = Change::Set {
            name: "SEED".to_owned(),
            value: String::new(),
            secret: true,
        };
        config.releasing = Some(Releasing {
            deploy: 1,
            release: 2,
            changes: vec![change],
        });
        assert!(config.is_kept_secret("SEED"));
        let name = "SEED".to_owned();
        assert_eq!(config.check_change(&Change::Remove { name }), Ok(()));
    }

    #[test]
    fn env_text_is_read_line_by_line() {
        let read = parse_env(
            "# comment\n\nA=1\nexport B = \"two words\"\nnonsense\n9X=1\nA='again'\nEMPTY=\n",
        );
        assert_eq!(
            read,
            vec![
                EnvLine::Set {
                    line: 4,
                    name: "B".into(),
                    value: "two words".into()
                },
                EnvLine::Problem {
                    line: 5,
                    text: "nonsense".into(),
                    why: "There is no = between a name and a value.".into()
                },
                EnvLine::Problem {
                    line: 6,
                    text: "9X=1".into(),
                    why: "A name cannot start with a digit.".into()
                },
                EnvLine::Set {
                    line: 7,
                    name: "A".into(),
                    value: "again".into()
                },
                EnvLine::Set {
                    line: 8,
                    name: "EMPTY".into(),
                    value: String::new()
                },
            ]
        );
        assert!(parse_env("").is_empty());
        assert_eq!(
            parse_env("A=b=c"),
            vec![EnvLine::Set {
                line: 1,
                name: "A".into(),
                value: "b=c".into()
            }]
        );
    }

    #[test]
    fn an_env_value_is_what_compose_and_dotenv_make_of_it() {
        for (written, meant) in [
            (r#""one" # two"#, "one"),
            (r##""one"#two"##, "one"),
            (r#""one # two""#, "one # two"),
            (r#"'one' # say "two""#, "one"),
            ("one # two", "one"),
            (" # two", ""),
            ("https://example.com/#top", "https://example.com/#top"),
            // A private key in one line.
            (r#""-----BEGIN-----\nMIIB\n""#, "-----BEGIN-----\nMIIB\n"),
            (r"'one\ntwo'", r"one\ntwo"),
            (r"one\ntwo", r"one\ntwo"),
            (r#""{\"a\": \"\$1 \\n\"}""#, r#"{"a": "$1 \n"}"#),
            (r#""\d+""#, r"\d+"),
            (r"'it\'s'", "it's"),
            // Quotes that are part of it.
            (r#""{"a": 1}" # two"#, r#"{"a": 1}"#),
            (r##""{"a": "x #1"}""##, r##"{"a": "x #1"}"##),
            (r#""{"a": 1}" # sets "a""#, r#"{"a": 1}"#),
            (r#""one"two"#, r#""one"two"#),
        ] {
            let EnvLine::Set { value, .. } = &parse_env(&format!("A={written}"))[0] else {
                panic!("{written} was not read")
            };
            assert_eq!(value, meant, "{written}");
        }
    }

    #[test]
    fn a_quoted_env_value_may_have_several_lines() {
        let set = |line, name: &str, value: &str| EnvLine::Set {
            line,
            name: name.into(),
            value: value.into(),
        };
        let left_out = |line, text: &str, why: &str| EnvLine::Problem {
            line,
            text: text.into(),
            why: why.into(),
        };
        let text = "KEY=\"-----BEGIN KEY-----\r\nMIIB+a=\r\n\r\n-----END KEY-----\"\r\nB=2\r\nJSON='{\n  \"a\": 1\n}' # it's all\nC=3";
        assert_eq!(
            parse_env(text),
            [
                set(
                    1,
                    "KEY",
                    "-----BEGIN KEY-----\nMIIB+a=\n\n-----END KEY-----"
                ),
                set(5, "B", "2"),
                set(6, "JSON", "{\n  \"a\": 1\n}"),
                set(9, "C", "3"),
            ]
        );

        // What cannot be read is left out as a whole, also under a bad name.
        assert_eq!(
            parse_env("9X=\"one\ntwo=2\"\nA=\"one\nB=\"two\"\nC=\"three\nD=4"),
            [
                left_out(1, "9X=\"one", "A name cannot start with a digit."),
                left_out(
                    3,
                    "A=\"one",
                    "Its quotes close on line 4, and more follows them there."
                ),
                left_out(
                    5,
                    "C=\"three",
                    "The quote its value begins with is never closed, so nothing after it was read."
                ),
            ]
        );
    }

    const SUFFIX: &str = "apps.example.com";

    #[test]
    fn host_names() {
        for good in [
            "example.com",
            "a-b.example.co.uk",
            "*.example.com",
            "xn--bcher-kva.example",
        ] {
            assert_eq!(host_problem(good, SUFFIX), None, "{good}");
        }
        for bad in [
            "",
            "localhost",
            "https://example.com",
            "example.com/path",
            "-a.example.com",
            "a..example.com",
            "a.*.example.com",
            "under_score.example.com",
            "192.168.1.1",
            "x.apps.example.com",
            "exa mple.com",
        ] {
            assert!(host_problem(bad, SUFFIX).is_some(), "{bad}");
        }
        assert!(host_problem(&format!("{}.com", "a".repeat(64)), SUFFIX).is_some());
        assert_eq!(clean_host("  Booking.Example.COM "), "booking.example.com");
    }

    #[test]
    fn address_lists() {
        assert_eq!(
            parse_addresses("203.0.113.7\n10.0.0.0/8, 203.0.113.7\n\n"),
            Ok(vec!["203.0.113.7".to_owned(), "10.0.0.0/8".to_owned()])
        );
        assert_eq!(
            parse_addresses("2001:db8::7, 2001:db8:12::/48"),
            Ok(vec![
                "2001:db8::7".to_owned(),
                "2001:db8:12::/48".to_owned()
            ])
        );
        for bad in [
            "2001:db8::/129",
            "2001:db8:::7",
            "[2001:db8::7]",
            "",
            "  \n",
            "example.com",
            "1.2.3",
            "1.2.3.456",
            "10.0.0.0/33",
            "10.0.0.0/x",
            "1.2.3.4/",
        ] {
            assert!(parse_addresses(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn health_settings() {
        assert!(Health::default().is_valid());
        let slow = Health {
            timeout: 10,
            ..Health::default()
        };
        assert!(
            slow.problems()[2].is_some(),
            "a check may not take as long as the gap between checks"
        );
        let odd = Health {
            path: "healthz".into(),
            interval: 1,
            failures: 0,
            grace: 601,
            ..Health::default()
        };
        let problems = odd.problems();
        assert!(
            problems[0].is_some()
                && problems[1].is_some()
                && problems[3].is_some()
                && problems[4].is_some()
        );
    }

    #[test]
    fn mounts() {
        assert_eq!(mount_problem("/var/lib/data"), None);
        for bad in ["", "data", "/", "/a b", "/a/../b"] {
            assert!(mount_problem(bad).is_some(), "{bad}");
        }
    }
}

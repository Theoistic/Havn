//! What stands behind `data.admin` and the account page and is never
//! shown: each person's passkeys and preferences, the sessions people are
//! signed in with, the hashes of token secrets and invitation links, the
//! commands agents asked for, and failed sign-in attempts.
//!
//! The snapshot keeps what may be shown (people, invitations, tokens,
//! requests); [`Identity`] keeps the rest, side by side with it, the way
//! the world keeps a snapshot plus a little private state. Secrets are
//! never stored: a session cookie, a token's secret and an invitation link
//! are handed out once and kept as a SHA-256 hash, which is all that is
//! needed to recognise them when they come back.
//!
//! [`view`] puts together the snapshot one caller may see: the shared
//! state, with their own session, account and page of the audit log.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv6Addr};
use std::time::Duration;

use havn_types::Timestamp;
use havn_ui_contract::clock::Clock;
use havn_ui_contract::data::admin::{AUDIT_PAGE, RequestState, Scope, Token, TokenKind};
use havn_ui_contract::data::system::{Login as Place, Notify, Passkey as Shown};
use havn_ui_contract::data::{
    Command, Snapshot, apps, audit, config, databases, session, storage, volumes, work,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use webauthn_rs::prelude::Passkey;

use crate::access::{self, Admission};
use crate::world::{Actor, Through, World};

/// Failed sign-in attempts in a row before nothing more is tried, and for
/// how long.
pub(crate) const ATTEMPTS: u32 = 5;
pub(crate) const LOCK_SECS: u64 = 300;
/// The most passkeys one person can have.
pub(crate) const MOST_PASSKEYS: usize = 10;
/// How long the setup link printed at the first start works.
pub(crate) const SETUP_SECS: u64 = 3_600;
/// The session length of a fresh installation, in hours.
pub(crate) const DEFAULT_SESSION_HOURS: u32 = 24;
/// Audit entries every viewer gets before asking for older ones.
pub(crate) const AUDIT_SHOWN: usize = 200;
/// The most older pages one viewer can ask for: what they are shown is kept
/// in memory and sent with every state.
pub(crate) const MOST_AUDIT_PAGES: u32 = 40;
/// Failed sign-in attempts further apart than this are not "in a row".
pub(crate) const ATTEMPTS_FORGOTTEN_SECS: u64 = 3_600;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct Identity {
    /// Each person's account, by the name in `data.admin.people`.
    pub accounts: BTreeMap<String, Account>,
    /// The hash of each invitation's link, by the address it was sent to.
    pub links: BTreeMap<String, String>,
    pub sessions: Vec<Login>,
    /// The hash of each token's secret, by the token's name.
    pub secrets: BTreeMap<String, String>,
    /// What each waiting request would carry out, by request id.
    pub held: BTreeMap<u32, Command>,
    /// The first start's setup link, while nobody can sign in.
    pub setup: Option<SetupLink>,
    /// Failed sign-in attempts, by [`visitor`]. Counting per address
    /// keeps one guesser from locking everybody out.
    pub attempts: BTreeMap<String, Attempts>,
    /// How many older audit pages each viewer has asked for, by
    /// [`viewer_key`]. After a restart everyone starts at the newest again.
    #[serde(skip)]
    pub audit_pages: BTreeMap<String, u32>,
    pub next_session: u32,
    pub next_passkey: u32,
    pub next_request: u32,
}

/// What belongs to one person besides their name and address.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Account {
    /// The id their passkeys know them by.
    pub user: Uuid,
    pub passkeys: Vec<Credential>,
    pub clock: Clock,
    pub notify: Notify,
}

impl Account {
    /// A new person's account, reading times by `clock` (the installation's)
    /// until they choose another on their account page.
    pub fn new(user: Uuid, clock: Clock) -> Self {
        Self {
            user,
            passkeys: Vec::new(),
            clock,
            notify: Notify::default(),
        }
    }
}

/// One registered passkey: its public key and what the account page shows.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Credential {
    pub id: u32,
    pub name: String,
    /// The host name it was made for: browsers offer it there alone. Empty
    /// until the next start for one from before this was kept.
    #[serde(default)]
    pub host: String,
    pub added: Timestamp,
    pub last_used: Option<Timestamp>,
    pub key: Passkey,
}

/// A browser someone is signed in with.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Login {
    /// What the account page calls it.
    pub number: u32,
    /// The hash of the cookie.
    pub key: String,
    pub person: String,
    pub device: String,
    /// Where its last request came from.
    pub address: String,
    pub started: Timestamp,
    pub last_active: Timestamp,
    /// How long it lasts without anything being done, fixed when it
    /// started: a new length holds for sessions that start after it.
    pub hours: u32,
}

impl Login {
    pub fn ended(&self, now: Timestamp) -> bool {
        now.duration_since(self.last_active) > Duration::from_secs(u64::from(self.hours) * 3_600)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct SetupLink {
    pub hash: String,
    pub expires: Timestamp,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct Attempts {
    /// Failures in a row since the last success or lock.
    pub failed: u32,
    /// When the last of them was.
    #[serde(default)]
    pub last: Option<Timestamp>,
    pub locked_until: Option<Timestamp>,
}

// ---- secrets ----

/// 244 random bits as 64 hex digits: a session cookie, a link, a token.
pub fn secret() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

/// How a secret is kept: never itself, only its SHA-256.
pub(crate) fn hash(secret: &str) -> String {
    Sha256::digest(secret.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Writes an audit entry as `actor`, whoever the world is acting for.
pub(crate) fn write(
    world: &mut World,
    actor: &Actor,
    action: &str,
    target: &str,
    result: audit::Result,
    detail: &str,
) {
    let before = std::mem::replace(&mut world.actor, actor.clone());
    world.audit(action, target, result, detail);
    world.actor = before;
}

// ---- who is who ----

/// The name `actor` has an account under, if they are a person.
pub(crate) fn person_of(world: &World, actor: &Actor) -> Option<String> {
    match actor.through {
        Through::Session(number) => world
            .identity
            .sessions
            .iter()
            .find(|login| login.number == number)
            .map(|login| login.person.clone()),
        Through::Trusted => world
            .identity
            .accounts
            .contains_key(&actor.name)
            .then(|| actor.name.clone()),
        Through::Token | Through::Bootstrap => None,
    }
}

/// Whether what `actor` came in with still counts: their session has not
/// ended, their token was not revoked.
pub(crate) fn stands(world: &World, actor: &Actor) -> bool {
    match actor.through {
        Through::Session(_) => person_of(world, actor).is_some(),
        Through::Token => world.data.admin.token(&actor.name).is_some(),
        Through::Trusted | Through::Bootstrap => true,
    }
}

/// Forgets what was kept for one viewer, by their [`viewer_key`]: their
/// session ended or their token was revoked.
pub(crate) fn forget_viewer(world: &mut World, viewer: &str) {
    world.identity.audit_pages.remove(viewer);
    world.work.forget_viewer(viewer);
    world.nodes.series.remove(viewer);
    world.databases.forget_viewer(viewer);
    world.downloads.forget_viewer(viewer);
}

/// Whose pages of the audit log a count belongs to.
pub(crate) fn viewer_key(actor: &Actor) -> String {
    match actor.through {
        Through::Session(number) => format!("session {number}"),
        _ => format!("{:?} {}", actor.through, actor.name),
    }
}

/// How many audit entries `actor` is shown.
pub(crate) fn audit_shown(world: &World, actor: &Actor) -> usize {
    let pages = world
        .identity
        .audit_pages
        .get(&viewer_key(actor))
        .copied()
        .unwrap_or(0);
    AUDIT_SHOWN + pages as usize * AUDIT_PAGE as usize
}

/// How many of the newest audit entries must be at hand in memory: as many
/// as the viewer who asked for the most older pages is shown.
pub(crate) fn audit_wanted(world: &World) -> usize {
    let pages = world
        .identity
        .audit_pages
        .values()
        .max()
        .copied()
        .unwrap_or(0);
    AUDIT_SHOWN + pages as usize * AUDIT_PAGE as usize
}

/// How many audit entries the installation holds, on disk and here.
pub(crate) fn audit_total(world: &World) -> u64 {
    world.next_audit.saturating_sub(1)
}

/// Ends the session numbered `number`, if it is there.
pub(crate) fn end_session(world: &mut World, number: u32) -> Option<Login> {
    let position = world
        .identity
        .sessions
        .iter()
        .position(|login| login.number == number)?;
    forget_viewer(world, &format!("session {number}"));
    Some(world.identity.sessions.remove(position))
}

/// Ends every session `keep` says no to.
pub(crate) fn end_sessions(world: &mut World, keep: impl Fn(&Login) -> bool) -> usize {
    let ending: Vec<u32> = world
        .identity
        .sessions
        .iter()
        .filter(|login| !keep(login))
        .map(|login| login.number)
        .collect();
    for number in &ending {
        end_session(world, *number);
    }
    ending.len()
}

/// Opens a session for `person` and returns the cookie that carries it.
pub(crate) fn open_session(world: &mut World, person: &str, device: &str, address: &str) -> String {
    let now = world.now();
    let cookie = secret();
    world.identity.next_session += 1;
    let hours = match world.data.admin.sessions.hours {
        0 => DEFAULT_SESSION_HOURS,
        hours => hours,
    };
    world.identity.sessions.push(Login {
        number: world.identity.next_session,
        key: hash(&cookie),
        person: person.to_owned(),
        device: device.to_owned(),
        address: address.to_owned(),
        started: now,
        last_active: now,
        hours,
    });
    touch_person(world, person);
    cookie
}

/// `person` did something just now.
pub(crate) fn touch_person(world: &mut World, person: &str) {
    let now = world.now();
    if let Some(shown) = world
        .data
        .admin
        .people
        .iter_mut()
        .find(|shown| shown.name == person)
    {
        shown.last_active = now;
    }
}

/// A waiting request that has nothing left to decide, and why, if so.
pub(crate) fn lapse(world: &World, id: u32) -> Option<String> {
    let request = world.data.admin.request(id)?;
    let token = world.data.admin.token(&request.agent);
    match token {
        None => {
            return Some(format!(
                "the token {} was revoked, so what it asked for no longer stands.",
                request.agent
            ));
        }
        Some(token) if token.expired(world.now()) => {
            return Some(format!(
                "the token {} expired, so what it asked for no longer stands.",
                request.agent
            ));
        }
        Some(_) => {}
    }
    let command = world.identity.held.get(&id)?;
    // A Havn from before let tokens ask for more.
    if let Admission::Deny(refusal) = access::admit_token(world, &request.agent, command) {
        return Some(refusal.message);
    }
    let app = app_of(command)?;
    // What stands behind the default addresses belongs to Havn, and not to
    // an app.
    if app == config::HAVN || world.data.app(app).is_some() {
        return match command {
            Command::Config(config::Cmd::Release { seen, .. }) => {
                stale(world, app, *seen, &request.agent)
            }
            _ => None,
        };
    }
    let by = world
        .data
        .audit
        .iter()
        .find(|entry| {
            entry.action == "delete_app"
                && entry.target == app
                && entry.result == audit::Result::Succeeded
        })
        .map(|entry| entry.who.clone());
    Some(match by {
        Some(who) => format!("{app} no longer exists. {who} deleted it meanwhile."),
        None => format!("{app} no longer exists."),
    })
}

/// Why the pending changes of `app`, counted `seen`, are not there any more
/// to be released: what a person would approve now is something else.
fn stale(world: &World, app: &str, seen: u32, agent: &str) -> Option<String> {
    let config = world.data.config.of(app)?;
    if config.staged_rev == seen {
        return None;
    }
    Some(if config.staged.is_empty() {
        format!("what was pending for {app} was released or taken back meanwhile.")
    } else {
        format!(
            "the pending changes of {app} changed after {agent} asked to release them. It has to ask again."
        )
    })
}

/// The app that `command` is about, of those commands that wait for a
/// person.
fn app_of(command: &Command) -> Option<&str> {
    use apps::Cmd as Apps;
    use config::Cmd as Config;
    match command {
        Command::Apps(Apps::Rollback { app, .. } | Apps::Stop { app } | Apps::Delete { app })
        | Command::Config(
            Config::Release { app, .. }
            | Config::RemoveDomain { app, .. }
            | Config::RemoveDnsCredential { app }
            | Config::UseLetsEncrypt { app, .. }
            | Config::RemoveProcess { app, .. }
            | Config::RemoveVolume { app, .. }
            | Config::SetAccess { app, .. }
            | Config::AddProcess { app, .. }
            | Config::SetCommand { app, .. }
            | Config::SetReleaseCommand { app, .. },
        )
        | Command::Databases(
            databases::Cmd::Link { app, .. } | databases::Cmd::PointApp { app, .. },
        )
        | Command::Storage(storage::Cmd::Link { app, .. })
        | Command::Volumes(volumes::Cmd::RestoreAsNew { app, .. })
        | Command::Work(
            work::Cmd::RunCommand { app, .. }
            | work::Cmd::SaveJob { app, .. }
            | work::Cmd::DeleteJob { app, .. },
        ) => Some(app),
        _ => None,
    }
}

/// Marks every waiting request that has nothing left to decide.
pub(crate) fn lapse_requests(world: &mut World) {
    let lapsed: Vec<(u32, String)> = world
        .data
        .admin
        .waiting()
        .filter_map(|request| lapse(world, request.id).map(|why| (request.id, why)))
        .collect();
    for (id, why) in lapsed {
        world.identity.held.remove(&id);
        if let Some(request) = world
            .data
            .admin
            .requests
            .iter_mut()
            .find(|request| request.id == id)
        {
            request.state = RequestState::Lapsed { why };
        }
    }
}

// ---- what one caller sees ----

/// The snapshot for `actor`: the shared state, with their own session,
/// account and page of the audit log, and nobody else's. Someone whose
/// session ended while they waited for news sees what any stranger sees,
/// and a token for certain apps sees those apps ([`narrow`]).
pub(crate) fn view(world: &mut World, actor: &Actor) -> Snapshot {
    if !stands(world, actor) {
        return public(world, &actor.address, None);
    }
    // The audit log is put aside while the rest is copied: it is held for
    // whoever paged back the furthest, and this may be somebody else.
    let audit = std::mem::take(&mut world.data.audit);
    let mut data = world.data.clone();
    let shown = audit_shown(world, actor).min(audit.len());
    data.audit = audit[..shown].to_vec();
    data.admin.audit_older = audit_total(world).saturating_sub(shown as u64);
    world.data.audit = audit;

    let person = person_of(world, actor);
    let account = person
        .as_deref()
        .and_then(|name| world.identity.accounts.get(name));

    match actor.through {
        // Tests and Havn see what the engine has always shown.
        Through::Trusted => {}
        _ => {
            data.session = session::Session {
                name: actor.name.clone(),
                initials: initials(&actor.name),
                clock: account.map_or_else(|| world.clock(), |account| account.clock),
                joining: None,
            };
        }
    }
    if let Some(account) = account {
        data.session.clock = account.clock;
        data.system.notify = account.notify.clone();
        data.system.passkeys = account
            .passkeys
            .iter()
            .map(|credential| Shown {
                id: credential.id,
                name: credential.name.clone(),
                added: credential.added,
                last_used: credential.last_used,
            })
            .collect();
    }
    let current = match actor.through {
        Through::Session(number) => Some(number),
        _ => None,
    };
    data.system.logins = world
        .identity
        .sessions
        .iter()
        .filter(|login| Some(&login.person) == person.as_ref())
        .map(|login| Place {
            id: login.number,
            device: login.device.clone(),
            address: login.address.clone(),
            started: login.started,
            last_active: login.last_active,
            current: Some(login.number) == current,
        })
        .collect();
    data.system.cli = None;
    data.system.locked_until = None;

    crate::nodes::view(world, actor, &mut data);
    // What this viewer asked to see for a moment: a secret, a password.
    let viewer = viewer_key(actor);
    crate::config::view(world, &viewer, &mut data);
    crate::databases::view(world, &viewer, &mut data);
    crate::storage::view(world, &viewer, &mut data);
    crate::work::view(world, &viewer, &mut data);

    if actor.through == Through::Token
        && let Some(token) = world.data.admin.token(&actor.name)
    {
        if token.kind == TokenKind::Agent || token.scope != Scope::Full {
            withhold(&mut data.work, token);
        }
        if let Scope::Deploy(apps) = &token.scope {
            return narrow(world, data, token, apps);
        }
    }
    data
}

/// Leaves out what one-off commands printed, for a token that may not read
/// secrets: a command can print any. It sees what its own printed, and not
/// what a person or an earlier token of the same name ran.
fn withhold(work: &mut work::Data, token: &Token) {
    let own = |command: &work::OneOff| {
        command.by_token && command.by == token.name && command.started >= token.created
    };
    for command in work.commands.iter_mut().filter(|command| !own(command)) {
        command.output.clear();
        command.withheld = true;
    }
}

/// What a token that may only deploy to `apps` sees of `data`: what belongs
/// to those apps, and the token itself. It adds to what a stranger sees
/// rather than taking away from `data`, so that whatever is not named here
/// stays hidden.
fn narrow(world: &World, data: Snapshot, token: &Token, apps: &[String]) -> Snapshot {
    let own = |app: &str| apps.iter().any(|allowed| allowed == app);
    let mut seen = world.public();
    seen.capabilities = data.capabilities;
    seen.session = data.session;
    seen.admin.tokens = vec![token.clone()];

    seen.cluster.containers = only(data.cluster.containers, |container| own(&container.app));
    seen.cluster.unplaced = only(data.cluster.unplaced, |unplaced| own(&unplaced.app));
    seen.apps = only(data.apps, |app| own(&app.name));
    seen.deploys = only(data.deploys, |deploy| own(&deploy.app));
    seen.config.apps = only(data.config.apps, |config| own(&config.app));
    seen.nodes.series = data
        .nodes
        .series
        .filter(|series| seen.container(&series.container).is_some());
    seen.work = work::Data {
        logs: only(data.work.logs, |line| own(&line.app)),
        log_days: data.work.log_days,
        older: data.work.older,
        jobs: only(data.work.jobs, |job| own(&job.app)),
        runs: only(data.work.runs, |run| own(&run.app)),
        commands: only(data.work.commands, |command| own(&command.app)),
        deploy_setups: only(data.work.deploy_setups, |setup| own(&setup.app)),
        upstreams: only(data.work.upstreams, |upstream| own(&upstream.app)),
    };
    seen
}

fn only<T>(mut items: Vec<T>, own: impl Fn(&T) -> bool) -> Vec<T> {
    items.retain(own);
    items
}

/// What someone who has not signed in sees: the installation's name, the
/// lock on their own address, and what the link they came with offers.
pub(crate) fn public(world: &World, address: &str, joining: Option<session::Joining>) -> Snapshot {
    let mut data = world.public();
    data.system.locked_until = locked_until(world, address, world.now());
    data.session.joining = joining;
    data
}

/// Until when `address` may not try to sign in, if it may not now.
pub(crate) fn locked_until(world: &World, address: &str, now: Timestamp) -> Option<Timestamp> {
    world
        .identity
        .attempts
        .get(&visitor(address))
        .and_then(|attempts| attempts.locked_until)
        .filter(|until| now < *until)
}

/// Whom the sign-ins from `address` are counted for. Over IPv6 everybody has
/// a whole network (a /64) to come from, so there it is that network.
pub(crate) fn visitor(address: &str) -> String {
    match address.parse() {
        Ok(IpAddr::V6(ip)) => {
            let network = u128::from(ip) & (u128::MAX << 64);
            format!("{}/64", Ipv6Addr::from(network))
        }
        _ => address.to_owned(),
    }
}

fn initials(name: &str) -> String {
    name.split_whitespace()
        .filter_map(|word| word.chars().next())
        .take(2)
        .flat_map(char::to_uppercase)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_is_long_random_and_kept_only_as_its_hash() {
        let one = secret();
        assert_eq!(one.len(), 64);
        assert_ne!(one, secret());
        let kept = hash(&one);
        assert_eq!(kept.len(), 64);
        assert_ne!(kept, one);
        assert_eq!(kept, hash(&one));
    }

    #[test]
    fn initials_come_from_the_first_two_words() {
        assert_eq!(initials("Tóra S."), "TS");
        assert_eq!(initials("admin"), "A");
        assert_eq!(initials("ci-shop"), "C");
    }
}

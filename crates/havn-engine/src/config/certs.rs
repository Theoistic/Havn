//! Certificates for domains: one a person uploads, or one Havn gets from
//! Let's Encrypt and renews, and the look at where a name points that
//! comes before asking for one.
//!
//! - An uploaded certificate is read and checked by the
//!   [`CertificateReader`](crate::tls::CertificateReader): its form, the
//!   order of its chain, that the key belongs to it, that it covers the
//!   domain, its dates. Its private key is locked with the installation's
//!   key like every other secret and never shown again. Havn does not
//!   renew it.
//! - A plain name is looked up every minute until all of its addresses are
//!   this server's; then its certificate is asked for.
//!   When the address was left at this machine's own, Havn cannot tell
//!   where a name should point: it does not check, and says so.
//! - Let's Encrypt is asked one name at a time, the one asked for longest
//!   ago first, proven over HTTP-01 by the proxy. The account is opened on
//!   first use and kept locked. A failure is tried again after ten
//!   minutes, then twice as long after each failure in a row, at most
//!   twelve hours apart; when Let's Encrypt limits the installation,
//!   nothing is asked until it said, or for three hours. A certificate is
//!   renewed 30 days before it ends. Removing a name and adding it again
//!   shortens none of these waits, and no name gets more than four
//!   certificates in a week that way: Let's Encrypt gives it five.
//! - A wildcard is proven over DNS-01, with the DNS credential of its
//!   owner ([`super::dns`]). Without a good one it waits, or is served with
//!   an uploaded certificate.
//! - The apps' default addresses are arranged by
//!   `Data::arrange_default_addresses`: one wildcard over them all, or a
//!   certificate each.
//!
//! The certificates to serve reach the proxy through [`certificates`],
//! with their keys in clear in memory only.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use havn_types::Timestamp;
use havn_types::tls::{Certificate, IssueError, Issued};
use havn_ui_contract::data::config::{
    Cert, DnsCredential, Domain, DomainState, EXPIRY_WARNING_DAYS, Failing, HAVN,
};
use havn_ui_contract::data::{Outcome, Receipt, Refusal, Why, audit};
use serde::{Deserialize, Serialize};

use crate::engine::EngineError;
use crate::secrets::Sealed;
use crate::system::Relock;
use crate::tls::{Account, Job, News, Pointing};
use crate::world::World;

/// A certificate with less than this left is renewed.
const RENEW_BEFORE: Duration = Duration::from_secs(30 * 86_400);
/// How long after the first failure in a row the next attempt is made.
const FIRST_RETRY: Duration = Duration::from_secs(10 * 60);
/// The longest wait between attempts.
const LONGEST_RETRY: Duration = Duration::from_secs(12 * 3_600);
/// How long a rate limit is waited out when Let's Encrypt gave no time.
const RATE_LIMIT_WAIT: Duration = Duration::from_secs(3 * 3_600);
/// How often a name that does not point here yet is looked up.
const LOOK_EVERY: Duration = Duration::from_secs(60);
/// Let's Encrypt gives five certificates for one name in this time. Havn
/// gets one less by itself.
const WEEK: Duration = Duration::from_secs(7 * 86_400);
const MOST_IN_A_WEEK: usize = 4;

/// What this part keeps beside the snapshot.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Keep {
    /// The certificate of each domain that has one, by host.
    #[serde(default)]
    certificates: BTreeMap<String, Stored>,
    /// The account at the certificate authority.
    #[serde(default)]
    account: Option<AcmeAccount>,
    /// Failed attempts in a row, and when to try next, by host.
    #[serde(default)]
    retries: BTreeMap<String, Retry>,
    /// When each host was last asked for.
    #[serde(default)]
    asked: BTreeMap<String, Timestamp>,
    /// When each host got its certificates of the last week.
    #[serde(default)]
    issued: BTreeMap<String, Vec<Timestamp>>,

    // What follows is rebuilt on every start, not kept on disk.
    #[serde(skip)]
    jobs: Vec<Job>,
    /// Hosts with a job handed out and not ended.
    #[serde(skip)]
    busy: BTreeSet<String>,
    /// The host Let's Encrypt is being asked for: one at a time.
    #[serde(skip)]
    issuing: Option<String>,
    /// Hosts a person asked to renew now, before they are due.
    #[serde(skip)]
    renew_now: BTreeSet<String>,
    /// When each host was last looked up.
    #[serde(skip)]
    looked: BTreeMap<String, Timestamp>,
    /// Where each host was logged to lead, instead of here.
    #[serde(skip)]
    logged_elsewhere: BTreeMap<String, BTreeSet<String>>,
    /// The end of the last rate limit that was logged.
    #[serde(skip)]
    logged_limit: Option<Timestamp>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Stored {
    /// The chain in PEM, the domain's own certificate first.
    chain: String,
    key: Sealed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct AcmeAccount {
    /// The directory it was opened at; another one needs its own.
    directory: String,
    credentials: Sealed,
}

/// Failures in a row, and when to try next.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Retry {
    failures: u32,
    pub(super) next_try: Timestamp,
    /// Why the last attempt failed.
    #[serde(default)]
    reason: String,
}

impl Retry {
    /// After one more failure than `earlier`, for `reason`.
    pub(super) fn after(earlier: Option<&Self>, reason: &str, now: Timestamp) -> Self {
        let failures = earlier.map_or(0, |earlier| earlier.failures) + 1;
        Self {
            failures,
            next_try: now.plus(retry_after(failures)),
            reason: reason.to_owned(),
        }
    }

    pub(super) fn waits(&self, now: Timestamp) -> bool {
        self.next_try > now
    }

    /// Waits no longer than if the last failure had been now.
    pub(super) fn clock_set_back(&mut self, now: Timestamp) {
        self.next_try = self.next_try.min(now.plus(retry_after(self.failures)));
    }
}

/// Every locked value of [`Keep`], locked again with a new key.
pub(crate) struct Relocked {
    certificates: BTreeMap<String, Stored>,
    account: Option<AcmeAccount>,
}

impl Keep {
    pub(crate) fn take_jobs(&mut self) -> Vec<Job> {
        std::mem::take(&mut self.jobs)
    }

    pub(super) fn hand_out(&mut self, job: Job) {
        self.jobs.push(job);
    }

    /// Whether Let's Encrypt is being asked for a certificate.
    pub(super) fn is_asking(&self) -> bool {
        self.issuing.is_some()
    }

    /// Whether anything locked with the key is kept.
    pub(crate) fn holds_secrets(&self) -> bool {
        !self.certificates.is_empty() || self.account.is_some()
    }

    /// Every key and the account locked again by `relock`; or what did
    /// not open.
    pub(crate) fn relocked(&self, relock: &Relock<'_>) -> Result<Relocked, String> {
        let certificates = self
            .certificates
            .iter()
            .map(
                |(host, stored)| match relock(&stored.key, &key_context(host)) {
                    Some(key) => Ok((
                        host.clone(),
                        Stored {
                            chain: stored.chain.clone(),
                            key,
                        },
                    )),
                    None => Err(format!("The private key of the certificate for {host}")),
                },
            )
            .collect::<Result<_, _>>()?;
        let account = match &self.account {
            Some(account) => Some(AcmeAccount {
                directory: account.directory.clone(),
                credentials: relock(&account.credentials, ACCOUNT_CONTEXT)
                    .ok_or_else(|| "The Let's Encrypt account".to_owned())?,
            }),
            None => None,
        };
        Ok(Relocked {
            certificates,
            account,
        })
    }

    pub(crate) fn relock_with(&mut self, relocked: Relocked) {
        self.certificates = relocked.certificates;
        self.account = relocked.account;
    }
}

fn key_context(host: &str) -> String {
    format!("certificate key for {host}")
}

const ACCOUNT_CONTEXT: &str = "acme account";

/// The certificates to serve now, keys in clear: every domain's that
/// still exists and opens.
pub(crate) fn certificates(world: &World) -> Vec<Certificate> {
    world
        .config
        .certs
        .certificates
        .iter()
        .filter(|(host, _)| world.data.config.owner_of(host).is_some())
        .filter_map(|(host, stored)| {
            Some(Certificate {
                host: host.clone(),
                chain: stored.chain.clone(),
                key: world.unseal(&stored.key, &key_context(host))?,
            })
        })
        .collect()
}

/// `1 Jun 2027`, in the installation's time.
fn day(world: &World, at: Timestamp) -> String {
    let clock = world.clock();
    format!("{} {}", clock.date(at), clock.civil(at).year)
}

fn proxy_off() -> Refusal {
    Refusal::new(
        Why::Refused,
        "The reverse proxy is off on this server, so Havn cannot prove a name to Let's Encrypt. Start Havn with --proxy, on ports 80 and 443.",
    )
}

/// Where a new plain domain starts.
pub(crate) fn first_state(world: &World) -> DomainState {
    let now = world.now();
    if world.data.system.installation.address_is_public() {
        DomainState::CheckingDns { since: now }
    } else {
        DomainState::Issuing {
            since: now,
            failing: None,
        }
    }
}

/// Takes over Havn's own addresses from the settings: a new one waits for
/// its certificate as a new domain does, one that is no longer set goes.
/// What failed before the restart is tried again now: whoever cannot open
/// Havn yet has only a restart to say that the name was put right.
pub(crate) fn take_own_addresses(world: &mut World) -> Result<(), EngineError> {
    let (now, state) = (world.now(), first_state(world));
    let wanted: Vec<String> = world
        .setting
        .own_addresses
        .iter()
        .map(|address| address.host.clone())
        .collect();
    let data = &mut world.data.config;
    // The wildcard over the default addresses is not from the settings.
    data.own
        .retain(|domain| domain.is_wildcard() || wanted.contains(&domain.host));
    for host in wanted {
        // Under the suffix: from now on it is not the app's of that name.
        for config in &mut data.apps {
            config.address = config.address.take().filter(|address| address.host != host);
        }
        match data.owner_of(&host) {
            Some(HAVN) => {}
            Some(app) => {
                let app = app.to_owned();
                return Err(EngineError::AddressTaken { host, app });
            }
            None => data.own.push(Domain::new(&host, now, state.clone())),
        }
        world.config.certs.retries.remove(&host);
    }
    Ok(())
}

/// The domain `host` of `owner`, an app or Havn itself.
fn known(world: &World, owner: &str, host: &str) -> Result<Domain, Refusal> {
    super::known_owner(world, owner)?;
    world.data.config.known_domain(owner, host).cloned()
}

/// What adding a domain tells the person about what happens next.
pub(crate) fn after_adding(world: &World, app: &str, host: &str) -> String {
    let address = &world.data.system.installation.address;
    if !world.setting.proxy {
        return "The reverse proxy is off on this server, so nothing serves it yet and no certificate is asked for.".to_owned();
    }
    if host.starts_with("*.") {
        return match world.data.config.dns_of(app) {
            DnsCredential::Accepted { provider, .. } => format!(
                "Havn gets its certificate from Let's Encrypt, proven by a DNS record at {provider}. That takes a few minutes."
            ),
            DnsCredential::Checking { provider, .. } => format!(
                "It gets a certificate once {provider} has accepted the DNS credential."
            ),
            DnsCredential::None | DnsCredential::Rejected { .. } => {
                "A wildcard is proven through the DNS provider: set a credential for it, or upload a certificate.".to_owned()
            }
        };
    }
    if world.data.system.installation.address_is_public() {
        format!(
            "Point it here with an A record of {address}. Havn looks every minute, then gets its certificate from Let's Encrypt."
        )
    } else {
        format!(
            "This server's public address is not set (public_address in havn.toml), so Havn does not check where {host} points and asks Let's Encrypt straight away."
        )
    }
}

pub fn upload(world: &mut World, app: &str, host: &str, chain: &str, key: &str) -> Outcome {
    world.app(app)?;
    super::entry(world, app).known_domain(host)?;
    let Some(reader) = world.setting.tls.reader.clone() else {
        return Err(Refusal::new(
            Why::Refused,
            "This server cannot read certificates. Nothing was changed.",
        ));
    };
    let now = world.now();
    let facts = reader
        .read(host, chain, key, now)
        .map_err(|reason| Refusal::new(Why::Invalid, reason))?;
    let Some(sealed) = world.seal(key, &key_context(host)) else {
        return Err(Refusal::new(
            Why::Failed,
            "Havn has no key loaded, so it cannot keep a private key. Nothing was changed.",
        ));
    };
    let certs = &mut world.config.certs;
    certs.certificates.insert(
        host.to_owned(),
        Stored {
            chain: chain.to_owned(),
            key: sealed,
        },
    );
    certs.retries.remove(host);
    let date = day(world, facts.expires);
    if let Some(domain) = find_mut(world, host) {
        domain.cert = Cert::Own {
            issuer: facts.issuer,
            expires: facts.expires,
        };
        domain.switching = false;
        domain.switch_failing = None;
        // With a certificate in hand nothing has to be proven any more, not
        // where the name points either: a CDN may answer for it.
        domain.state = DomainState::Serving;
    }
    let soon = facts.expires.as_millis() - now.as_millis() < EXPIRY_WARNING_DAYS * 86_400_000;
    Ok(Receipt::note(format!(
        "Stored. {host} is served over https with it until {date}; Havn does not renew it.{}",
        if soon {
            " That is soon: plan the next one now."
        } else {
            ""
        }
    )))
}

pub fn use_lets_encrypt(world: &mut World, app: &str, host: &str) -> Outcome {
    world.app(app)?;
    let domain = super::entry(world, app).known_domain(host)?.clone();
    if !matches!(domain.cert, Cert::Own { .. }) {
        return Err(Refusal::new(
            Why::Conflict,
            format!("{host} has no uploaded certificate to give up."),
        ));
    }
    if domain.is_wildcard() && !world.data.config.dns_of(app).is_accepted() {
        return Err(Refusal::new(
            Why::Refused,
            format!(
                "{host} is a wildcard: Let's Encrypt can only issue for it once a DNS credential is set. The uploaded certificate stays in use."
            ),
        ));
    }
    if world.setting.tls.authority.is_none() {
        return Err(proxy_off());
    }
    world.config.certs.retries.remove(host);
    if let Some(domain) = find_mut(world, host) {
        domain.switching = true;
        domain.switch_failing = None;
    }
    Ok(Receipt::note(format!(
        "Asking Let's Encrypt for {host}. Your certificate stays in use until the new one arrives, then it and its key are deleted."
    )))
}

pub fn renew(world: &mut World, app: &str, host: &str) -> Outcome {
    let domain = known(world, app, host)?;
    match domain.cert {
        Cert::Own { .. } if !domain.switching => {
            return Err(Refusal::new(
                Why::Refused,
                format!(
                    "{host} uses a certificate you uploaded. Havn does not renew it: upload a new one."
                ),
            ));
        }
        Cert::None if !matches!(domain.state, DomainState::Issuing { .. }) => {
            return Err(Refusal::new(
                Why::Refused,
                match domain.state {
                    DomainState::Covered => format!(
                        "{host} is covered by the wildcard certificate over every default address."
                    ),
                    _ if domain.is_wildcard() => format!(
                        "{host} has no certificate yet. It gets one as soon as a DNS credential for it is accepted."
                    ),
                    _ => format!(
                        "{host} has no certificate yet. It gets one as soon as the name points here."
                    ),
                },
            ));
        }
        _ => {}
    }
    if let Some(why) = world.data.config.unproven(&domain) {
        return Err(Refusal::new(
            Why::Refused,
            format!("{host} cannot be renewed: {why}."),
        ));
    }
    if world.setting.tls.authority.is_none() {
        return Err(proxy_off());
    }
    let now = world.now();
    if let Some(until) = world
        .data
        .config
        .rate_limited_until
        .filter(|until| *until > now)
    {
        return Err(Refusal::new(
            Why::Failed,
            format!(
                "Let's Encrypt is not issuing until {}. Havn tries again then.",
                world.clock().time(until)
            ),
        ));
    }
    let certs = &mut world.config.certs;
    if certs.busy.contains(host) {
        return Ok(Receipt::note(format!(
            "Havn is asking Let's Encrypt for {host} already."
        )));
    }
    if let Some(retry) = certs.retries.get_mut(host) {
        retry.next_try = now;
    }
    // A valid certificate is otherwise left until 30 days before its end.
    certs.renew_now.insert(host.to_owned());
    Ok(Receipt::note(format!(
        "Asking Let's Encrypt for {host} now. This page shows how it went in a moment."
    )))
}

pub fn check(world: &mut World, app: &str, host: &str) -> Outcome {
    let domain = known(world, app, host)?;
    if matches!(
        domain.state,
        DomainState::NeedsCredential | DomainState::CredentialRejected
    ) {
        return Err(Refusal::new(
            Why::Refused,
            format!(
                "{host} is a wildcard: it is proven through the DNS provider, which needs a credential first."
            ),
        ));
    }
    if domain.is_wildcard() {
        return Ok(Receipt::note(format!(
            "{host} is a wildcard: it is proven through the DNS provider, not by where it points."
        )));
    }
    if domain.state == DomainState::Covered {
        return Ok(Receipt::note(format!(
            "{host} is covered by the wildcard certificate over every default address."
        )));
    }
    if !world.data.system.installation.address_is_public() {
        return Ok(Receipt::note(format!(
            "This server's public address is not set (public_address in havn.toml), so Havn cannot check where {host} points."
        )));
    }
    match domain.state {
        DomainState::CheckingDns { .. } | DomainState::PointsElsewhere { .. } => {
            world.config.certs.looked.remove(host);
            Ok(Receipt::note(format!("Looking {host} up now.")))
        }
        _ => Ok(Receipt::note(format!(
            "{host} needs no check: it pointed here before, or has a certificate of its own."
        ))),
    }
}

/// Forgets `host`, whose domain was removed: its certificate and key are
/// deleted. How long to wait before Let's Encrypt is asked for that name
/// again stays: adding it again does not start over.
pub fn forget(world: &mut World, host: &str) {
    let certs = &mut world.config.certs;
    certs.certificates.remove(host);
    certs.looked.remove(host);
    certs.logged_elsewhere.remove(host);
    certs.renew_now.remove(host);
}

/// Every wildcard of `owner` is asked for at once: what stood in the way
/// was the credential before this one.
pub(super) fn start_over(world: &mut World, owner: &str) {
    let config = &world.data.config;
    for domain in config.domains().filter(|domain| domain.is_wildcard()) {
        if config.owner_of(&domain.host) == Some(owner) {
            world.config.certs.retries.remove(&domain.host);
        }
    }
}

/// The server's clock was ahead: every name is looked up again, and no
/// certificate waits for longer than if it had been refused now.
pub fn clock_set_back(world: &mut World) {
    let now = world.now();
    let certs = &mut world.config.certs;
    certs.looked.retain(|_, at| *at <= now);
    for retry in certs.retries.values_mut() {
        retry.clock_set_back(now);
    }
    certs.asked.values_mut().for_each(|at| *at = (*at).min(now));
    let issued = certs.issued.values_mut().flatten();
    issued.for_each(|at| *at = (*at).min(now));
    world.config.dns.clock_set_back(now);
    let limited = &mut world.data.config.rate_limited_until;
    *limited = (*limited).min(Some(now.plus(RATE_LIMIT_WAIT)));
}

/// Takes in what the jobs learnt, then hands out what is due.
pub fn tick(world: &mut World, news: &[News]) {
    for news in news {
        settle(world, news);
    }
    arrange_default_addresses(world);
    let now = world.now();
    let config = &world.data.config;
    let hosts: BTreeSet<&str> = config
        .domains()
        .map(|domain| domain.host.as_str())
        .collect();
    let in_use: BTreeSet<&str> = config
        .domains()
        .filter(|domain| domain.cert != Cert::None)
        .map(|domain| domain.host.as_str())
        .collect();
    let certs = &mut world.config.certs;
    certs
        .certificates
        .retain(|host, _| in_use.contains(host.as_str()));
    certs
        .retries
        .retain(|host, retry| hosts.contains(host.as_str()) || retry.waits(now));
    certs.asked.retain(|host, _| hosts.contains(host.as_str()));
    certs.issued.retain(|_, times| {
        times.retain(|at| at.plus(WEEK) > now);
        !times.is_empty()
    });
    look(world);
    say_what_waits(world);
    log_limit(world);
    ask(world);
}

/// Brings https for the default addresses in line with the apps there are,
/// the settings and Havn's DNS credential.
fn arrange_default_addresses(world: &mut World) {
    let now = world.now();
    let apps: Vec<String> = world.data.apps.iter().map(|app| app.name.clone()).collect();
    let data = &mut world.data;
    data.config.arrange_default_addresses(
        &apps,
        &data.system.installation,
        world.setting.proxy,
        now,
    );
}

/// A name that was removed and added again still has to wait: its page
/// says why, and until when.
fn say_what_waits(world: &mut World) {
    let now = world.now();
    let retries = &world.config.certs.retries;
    for domain in world.data.config.domains_mut() {
        if let DomainState::Issuing { failing, .. } = &mut domain.state
            && failing.is_none()
            && let Some(retry) = retries.get(&domain.host).filter(|retry| retry.waits(now))
        {
            *failing = Some(Failing {
                since: now,
                reason: retry.reason.clone(),
                next_try: retry.next_try,
            });
        }
    }
}

/// Looks up the names that wait for their DNS record, when due.
fn look(world: &mut World) {
    let now = world.now();
    let installation = &world.data.system.installation;
    let public = installation.address_is_public();
    let address = installation.address.clone();
    let mut jobs = Vec::new();
    for domain in world.data.config.domains_mut() {
        let elsewhere = matches!(
            domain.state,
            DomainState::CheckingDns { .. } | DomainState::PointsElsewhere { .. }
        );
        if !elsewhere {
            continue;
        }
        // Nothing to compare with, or nothing left to prove: a Havn from
        // before went on checking with an uploaded certificate in hand.
        if !public || matches!(domain.cert, Cert::Own { .. }) {
            domain.state = settled_state(domain, now);
            continue;
        }
        let certs = &world.config.certs;
        let due = certs
            .looked
            .get(&domain.host)
            .is_none_or(|last| last.plus(LOOK_EVERY) <= now);
        if due && !certs.busy.contains(&domain.host) {
            jobs.push(domain.host.clone());
        }
    }
    let certs = &mut world.config.certs;
    for host in jobs {
        certs.looked.insert(host.clone(), now);
        certs.busy.insert(host.clone());
        certs.jobs.push(Job::Look {
            host,
            address: address.clone(),
        });
    }
}

/// Where a domain goes once its name is right.
fn settled_state(domain: &Domain, now: Timestamp) -> DomainState {
    match domain.cert {
        Cert::None => DomainState::Issuing {
            since: now,
            failing: None,
        },
        _ => DomainState::Serving,
    }
}

/// Logs that Let's Encrypt limits this installation, once for each limit:
/// while Havn has no certificate for its own name, nobody can read it in the
/// web UI.
fn log_limit(world: &mut World) {
    let limit = world.data.config.rate_limited_until;
    let Some(until) = limit.filter(|until| *until > world.now()) else {
        return;
    };
    if world.config.certs.logged_limit != limit {
        world.config.certs.logged_limit = limit;
        tracing::warn!(
            "Let's Encrypt limits this server: Havn asks for no certificate until {}",
            world.clock().stamp(until)
        );
    }
}

/// Logs where `host` leads instead of here, once for each answer. A name
/// that is served from many addresses answers with others each time, so a few
/// are enough.
fn log_elsewhere(world: &mut World, host: &str, found: &str) {
    const MOST_ANSWERS: usize = 5;
    let logged = &mut world.config.certs.logged_elsewhere;
    let logged = logged.entry(host.to_owned()).or_default();
    if logged.len() >= MOST_ANSWERS || !logged.insert(found.to_owned()) {
        return;
    }
    let address = &world.data.system.installation.address;
    tracing::warn!(
        "{host} does not lead to this server: it answers with {found}. Havn asks for its certificate once each of its addresses is this server's, {address}, and looks again every minute"
    );
}

/// Asks Let's Encrypt for one certificate that is due, one at a time,
/// unless it limits the installation. The name asked for longest ago comes
/// first, so that one it refuses again and again holds up no other.
fn ask(world: &mut World) {
    let now = world.now();
    let certs = &world.config.certs;
    if world.setting.tls.authority.is_none()
        || certs.issuing.is_some()
        || world.config.dns.is_clearing()
        || world
            .data
            .config
            .rate_limited_until
            .is_some_and(|until| until > now)
    {
        return;
    }
    let config = &world.data.config;
    let due = config
        .domains()
        .filter(|domain| due(domain, certs, now))
        .filter(|domain| {
            let owner = config.owner_of(&domain.host).unwrap_or_default();
            !domain.is_wildcard() || config.dns_of(owner).is_accepted()
        })
        .min_by_key(|domain| certs.asked.get(&domain.host));
    let Some(host) = due.map(|domain| domain.host.clone()) else {
        return;
    };
    let dns = host
        .starts_with("*.")
        .then(|| super::dns::credential(world, config.owner_of(&host)?))
        .flatten();
    let directory = world
        .setting
        .tls
        .authority
        .as_ref()
        .map(|authority| authority.directory().to_owned())
        .unwrap_or_default();
    let account = world
        .config
        .certs
        .account
        .as_ref()
        .filter(|account| account.directory == directory)
        .and_then(|account| world.unseal(&account.credentials, ACCOUNT_CONTEXT))
        .map(Account);
    let certs = &mut world.config.certs;
    certs.busy.insert(host.clone());
    certs.issuing = Some(host.clone());
    certs.renew_now.remove(&host);
    certs.asked.insert(host.clone(), now);
    certs.hand_out(Job::Issue { host, account, dns });
}

/// Whether `domain` needs a certificate from Let's Encrypt now.
fn due(domain: &Domain, certs: &Keep, now: Timestamp) -> bool {
    let retry = certs.retries.get(&domain.host);
    if certs.busy.contains(&domain.host) || retry.is_some_and(|retry| retry.waits(now)) {
        return false;
    }
    match (&domain.state, &domain.cert) {
        (DomainState::Issuing { .. }, Cert::None) => true,
        (DomainState::Serving, Cert::LetsEncrypt { expires, failing }) => {
            failing.is_some()
                || certs.renew_now.contains(&domain.host)
                || expires.minus(RENEW_BEFORE) <= now
        }
        (DomainState::Serving, Cert::Own { .. }) => domain.switching,
        _ => false,
    }
}

/// Takes in what one job learnt.
fn settle(world: &mut World, news: &News) {
    match news {
        News::Looked { host, pointing } => {
            world.config.certs.busy.remove(host);
            let now = world.now();
            let Some(domain) = find_mut(world, host) else {
                return;
            };
            if !matches!(
                domain.state,
                DomainState::CheckingDns { .. } | DomainState::PointsElsewhere { .. }
            ) {
                return;
            }
            match pointing {
                Pointing::Here => {
                    domain.state = settled_state(domain, now);
                    world.config.certs.logged_elsewhere.remove(host);
                }
                Pointing::Elsewhere(found) => {
                    domain.state = DomainState::PointsElsewhere {
                        found: found.clone(),
                        checked: now,
                    };
                    log_elsewhere(world, host, found);
                }
            }
        }
        News::Registered { directory, account } => {
            if let Some(credentials) = world.seal(&account.0, ACCOUNT_CONTEXT) {
                world.config.certs.account = Some(AcmeAccount {
                    directory: directory.clone(),
                    credentials,
                });
                world.audit("open_acme_account", directory, audit::Result::Succeeded, "");
            }
        }
        News::Issued { host, issued } => {
            done(world, host);
            if let Err(reason) = install(world, host, issued) {
                failed(world, host, &IssueError::Refused(reason));
            }
            note_issued(world, host);
        }
        News::Failed { host, error } => {
            done(world, host);
            failed(world, host, error);
        }
        // About DNS credentials and records: `super::dns`.
        News::Tried { .. }
        | News::NotTaken { .. }
        | News::NotPut(_)
        | News::TookAway(_)
        | News::LeftBehind { .. } => {}
    }
}

fn done(world: &mut World, host: &str) {
    let certs = &mut world.config.certs;
    certs.busy.remove(host);
    if certs.issuing.as_deref() == Some(host) {
        certs.issuing = None;
    }
}

/// The domain `host`, whichever app has it.
fn find_mut<'a>(world: &'a mut World, host: &str) -> Option<&'a mut Domain> {
    let mut domains = world.data.config.domains_mut();
    domains.find(|domain| domain.host == host)
}

/// Whether `host` has a certificate a person uploaded and Let's Encrypt is
/// not to take over from: one uploaded while Let's Encrypt was being asked
/// stays, whatever comes of the asking.
fn keeps_its_own(world: &mut World, host: &str) -> bool {
    find_mut(world, host)
        .is_some_and(|domain| matches!(domain.cert, Cert::Own { .. }) && !domain.switching)
}

/// Keeps a certificate Let's Encrypt issued for `host`, in place of what
/// it had: an uploaded certificate it took over from is deleted.
fn install(world: &mut World, host: &str, issued: &Issued) -> Result<(), String> {
    if keeps_its_own(world, host) {
        tracing::debug!(host, "dropped an issued certificate: one was uploaded");
        return Ok(());
    }
    let Some(owner) = world.data.config.owner_of(host).map(str::to_owned) else {
        return Ok(());
    };
    let reader = world
        .setting
        .tls
        .reader
        .clone()
        .ok_or_else(|| "this server cannot read certificates".to_owned())?;
    let facts = reader
        .read(host, &issued.chain, &issued.key, world.now())
        .map_err(|reason| format!("the certificate it handed over cannot be used: {reason}"))?;
    let key = world
        .seal(&issued.key, &key_context(host))
        .ok_or_else(|| "Havn has no key loaded to keep the certificate's key with".to_owned())?;
    let certs = &mut world.config.certs;
    certs.certificates.insert(
        host.to_owned(),
        Stored {
            chain: issued.chain.clone(),
            key,
        },
    );
    certs.retries.remove(host);
    if let Some(domain) = find_mut(world, host) {
        domain.cert = Cert::LetsEncrypt {
            expires: facts.expires,
            failing: None,
        };
        domain.state = DomainState::Serving;
        domain.switching = false;
        domain.switch_failing = None;
    }
    let until = day(world, facts.expires);
    world.audit(
        "issue_certificate",
        &format!("{owner}: {host}"),
        audit::Result::Succeeded,
        &format!("good until {until}"),
    );
    Ok(())
}

/// Counts one more certificate for `host`, whatever became of it. After
/// the most in a week it has to wait before Havn asks for another by
/// itself.
fn note_issued(world: &mut World, host: &str) {
    let now = world.now();
    let certs = &mut world.config.certs;
    let times = certs.issued.entry(host.to_owned()).or_default();
    times.push(now);
    if times.len() >= MOST_IN_A_WEEK {
        let next_try = times[times.len() - MOST_IN_A_WEEK].plus(WEEK);
        certs.retries.insert(
            host.to_owned(),
            Retry {
                failures: 0,
                next_try,
                reason: format!(
                    "Havn got {MOST_IN_A_WEEK} certificates for this name within a week, and Let's Encrypt gives no more than 5"
                ),
            },
        );
    }
}

/// Records that asking for `host` failed with `error`: the whole
/// installation waits out a rate limit; any other failure is tried again
/// later, the certificate in use staying.
fn failed(world: &mut World, host: &str, error: &IssueError) {
    let now = world.now();
    let reason = match error {
        IssueError::RateLimited { until } => {
            world.data.config.rate_limited_until =
                Some(until.unwrap_or_else(|| now.plus(RATE_LIMIT_WAIT)));
            return;
        }
        IssueError::NoAccount | IssueError::Refused(_) => error.to_string(),
    };
    if keeps_its_own(world, host) {
        return;
    }
    let retries = &mut world.config.certs.retries;
    let retry = Retry::after(retries.get(host), &reason, now);
    let next_try = retry.next_try;
    tracing::warn!(host, %reason, "no certificate could be got");
    retries.insert(host.to_owned(), retry);
    let Some(owner) = world.data.config.owner_of(host).map(str::to_owned) else {
        return;
    };
    if let Some(domain) = find_mut(world, host) {
        let failing = |earlier: Option<&Failing>| {
            Some(Failing {
                since: earlier.map_or(now, |earlier| earlier.since),
                reason: reason.clone(),
                next_try,
            })
        };
        match (&mut domain.state, &mut domain.cert) {
            (_, Cert::LetsEncrypt { failing: slot, .. })
            | (DomainState::Issuing { failing: slot, .. }, _) => {
                *slot = failing(slot.as_ref());
            }
            (_, Cert::Own { .. }) => {
                domain.switch_failing = failing(domain.switch_failing.as_ref());
            }
            _ => {}
        }
    }
    world.audit(
        "issue_certificate",
        &format!("{owner}: {host}"),
        audit::Result::Failed(reason),
        "",
    );
}

/// How long to wait after `failures` failed attempts in a row.
fn retry_after(failures: u32) -> Duration {
    let doublings = failures.saturating_sub(1).min(10);
    (FIRST_RETRY * 2u32.pow(doublings)).min(LONGEST_RETRY)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failures_wait_longer_each_time_up_to_twelve_hours() {
        let minutes = |failures| retry_after(failures).as_secs() / 60;
        assert_eq!(
            [1, 2, 3, 4, 7, 8, 30].map(minutes),
            [10, 20, 40, 80, 640, 720, 720]
        );
    }
}

//! The credentials of DNS providers, which prove wildcards, and the
//! records put with them.
//!
//! - An app has one for its wildcard domains, Havn one for the wildcard
//!   over the default addresses. It is locked with the installation's key
//!   like every other secret, never shown, and forgotten when it is
//!   removed or replaced or its app is deleted.
//! - A new one is tried with its provider off the tick; what is known
//!   about it is in the snapshot ([`DnsCredential`]). Until it is accepted
//!   the one before it stays in use. One that is rejected is not kept; one
//!   that the provider says nothing about is tried again, waiting longer
//!   each time.
//! - One in use that the provider stops taking is found out when a record
//!   is refused, and is rejected then like a new one.
//! - Every record is written down before it is put ([`remember`]) and
//!   crossed out once it is taken away. The job that put it does that; one
//!   that still stands after it, or after a restart half-way, is taken
//!   away here ([`clear_up`]), also tried again until it works.

use std::collections::{BTreeMap, BTreeSet};

use havn_ui_contract::data::config::{DnsCredential, Failing, HAVN};
use havn_ui_contract::data::{Outcome, Refusal, Why, audit};
use serde::{Deserialize, Serialize};

use super::certs::Retry;
use crate::secrets::Sealed;
use crate::system::Relock;
use crate::tls::{Credential, DnsAccount, DnsError, Job, News, Put};
use crate::world::World;

/// What this part keeps beside the snapshot.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Keep {
    /// The ones in use, by whose they are: an app, or [`HAVN`].
    #[serde(default)]
    credentials: BTreeMap<String, Kept>,
    /// The ones set last, while their providers have not accepted them.
    #[serde(default)]
    untried: BTreeMap<String, Kept>,
    /// Records that were put and not taken away yet.
    #[serde(default)]
    records: Vec<Standing>,

    // What follows is rebuilt on every start, not kept on disk.
    /// Whose credential is being tried.
    #[serde(skip)]
    trying: BTreeSet<String>,
    /// Whose provider gave no answer, and when it is asked again.
    #[serde(skip)]
    retries: BTreeMap<String, Retry>,
    /// A record is being taken away.
    #[serde(skip)]
    clearing: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Kept {
    provider: String,
    token: Sealed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Standing {
    put: Put,
    /// Set once taking it away has failed.
    #[serde(default)]
    retry: Option<Retry>,
}

impl Keep {
    /// Whether anything locked with the key is kept.
    pub(crate) fn holds_secrets(&self) -> bool {
        !self.credentials.is_empty() || !self.untried.is_empty()
    }

    /// Every credential locked again by `relock`; or what did not open.
    pub(crate) fn relocked(&self, relock: &Relock<'_>) -> Result<Relocked, String> {
        let again = |kept: &BTreeMap<String, Kept>| {
            kept.iter()
                .map(|(owner, kept)| {
                    let token = relock(&kept.token, &context(owner))
                        .ok_or_else(|| format!("The DNS credential of {owner}"))?;
                    let provider = kept.provider.clone();
                    Ok((owner.clone(), Kept { provider, token }))
                })
                .collect::<Result<_, String>>()
        };
        Ok(Relocked {
            credentials: again(&self.credentials)?,
            untried: again(&self.untried)?,
        })
    }

    pub(crate) fn relock_with(&mut self, relocked: Relocked) {
        self.credentials = relocked.credentials;
        self.untried = relocked.untried;
    }

    /// Credentials go with their app.
    pub(super) fn retain(&mut self, known: impl Fn(&str) -> bool) {
        let stays = |owner: &str| owner == HAVN || known(owner);
        self.credentials.retain(|owner, _| stays(owner));
        self.untried.retain(|owner, _| stays(owner));
        self.retries.retain(|owner, _| stays(owner));
    }

    /// Whether a record is being taken away. Providers replace all records
    /// of a name together, so nothing else changes any meanwhile.
    pub(super) fn is_clearing(&self) -> bool {
        self.clearing
    }

    /// The server's clock was ahead: nothing waits longer than if it had
    /// failed now.
    pub(super) fn clock_set_back(&mut self, now: havn_types::Timestamp) {
        let of_records = self.records.iter_mut().filter_map(|it| it.retry.as_mut());
        for retry in self.retries.values_mut().chain(of_records) {
            retry.clock_set_back(now);
        }
    }
}

/// Every credential of [`Keep`], locked again with a new key.
pub(crate) struct Relocked {
    credentials: BTreeMap<String, Kept>,
    untried: BTreeMap<String, Kept>,
}

fn context(owner: &str) -> String {
    format!("DNS credential of {owner}")
}

/// The credential of `owner` that is in use, in clear, if there is one and
/// it opens.
pub(super) fn credential(world: &World, owner: &str) -> Option<Credential> {
    open(world, owner, &world.config.dns.credentials)
}

/// The same of the one that was set last and is not accepted yet.
fn untried(world: &World, owner: &str) -> Option<Credential> {
    open(world, owner, &world.config.dns.untried)
}

fn open(world: &World, owner: &str, kept: &BTreeMap<String, Kept>) -> Option<Credential> {
    let kept = kept.get(owner)?;
    let token = world.unseal(&kept.token, &context(owner))?;
    Some(Credential {
        owner: owner.to_owned(),
        account: DnsAccount {
            provider: kept.provider.clone(),
            token,
        },
    })
}

pub fn set(world: &mut World, owner: &str, provider: &str, token: &str) -> Outcome {
    super::known_owner(world, owner)?;
    let proxy = world.setting.proxy;
    let place = &world.data.system.installation;
    let config = &world.data.config;
    config.check_new_dns(owner, provider, token, place, proxy)?;
    if world.setting.tls.dns.is_none() {
        return Refusal::err(
            Why::Refused,
            "This server cannot reach DNS providers. Nothing was changed.",
        );
    }
    let Some(token) = world.seal(token.trim(), &context(owner)) else {
        return Refusal::err(
            Why::Failed,
            "Havn has no key loaded, so it cannot keep a credential. Nothing was changed.",
        );
    };
    let kept = Kept {
        provider: provider.to_owned(),
        token,
    };
    let dns = &mut world.config.dns;
    dns.retries.remove(owner);
    dns.untried.insert(owner.to_owned(), kept);
    let now = world.now();
    Ok(world.data.config.dns_set(owner, provider, proxy, now))
}

pub fn remove(world: &mut World, owner: &str) -> Outcome {
    super::known_owner(world, owner)?;
    let now = world.now();
    let receipt = world.data.config.dns_removed(owner, now)?;
    let dns = &mut world.config.dns;
    dns.credentials.remove(owner);
    dns.untried.remove(owner);
    dns.retries.remove(owner);
    Ok(receipt)
}

/// Writes `put` down, before it is put. An attempt after one that left its
/// record behind can come to the same record: an authority hands out an
/// order again that nobody finished.
pub(crate) fn remember(world: &mut World, put: &Put) {
    let records = &mut world.config.dns.records;
    if !records.iter().any(|standing| standing.put == *put) {
        records.push(Standing {
            put: put.clone(),
            retry: None,
        });
    }
}

/// Takes in what the jobs learnt, then has new credentials tried.
pub fn tick(world: &mut World, news: &[News]) {
    for news in news {
        settle(world, news);
    }
    try_new(world);
}

/// Asks the providers about the credentials nothing is known of yet.
fn try_new(world: &mut World) {
    let now = world.now();
    let config = &world.data.config;
    let owners = config.apps.iter().map(|config| config.app.as_str());
    let due: Vec<String> = owners
        .chain([HAVN])
        .filter(|owner| matches!(config.dns_of(owner).last(), DnsCredential::Checking { .. }))
        .filter(|owner| {
            let dns = &world.config.dns;
            let waits = dns
                .retries
                .get(*owner)
                .is_some_and(|retry| retry.waits(now));
            !waits && !dns.trying.contains(*owner)
        })
        .map(str::to_owned)
        .collect();
    for owner in due {
        match untried(world, &owner) {
            Some(credential) => {
                world.config.dns.trying.insert(owner);
                world.config.certs.hand_out(Job::Try(credential));
            }
            // The key that locked it is gone.
            None => {
                let last = world.data.config.dns_of(&owner).last().provider();
                let provider = last.unwrap_or_default().to_owned();
                let reason = "Havn cannot open it any more: set it again";
                rejected(world, &owner, provider, reason);
            }
        }
    }
}

/// The credential of `owner` that was set last is no good, so it is not
/// kept either.
fn rejected(world: &mut World, owner: &str, provider: String, reason: &str) {
    let dns = &mut world.config.dns;
    dns.untried.remove(owner);
    dns.retries.remove(owner);
    audit_try(
        world,
        owner,
        &provider,
        audit::Result::Failed(reason.to_owned()),
    );
    let reason = reason.to_owned();
    let last = DnsCredential::Rejected { provider, reason };
    let now = world.now();
    world.data.config.dns_tried(owner, last, now);
}

/// Writes down what came of trying a credential.
fn audit_try(world: &mut World, owner: &str, provider: &str, result: audit::Result) {
    let target = format!("{owner}: {provider}");
    world.audit("try_dns_credential", &target, result, "");
}

/// Takes away one record that an earlier job left behind, when no
/// certificate is being asked for: the record may be the one that proves
/// it. Comes after asking for certificates, so that a record which cannot
/// be taken away holds up none.
pub fn clear_up(world: &mut World) {
    let now = world.now();
    if world.config.certs.is_asking() || world.config.dns.clearing {
        return;
    }
    let dns = &world.config.dns;
    let due = dns.records.iter().find(|Standing { put, retry }| {
        let waits = retry.as_ref().is_some_and(|retry| retry.waits(now));
        // The one being tried may be good for it.
        let undecided =
            !dns.credentials.contains_key(&put.owner) && dns.untried.contains_key(&put.owner);
        !waits && !undecided
    });
    let Some(put) = due.map(|standing| standing.put.clone()) else {
        return;
    };
    let credential = credential(world, &put.owner);
    match credential.filter(|credential| credential.account.provider == put.provider) {
        Some(credential) => {
            world.config.dns.clearing = true;
            let job = Job::TakeAway { put, credential };
            world.config.certs.hand_out(job);
        }
        None => {
            let why = format!("the credential for {} is gone", put.provider);
            give_up(world, &put, &why);
        }
    }
}

/// Nobody can take the record away with what Havn has: that is said, and
/// not tried again.
fn give_up(world: &mut World, put: &Put, why: &str) {
    let result = audit::Result::Failed(format!(
        "{why}, so its TXT record {} stays there until someone deletes it",
        put.record.value
    ));
    audit_record(world, put, result);
    cross_out(world, put);
}

fn audit_record(world: &mut World, put: &Put, result: audit::Result) {
    let target = format!("{}: {}", put.owner, put.record.name);
    world.audit("take_away_dns_record", &target, result, "");
}

fn cross_out(world: &mut World, put: &Put) {
    let records = &mut world.config.dns.records;
    records.retain(|standing| standing.put != *put);
}

/// Takes in what one job learnt.
fn settle(world: &mut World, news: &News) {
    match news {
        News::Tried {
            credential: tried,
            answer,
        } => {
            world.config.dns.trying.remove(&tried.owner);
            // Replaced or removed meanwhile: that one is not asked about.
            if untried(world, &tried.owner).as_ref() == Some(tried) {
                answered(world, tried, answer);
            }
        }
        News::NotTaken {
            credential: lost,
            reason,
        } => {
            if credential(world, &lost.owner).as_ref() == Some(lost) {
                not_taken(world, lost, reason);
            }
        }
        News::NotPut(put) => {
            // One that could not be taken away before may still stand.
            let records = &mut world.config.dns.records;
            records.retain(|standing| standing.put != *put || standing.retry.is_some());
        }
        News::TookAway(put) => {
            world.config.dns.clearing = false;
            cross_out(world, put);
        }
        News::LeftBehind { put, error } => {
            world.config.dns.clearing = false;
            left_behind(world, put, error);
        }
        News::Looked { .. }
        | News::Registered { .. }
        | News::Issued { .. }
        | News::Failed { .. } => {}
    }
}

fn answered(world: &mut World, tried: &Credential, answer: &Result<(), DnsError>) {
    let (owner, provider) = (&tried.owner, tried.account.provider.clone());
    let now = world.now();
    match answer {
        Ok(()) => {
            let dns = &mut world.config.dns;
            dns.retries.remove(owner);
            if let Some(kept) = dns.untried.remove(owner) {
                dns.credentials.insert(owner.clone(), kept);
            }
            audit_try(world, owner, &provider, audit::Result::Succeeded);
            super::certs::start_over(world, owner);
            let accepted = DnsCredential::accepted(provider);
            world.data.config.dns_tried(owner, accepted, now);
        }
        Err(DnsError::Rejected(reason)) => rejected(world, owner, provider, reason),
        Err(DnsError::NoZone(reason) | DnsError::Failed(reason)) => {
            let retries = &mut world.config.dns.retries;
            let retry = Retry::after(retries.get(owner), reason, now);
            retries.insert(owner.clone(), retry.clone());
            let since = match world.data.config.dns_of(owner).last() {
                DnsCredential::Checking {
                    failing: Some(failing),
                    ..
                } => failing.since,
                _ => now,
            };
            let failing = Some(Failing {
                since,
                reason: reason.clone(),
                next_try: retry.next_try,
            });
            let last = DnsCredential::Checking { provider, failing };
            world.data.config.dns_tried(owner, last, now);
        }
    }
}

/// `lost`, the credential in use, was accepted once and is no good any
/// more: it expired, or someone took it back at the provider.
fn not_taken(world: &mut World, lost: &Credential, reason: &str) {
    let owner = &lost.owner;
    world.config.dns.credentials.remove(owner);
    let result = audit::Result::Failed(reason.to_owned());
    audit_try(world, owner, &lost.account.provider, result);
    let now = world.now();
    world.data.config.dns_lost(owner, reason, now);
}

fn left_behind(world: &mut World, put: &Put, error: &DnsError) {
    let reason = error.reason();
    tracing::warn!(
        record = put.record.name,
        reason,
        "a DNS record could not be taken away"
    );
    if matches!(error, DnsError::NoZone(_)) {
        let why = format!(
            "the credential for {} does not reach the zone it is in",
            put.provider
        );
        return give_up(world, put, &why);
    }
    let now = world.now();
    let mut first = false;
    // An earlier Havn could write the same record down twice.
    let records = world.config.dns.records.iter_mut();
    for standing in records.filter(|standing| standing.put == *put) {
        first |= standing.retry.is_none();
        standing.retry = Some(Retry::after(standing.retry.as_ref(), reason, now));
    }
    if first {
        let result = format!("{}: {reason}. Havn keeps trying", put.provider);
        audit_record(world, put, audit::Result::Failed(result));
    }
}

//! Where names point, and their certificates: got from Let's Encrypt and
//! renewed, or uploaded.

use std::collections::BTreeSet;
use std::time::Duration;

use havn_types::Timestamp;
use havn_ui_core::data::config::{Cert, Domain, DomainState, EXPIRY_WARNING_DAYS};
use havn_ui_core::data::{Outcome, Receipt, Refusal, Why};

use super::{DAY, Keep, entry, known};
use crate::World;

/// Seconds a DNS check takes, and the issuing of a certificate after it.
const DNS_CHECK_SECS: i64 = 6;
const ISSUE_SECS: i64 = 4;
/// How long a certificate from Let's Encrypt lasts.
const LIFETIME_DAYS: u64 = 90;
const RETRY_HOURS: u64 = 12;
pub const CAA_REASON: &str =
    "the domain's CAA record only allows another certificate authority (digicert.com)";

/// What is wrong with an uploaded certificate.
#[derive(Clone, Copy, Debug, Default)]
pub enum Fault {
    #[default]
    Nothing,
    KeyDoesNotMatch,
    OtherDomain,
    ExpiresSoon,
}

pub fn check(world: &mut World, app: &str, host: &str) -> Outcome {
    known(world, app)?;
    let now = world.now();
    let domain = world.data.config.known_domain_mut(app, host)?;
    match domain.state {
        DomainState::PointsElsewhere { .. } | DomainState::CheckingDns { .. } => {
            domain.state = DomainState::CheckingDns { since: now };
            Ok(Receipt::silent())
        }
        DomainState::NeedsCredential | DomainState::CredentialRejected => Err(Refusal::new(
            Why::Refused,
            format!(
                "{host} is a wildcard: it is proven through the DNS provider, which needs a credential first."
            ),
        )),
        _ if domain.is_wildcard() => Ok(Receipt::note(format!(
            "{host} is a wildcard: it is proven through the DNS provider, not by where it points."
        ))),
        DomainState::Issuing { .. } | DomainState::Serving => Ok(Receipt::note(format!(
            "{host} needs no check: it pointed here before, or has a certificate of its own."
        ))),
        DomainState::Covered => Ok(Receipt::note(format!(
            "{host} is covered by the wildcard certificate over every default address."
        ))),
    }
}

pub fn renew(world: &mut World, app: &str, host: &str) -> Outcome {
    known(world, app)?;
    let now = world.now();
    let clock = world.data.session.clock;
    let limited = world
        .data
        .config
        .rate_limited_until
        .filter(|until| *until > now);
    let fixed = world.config.caa_fixed;
    let config = &mut world.data.config;
    if let Some(why) = config.unproven(config.known_domain(app, host)?) {
        return Err(Refusal::new(
            Why::Refused,
            format!("{host} cannot be renewed: {why}."),
        ));
    }
    let domain = config.known_domain_mut(app, host)?;
    let Cert::LetsEncrypt { expires, failing } = &mut domain.cert else {
        return Err(Refusal::new(
            Why::Refused,
            match domain.cert {
                Cert::Own { .. } => format!(
                    "{host} uses a certificate you uploaded. Havn does not renew it: upload a new one."
                ),
                _ => format!(
                    "{host} has no certificate yet. It gets one as soon as the name points here."
                ),
            },
        ));
    };
    if let Some(until) = limited {
        return Err(Refusal::new(
            Why::Failed,
            format!(
                "Let's Encrypt is not issuing until {}. Havn tries again then.",
                clock.time(until)
            ),
        ));
    }
    let next_try = now.plus(Duration::from_secs(RETRY_HOURS * 3_600));
    match failing {
        Some(still) if !fixed => {
            still.next_try = next_try;
            Err(Refusal::new(
                Why::Failed,
                format!(
                    "Let's Encrypt refused again: {}. The certificate in use is unchanged. Next try at {}.",
                    still.reason,
                    clock.short(now, next_try)
                ),
            ))
        }
        _ => {
            *failing = None;
            *expires = now.plus(Duration::from_secs(LIFETIME_DAYS * DAY));
            Ok(Receipt::note(format!(
                "Renewed. {host} is good until {}.",
                clock.date(*expires)
            )))
        }
    }
}

pub fn upload(world: &mut World, app: &str, host: &str, certificate: &str, key: &str) -> Outcome {
    world.app(app)?;
    if !certificate.contains("-----BEGIN CERTIFICATE-----") {
        return Err(Refusal::new(
            Why::Invalid,
            "That is not a certificate in PEM form: it starts with -----BEGIN CERTIFICATE-----. Nothing was changed.",
        ));
    }
    if !(key.contains("-----BEGIN") && key.contains("PRIVATE KEY-----")) {
        return Err(Refusal::new(
            Why::Invalid,
            "That is not a private key in PEM form: it starts with -----BEGIN PRIVATE KEY-----. Nothing was changed.",
        ));
    }
    let now = world.now();
    let clock = world.data.session.clock;
    entry(world, app).known_domain(host)?;
    let fault = std::mem::take(&mut world.config.next_certificate);
    let left = match fault {
        Fault::KeyDoesNotMatch => {
            return Err(Refusal::new(
                Why::Invalid,
                "The private key does not belong to this certificate. Nothing was changed.",
            ));
        }
        Fault::OtherDomain => {
            return Err(Refusal::new(
                Why::Invalid,
                format!(
                    "The certificate is for shop.example.org and does not cover {host}. Nothing was changed."
                ),
            ));
        }
        Fault::ExpiresSoon => 12,
        Fault::Nothing => 200,
    };
    let expires = now.plus(Duration::from_secs(left * DAY));
    if let Ok(domain) = world.data.config.known_domain_mut(app, host) {
        domain.cert = Cert::Own {
            issuer: "Example Trust CA".to_owned(),
            expires,
        };
        domain.switching = false;
        // With a certificate in hand nothing has to be proven any more, not
        // where the name points either: a CDN may answer for it.
        domain.state = DomainState::Serving;
    }
    let warning = if (left as i64) < EXPIRY_WARNING_DAYS {
        " That is soon: plan the next one now."
    } else {
        ""
    };
    Ok(Receipt::note(format!(
        "Stored the certificate for {host}. It ends on {}; Havn does not renew it and warns you 30 days before.{warning}",
        clock.date(expires)
    )))
}

pub fn use_lets_encrypt(world: &mut World, app: &str, host: &str) -> Outcome {
    world.app(app)?;
    let now = world.now();
    let accepted = world.data.config.dns_of(app).is_accepted();
    let domain = world.data.config.known_domain_mut(app, host)?;
    if !matches!(domain.cert, Cert::Own { .. }) {
        return Err(Refusal::new(
            Why::Conflict,
            format!("{host} has no uploaded certificate to give up."),
        ));
    }
    if domain.is_wildcard() && !accepted {
        return Err(Refusal::new(
            Why::Refused,
            format!(
                "{host} is a wildcard: Let's Encrypt can only issue for it once a DNS credential is set. The uploaded certificate stays in use."
            ),
        ));
    }
    if domain.state == DomainState::Serving {
        domain.state = DomainState::Issuing {
            since: now,
            failing: None,
        };
    }
    domain.switching = true;
    Ok(Receipt::note(format!(
        "Asking Let's Encrypt for {host}. Your certificate stays in use until the new one arrives, then it and its key are deleted."
    )))
}

/// Brings https for the default addresses in line with the apps there are
/// and Havn's DNS credential.
pub fn arrange_default_addresses(world: &mut World) {
    let now = world.now();
    let apps: Vec<String> = world.data.apps.iter().map(|app| app.name.clone()).collect();
    let data = &mut *world.data;
    data.config.arrange_default_addresses(
        &apps,
        &data.system.installation,
        data.capabilities.proxy,
        now,
    );
}

pub fn tick(world: &mut World) {
    arrange_default_addresses(world);
    let now = world.now();
    let (data, keep) = (&mut world.data.config, &mut world.config);
    let limited = data.rate_limited_until.is_some();
    let waiting = data.domains().filter(|domain| domain.switching);
    let provable: BTreeSet<String> = waiting
        .filter(|domain| data.unproven(domain).is_none())
        .map(|domain| domain.host.clone())
        .collect();
    for domain in data.domains_mut() {
        // It was asked to take over while it could not be proven.
        if domain.state == DomainState::Serving && provable.contains(&domain.host) {
            domain.state = DomainState::Issuing {
                since: now,
                failing: None,
            };
        }
        carry_on(domain, keep, limited, now);
        if !limited {
            renew_again(domain, keep.caa_fixed, now);
        }
    }
}

/// Moves `domain` on: from the DNS check to issuing, from issuing to
/// serving. `limited` says that Let's Encrypt issues nothing for now.
fn carry_on(domain: &mut Domain, keep: &mut Keep, limited: bool, now: Timestamp) {
    let waited = |since: Timestamp| (now.as_millis() - since.as_millis()) / 1_000;
    let has_own = matches!(domain.cert, Cert::Own { .. });
    match domain.state {
        DomainState::CheckingDns { since } if waited(since) >= DNS_CHECK_SECS => {
            domain.state = if std::mem::take(&mut keep.dns_fails) {
                DomainState::PointsElsewhere {
                    found: "203.0.113.9".to_owned(),
                    checked: now,
                }
            } else if has_own && !domain.switching {
                DomainState::Serving
            } else {
                DomainState::Issuing {
                    since: now,
                    failing: None,
                }
            };
        }
        DomainState::Issuing { since, .. } if waited(since) >= ISSUE_SECS && !limited => {
            domain.state = DomainState::Serving;
            if domain.switching || !has_own {
                domain.cert = Cert::LetsEncrypt {
                    expires: now.plus(Duration::from_secs(LIFETIME_DAYS * DAY)),
                    failing: None,
                };
                domain.switching = false;
            }
        }
        _ => {}
    }
}

/// The twelve-hourly retry of a renewal that keeps failing.
fn renew_again(domain: &mut Domain, fixed: bool, now: Timestamp) {
    if let Cert::LetsEncrypt { expires, failing } = &mut domain.cert
        && let Some(still) = failing
        && still.next_try <= now
    {
        if fixed {
            *failing = None;
            *expires = now.plus(Duration::from_secs(LIFETIME_DAYS * DAY));
        } else {
            still.next_try = now.plus(Duration::from_secs(RETRY_HOURS * 3_600));
        }
    }
}

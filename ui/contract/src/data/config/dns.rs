//! The credential of a DNS provider: what Havn proves a wildcard with.
//!
//! An app has one for its own wildcard domains, Havn one for the wildcard
//! over the default addresses. The credential itself never reaches a
//! screen; what is known about it does.

use havn_types::Timestamp;
use serde::{Deserialize, Serialize};

use super::{Cert, Data, Domain, DomainState, Failing, HAVN};
use crate::data::system::Installation;
use crate::data::{Outcome, Receipt, Refusal, Why};

/// The provider whose credential has two parts.
pub const ROUTE_53: &str = "Route 53";

/// The DNS providers Havn can prove a wildcard with.
pub const DNS_PROVIDERS: [&str; 4] = ["Cloudflare", ROUTE_53, "deSEC", "Gandi"];

/// What to type as the credential of `provider`.
pub fn dns_credential_help(provider: &str) -> &'static str {
    match provider {
        "Cloudflare" => {
            "An API token with the permissions Zone, Zone, Read and Zone, DNS, Edit for the domain."
        }
        ROUTE_53 => {
            "An access key id and its secret with a colon between them, the id first, as in AKIA...:wJalr..."
        }
        "Gandi" => "A personal access token that may manage the domain's technical settings.",
        _ => "An API token that may edit the domain's records.",
    }
}

/// The access key id and the secret in a credential for [`ROUTE_53`]. The
/// id is sent and repeated in clear, so what does not look like one is not
/// taken for it: the secret may have been typed first.
pub fn access_key(token: &str) -> Option<(&str, &str)> {
    let (id, secret) = token.split_once(':')?;
    let (id, secret) = (id.trim(), secret.trim());
    let is_id = (16..=128).contains(&id.len())
        && id
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit());
    (is_id && !secret.is_empty()).then_some((id, secret))
}

/// Refuses a credential for a DNS provider that Havn cannot try.
pub fn check_dns_credential(provider: &str, token: &str) -> Result<(), Refusal> {
    if !DNS_PROVIDERS.contains(&provider) {
        return Refusal::err(Why::Invalid, "Havn does not know that DNS provider.");
    }
    let token = token.trim();
    if token.is_empty() {
        return Refusal::err(Why::Invalid, "A credential needs the provider's API token.");
    }
    // Spaces around the colon do no harm.
    let (first, second) = match provider {
        ROUTE_53 => token.split_once(':').unwrap_or((token, "")),
        _ => (token, ""),
    };
    let in_one_piece = |part: &str| part.trim().chars().all(|c| c.is_ascii_graphic());
    if !in_one_piece(first) || !in_one_piece(second) {
        return Refusal::err(
            Why::Invalid,
            "There is a space, a line break or a character in the credential that none has. Copy it again in one piece.",
        );
    }
    if provider == ROUTE_53 && access_key(token).is_none() {
        return Refusal::err(
            Why::Invalid,
            "For Route 53, type the access key id and its secret with a colon between them, the id first: it is 16 to 128 capital letters and digits.",
        );
    }
    Ok(())
}

/// What is known about the credential of an app, or of Havn itself.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum DnsCredential {
    #[default]
    None,
    /// The provider is being asked whether it is good.
    Checking {
        provider: String,
        /// The provider gave no answer, and when it is asked again.
        #[serde(default)]
        failing: Option<Failing>,
    },
    /// It is in use.
    Accepted {
        provider: String,
        /// One that was set since: being tried, or rejected. Only once it is
        /// accepted does it take the place of the one in use.
        #[serde(default)]
        next: Option<Box<DnsCredential>>,
    },
    Rejected {
        provider: String,
        reason: String,
    },
}

impl DnsCredential {
    /// One in use, and none set since.
    pub fn accepted(provider: impl Into<String>) -> Self {
        DnsCredential::Accepted {
            provider: provider.into(),
            next: None,
        }
    }

    pub fn provider(&self) -> Option<&str> {
        match self {
            DnsCredential::None => None,
            DnsCredential::Checking { provider, .. }
            | DnsCredential::Accepted { provider, .. }
            | DnsCredential::Rejected { provider, .. } => Some(provider),
        }
    }

    /// Whether there is one in use.
    pub fn is_accepted(&self) -> bool {
        matches!(self, DnsCredential::Accepted { .. })
    }

    /// The one that was set last.
    pub fn last(&self) -> &Self {
        match self {
            DnsCredential::Accepted {
                next: Some(next), ..
            } => next,
            only => only,
        }
    }

    /// Where a wildcard without a certificate stands, given this.
    pub fn wildcard_state(&self, now: Timestamp) -> DomainState {
        match self {
            DnsCredential::None | DnsCredential::Checking { .. } => DomainState::NeedsCredential,
            DnsCredential::Accepted { .. } => DomainState::Issuing {
                since: now,
                failing: None,
            },
            DnsCredential::Rejected { .. } => DomainState::CredentialRejected,
        }
    }
}

impl Data {
    /// What is known about the credential of `owner`, an app or [`HAVN`].
    pub fn dns_of(&self, owner: &str) -> &DnsCredential {
        static NONE: DnsCredential = DnsCredential::None;
        if owner == HAVN {
            return &self.own_dns;
        }
        self.of(owner).map_or(&NONE, |config| &config.dns)
    }

    /// Why nothing can prove the wildcard `domain` any more, so that Let's
    /// Encrypt neither renews its certificate nor takes over from an
    /// uploaded one. `None` when that is not so.
    pub fn unproven(&self, domain: &Domain) -> Option<String> {
        let from_lets_encrypt = matches!(domain.cert, Cert::LetsEncrypt { .. }) || domain.switching;
        if !domain.is_wildcard() || !from_lets_encrypt {
            return None;
        }
        match self.dns_of(self.owner_of(&domain.host)?) {
            DnsCredential::None => Some("there is no DNS credential to prove it with".to_owned()),
            DnsCredential::Rejected { provider, .. } => {
                Some(format!("{provider} rejected the DNS credential"))
            }
            DnsCredential::Checking { .. } | DnsCredential::Accepted { .. } => None,
        }
    }

    /// Refuses a credential for the wildcards of `owner` that cannot be
    /// tried, or that would do nothing on `place`. `proxy` says whether
    /// Havn's proxy runs.
    pub fn check_new_dns(
        &self,
        owner: &str,
        provider: &str,
        token: &str,
        place: &Installation,
        proxy: bool,
    ) -> Result<(), Refusal> {
        check_dns_credential(provider, token)?;
        match self.useless_dns(place, proxy) {
            Some(why) if owner == HAVN => Refusal::err(Why::Refused, why),
            _ => Ok(()),
        }
    }

    /// Records that a credential for `provider` was set for `owner` and is
    /// being tried, and says so.
    pub fn dns_set(&mut self, owner: &str, provider: &str, proxy: bool, now: Timestamp) -> Receipt {
        let mut note = format!(
            "Trying the credential with {provider}. This page says in a moment whether it was accepted."
        );
        if self.dns_of(owner).is_accepted() {
            note += " Until it is, the one before it stays in use.";
        }
        if !proxy {
            note +=
                " The reverse proxy is off on this server, so no certificate is asked for with it.";
        }
        let provider = provider.to_owned();
        let trying = DnsCredential::Checking {
            provider,
            failing: None,
        };
        self.dns_tried(owner, trying, now);
        Receipt::note(note)
    }

    /// Records what is known about `last`, the credential that was set last
    /// for `owner`. One in use stays in use unless `last` was accepted.
    pub fn dns_tried(&mut self, owner: &str, last: DnsCredential, now: Timestamp) {
        let in_use = match self.dns_of(owner) {
            DnsCredential::Accepted { provider, .. } if !last.is_accepted() => {
                Some(provider.clone())
            }
            _ => None,
        };
        match in_use {
            // Nothing changes for the wildcards.
            Some(provider) => {
                *self.dns_of_mut(owner) = DnsCredential::Accepted {
                    provider,
                    next: Some(Box::new(last)),
                };
            }
            None => self.set_dns_of(owner, last, now),
        }
    }

    /// Records that the provider does not take the credential in use any
    /// more, for `reason`. What counts then is one that is being tried, if
    /// there is one.
    pub fn dns_lost(&mut self, owner: &str, reason: &str, now: Timestamp) {
        let DnsCredential::Accepted { provider, next } = self.dns_of(owner).clone() else {
            return;
        };
        let left = match next.map(|next| *next) {
            Some(trying @ DnsCredential::Checking { .. }) => trying,
            _ => DnsCredential::Rejected {
                provider,
                reason: reason.to_owned(),
            },
        };
        self.set_dns_of(owner, left, now);
    }

    /// Records that the credential of `owner` was removed, and says so.
    pub fn dns_removed(&mut self, owner: &str, now: Timestamp) -> Outcome {
        let Some(provider) = self.dns_of(owner).provider().map(str::to_owned) else {
            return Err(Refusal::new(
                Why::Missing,
                "There is no DNS credential here (any more).",
            ));
        };
        self.set_dns_of(owner, DnsCredential::None, now);
        Ok(Receipt::note(format!(
            "The {provider} credential is forgotten. Delete it at {provider} too if nothing else uses it."
        )))
    }

    fn dns_of_mut(&mut self, owner: &str) -> &mut DnsCredential {
        if owner == HAVN {
            &mut self.own_dns
        } else {
            &mut self.of_mut(owner).dns
        }
    }

    /// Puts `dns` in place of what was known about the credential of
    /// `owner`. A wildcard that waits for its first certificate starts over
    /// with it. One that has a certificate is served with that, and if Let's
    /// Encrypt was to take over from it, it still is: once `dns` allows it.
    pub(super) fn set_dns_of(&mut self, owner: &str, dns: DnsCredential, now: Timestamp) {
        let domains = if owner == HAVN {
            &mut self.own
        } else {
            &mut self.of_mut(owner).domains
        };
        for domain in domains.iter_mut().filter(|domain| domain.is_wildcard()) {
            domain.state = match domain.cert {
                Cert::None => dns.wildcard_state(now),
                _ => DomainState::Serving,
            };
        }
        *self.dns_of_mut(owner) = dns;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "AKIAIOSFODNN7EXAMPLE";
    const SECRET: &str = "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY";

    fn now() -> Timestamp {
        Timestamp::from_millis(5_000)
    }

    fn checking(provider: &str) -> DnsCredential {
        DnsCredential::Checking {
            provider: provider.to_owned(),
            failing: None,
        }
    }

    fn rejected(provider: &str) -> DnsCredential {
        DnsCredential::Rejected {
            provider: provider.to_owned(),
            reason: "no".to_owned(),
        }
    }

    /// shop with a wildcard that has no certificate, a plain domain, and a
    /// wildcard whose uploaded certificate Let's Encrypt is to take over
    /// from.
    fn data() -> Data {
        let mut data = Data::default();
        let mut own = Domain::new("*.own.example.com", now(), DomainState::Serving);
        own.cert = Cert::Own {
            issuer: "Example Trust CA".to_owned(),
            expires: now(),
        };
        own.switching = true;
        data.of_mut("shop").domains = vec![
            Domain::new("*.example.com", now(), DomainState::NeedsCredential),
            Domain::new(
                "example.com",
                now(),
                DomainState::CheckingDns { since: now() },
            ),
            own,
        ];
        data
    }

    fn states(data: &Data) -> Vec<DomainState> {
        let domains = &data.of("shop").unwrap().domains;
        domains.iter().map(|domain| domain.state.clone()).collect()
    }

    #[test]
    fn a_credential_is_in_one_piece() {
        assert!(check_dns_credential("Cloudflare", " token\r\n").is_ok());
        assert!(check_dns_credential("Cloudflare", "  ").is_err());
        assert!(check_dns_credential("Elsewhere", "token").is_err());
        for torn in [
            "to ken",
            "to\nken",
            "to\tken",
            "to\u{7f}ken",
            "to\u{200b}ken",
        ] {
            for (provider, token) in [
                ("deSEC", torn.to_owned()),
                (ROUTE_53, format!("{ID}:{torn}")),
            ] {
                let refusal = check_dns_credential(provider, &token).unwrap_err();
                assert!(refusal.message.contains("in one piece"), "{token:?}");
            }
        }
    }

    #[test]
    fn a_credential_for_route_53_has_two_parts_and_the_id_comes_first() {
        assert!(check_dns_credential(ROUTE_53, &format!("{ID}:{SECRET}")).is_ok());
        let spaced = format!(" {ID} : {SECRET} \n");
        assert!(check_dns_credential(ROUTE_53, &spaced).is_ok());
        assert_eq!(access_key(&spaced), Some((ID, SECRET)));
        for wrong in [
            ID.to_owned(),
            format!("{ID}:"),
            format!(":{SECRET}"),
            " : ".to_owned(),
            format!("{SECRET}:{ID}"),
            // A secret may happen to have neither / nor + in it.
            format!("wJalrXUtnFEMIK7MDENGbPxRfiCYEXAMPLEKEYab:{ID}"),
        ] {
            let refusal = check_dns_credential(ROUTE_53, &wrong).unwrap_err();
            assert!(refusal.message.contains("the id first"), "{wrong}");
            assert_eq!(access_key(&wrong), None, "never sent: {wrong}");
        }
    }

    #[test]
    fn a_new_credential_moves_the_wildcards_that_wait_and_no_other_domain() {
        let mut data = data();
        let accepted = DnsCredential::accepted("deSEC");
        data.dns_tried("shop", accepted.clone(), now());
        assert_eq!(data.dns_of("shop"), &accepted);
        assert_eq!(
            states(&data),
            [
                accepted.wildcard_state(now()),
                DomainState::CheckingDns { since: now() },
                DomainState::Serving,
            ]
        );
        data.dns_removed("shop", now()).unwrap();
        assert_eq!(states(&data)[0], DomainState::NeedsCredential);
        assert_eq!(data.dns_of("blog"), &DnsCredential::None);
        assert!(data.dns_removed("shop", now()).is_err());

        let gone = data.of("shop").unwrap().domains[0].clone();
        assert_eq!(data.unproven(&gone), None, "it has no certificate");
        let issued = Domain {
            cert: Cert::LetsEncrypt {
                expires: now(),
                failing: None,
            },
            ..gone
        };
        assert_eq!(
            data.unproven(&issued).as_deref(),
            Some("there is no DNS credential to prove it with")
        );
        data.dns_tried("shop", accepted, now());
        assert_eq!(data.unproven(&issued), None);
    }

    #[test]
    fn the_credential_in_use_stays_until_the_next_one_is_accepted() {
        let mut data = data();
        let first = data.dns_set("shop", "deSEC", true, now());
        assert!(!first.note.unwrap().contains("stays in use"));
        data.dns_tried("shop", DnsCredential::accepted("deSEC"), now());
        let before = states(&data);

        let later = now().plus(std::time::Duration::from_secs(60));
        let second = data.dns_set("shop", "Gandi", true, later);
        assert!(second.note.unwrap().contains("stays in use"));
        for last in [checking("Gandi"), rejected("Gandi")] {
            data.dns_tried("shop", last.clone(), later);
            let dns = data.dns_of("shop");
            assert!(dns.is_accepted());
            assert_eq!((dns.provider(), dns.last()), (Some("deSEC"), &last));
            assert_eq!(states(&data), before, "nothing starts over");
        }
        data.dns_tried("shop", DnsCredential::accepted("Gandi"), later);
        assert_eq!(data.dns_of("shop"), &DnsCredential::accepted("Gandi"));
        assert_ne!(states(&data), before);
    }

    #[test]
    fn a_credential_that_is_not_taken_any_more_makes_room_for_the_one_being_tried() {
        for (next, left) in [
            (None, rejected("deSEC")),
            (Some(rejected("Gandi")), rejected("deSEC")),
            (Some(checking("Gandi")), checking("Gandi")),
        ] {
            let mut data = data();
            data.dns_tried("shop", DnsCredential::accepted("deSEC"), now());
            if let Some(next) = next {
                data.dns_tried("shop", next, now());
            }
            data.dns_lost("shop", "no", now());
            assert_eq!(data.dns_of("shop"), &left);
            assert_eq!(states(&data)[0], left.wildcard_state(now()));
        }
    }

    #[test]
    fn a_takeover_waits_for_a_credential_that_works_and_the_reason_is_known() {
        let mut data = data();
        let takeover = |data: &Data| {
            let domain = &data.of("shop").unwrap().domains[2];
            assert!(domain.switching, "it is never dropped");
            data.unproven(domain)
        };
        data.dns_tried("shop", DnsCredential::accepted("deSEC"), now());
        assert_eq!(takeover(&data), None);
        data.dns_tried("shop", checking("deSEC"), now());
        assert_eq!(takeover(&data), None);
        data.dns_lost("shop", "no", now());
        assert_eq!(takeover(&data), None, "one is being tried");
        data.dns_tried("shop", rejected("deSEC"), now());
        assert_eq!(
            takeover(&data).as_deref(),
            Some("deSEC rejected the DNS credential")
        );
        data.dns_removed("shop", now()).unwrap();
        assert_eq!(
            takeover(&data).as_deref(),
            Some("there is no DNS credential to prove it with")
        );
    }
}

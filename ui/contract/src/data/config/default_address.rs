//! Https for the address every app has from the start,
//! `<app>.<suffix>`.
//!
//! With a DNS credential of Havn's own, one wildcard certificate for
//! `*.<suffix>` covers them all; it stands among Havn's own addresses.
//! Without one, each address gets a certificate of its own, as an app's
//! domains do. [`Data::arrange_default_addresses`] keeps both in line with
//! the apps there are, a restart or a changed setting included.

use havn_types::Timestamp;

use super::{Cert, Data, DnsCredential, Domain, DomainState};
use crate::data::system::Installation;

/// With fewer days left than this, a wildcard certificate that should long
/// have been renewed is not counted on any more: each address gets one of
/// its own.
const COVERS_FOR_DAYS: i64 = 14;

/// The address every app has from the start, under the installation's
/// suffix (`system::Installation::suffix`).
pub fn default_address(app: &str, suffix: &str) -> String {
    format!("{app}.{suffix}")
}

/// The name of the one certificate that covers every default address.
pub fn default_wildcard(suffix: &str) -> String {
    format!("*.{suffix}")
}

/// Whether a certificate authority gives certificates for names under
/// `suffix`: a domain in the public DNS, not a name that only this machine
/// or its network knows.
fn is_public_domain(suffix: &str) -> bool {
    /// Last labels that are nobody's in the public DNS.
    const PRIVATE: [&str; 10] = [
        "localhost",
        "local",
        "internal",
        "invalid",
        "example",
        "onion",
        "arpa",
        "lan",
        "home",
        "corp",
    ];
    suffix.rsplit_once('.').is_some_and(|(_, last)| {
        !PRIVATE.contains(&last) && !last.chars().all(|c| c.is_ascii_digit())
    })
}

/// Why no certificate can cover the default addresses on `place`, not even
/// a wildcard. `None` when one can. `proxy` says whether Havn's proxy runs.
pub fn no_default_certificate(place: &Installation, proxy: bool) -> Option<String> {
    if !proxy {
        Some("Havn's reverse proxy is off".to_owned())
    } else if !is_public_domain(&place.suffix) {
        Some(format!(
            "nobody gives certificates for names under {}: app_suffix in havn.toml is not a domain of yours",
            place.suffix
        ))
    } else {
        None
    }
}

/// Whether the default address of an app on `place` is served over https,
/// or is as soon as its certificate is there.
pub fn gets_https(place: &Installation, proxy: bool) -> bool {
    place.address_is_public() && no_default_certificate(place, proxy).is_none()
}

/// How far the wildcard certificate is that covers the default addresses.
#[derive(Clone, Copy, PartialEq)]
enum Cover {
    Serves,
    /// Its first certificate is being got, and nothing went wrong so far.
    OnItsWay,
    No,
}

impl Data {
    /// Why no wildcard certificate can cover the default addresses on
    /// `place`. `None` when one can.
    pub fn no_default_wildcard(&self, place: &Installation, proxy: bool) -> Option<String> {
        no_default_certificate(place, proxy).or_else(|| {
            let wildcard = default_wildcard(&place.suffix);
            self.with_domain(&wildcard)
                .map(|app| format!("{app} has {wildcard} among its domains"))
        })
    }

    /// Why a DNS credential of Havn's own would do nothing on `place`, in a
    /// sentence. `None` when it would.
    pub fn useless_dns(&self, place: &Installation, proxy: bool) -> Option<String> {
        self.no_default_wildcard(place, proxy)
            .map(|why| format!("It would do nothing: {why}."))
    }

    /// The app that has `host` among its domains. A default address can be
    /// one too: the domain may be older than the suffix.
    fn with_domain(&self, host: &str) -> Option<&str> {
        let mut apps = self.apps.iter();
        apps.find(|config| config.domain(host).is_some())
            .map(|config| config.app.as_str())
    }

    /// The certificate `app` is served with at its default address, if one
    /// is in hand: its own or the wildcard's.
    pub fn default_certificate(&self, app: &str, suffix: &str, now: Timestamp) -> Option<&Domain> {
        let own = self.of(app).and_then(|config| {
            let domain = config.domain(&default_address(app, suffix));
            config.address.as_ref().or(domain)
        });
        own.filter(|address| address.is_certified(now)).or_else(|| {
            self.default_wildcard(suffix)
                .filter(|wildcard| wildcard.is_certified(now))
        })
    }

    /// The wildcard over the default addresses, if there is to be one.
    pub fn default_wildcard(&self, suffix: &str) -> Option<&Domain> {
        let name = default_wildcard(suffix);
        self.own.iter().find(|domain| domain.host == name)
    }

    /// What stands in the way of a new certificate for `wildcard`, the one
    /// over the default addresses. `None` while one is on its way.
    pub fn held_up(&self, wildcard: &Domain) -> Option<String> {
        match &self.own_dns {
            DnsCredential::None => Some("there is no DNS credential to prove it with".to_owned()),
            DnsCredential::Rejected { provider, reason } => {
                Some(format!("{provider} rejected the DNS credential: {reason}"))
            }
            DnsCredential::Checking { provider, failing } => failing.as_ref().map(|failing| {
                format!(
                    "{provider} did not say whether the DNS credential is good: {}",
                    failing.reason
                )
            }),
            DnsCredential::Accepted { .. } => {
                let failing = match &wildcard.state {
                    DomainState::Issuing { failing, .. } => failing.as_ref(),
                    _ => wildcard.last_failure(),
                };
                failing.map(|failing| failing.reason.clone())
            }
        }
    }

    /// Brings the certificates wanted for the default addresses of `apps`
    /// in line with the installation and Havn's DNS credential.
    ///
    /// While the first wildcard certificate is on its way no address gets
    /// one of its own, and one that has its own gives it up once the
    /// wildcard is there: Let's Encrypt limits how many it gives for one
    /// domain in a week.
    pub fn arrange_default_addresses(
        &mut self,
        apps: &[String],
        place: &Installation,
        proxy: bool,
        now: Timestamp,
    ) {
        let wildcard_possible = self.no_default_wildcard(place, proxy).is_none();
        self.arrange_wildcard(apps, place, wildcard_possible, now);
        let cover = self.cover(&place.suffix, now);
        let wildcard_in_hand = self
            .default_wildcard(&place.suffix)
            .is_some_and(|wildcard| wildcard.is_certified(now));
        let own_possible = gets_https(place, proxy);
        for app in apps {
            let host = default_address(app, &place.suffix);
            let current = self.of(app).and_then(|config| config.address.as_ref());
            let current = current.filter(|address| address.host == host);
            let state = current.map(|address| &address.state);
            let has_its_own = current.is_some_and(|address| address.is_certified(now));
            // Havn's own address, or among an app's domains: that entry has
            // the certificate, and a second one would ask for it twice.
            let taken = self.own.iter().any(|domain| domain.host == host)
                || self.with_domain(&host).is_some();
            let next = match (cover, state) {
                _ if taken => None,
                (Cover::Serves, Some(DomainState::Covered)) => continue,
                (Cover::Serves, _) => Some(DomainState::Covered),
                (Cover::OnItsWay, _) => continue,
                (Cover::No, None | Some(DomainState::Covered)) if own_possible => {
                    Some(DomainState::CheckingDns { since: now })
                }
                (Cover::No, Some(DomainState::Covered)) if wildcard_in_hand => continue,
                (Cover::No, Some(_)) if own_possible || has_its_own => continue,
                // It has none and can get none.
                (Cover::No, _) => None,
            };
            if next.is_none() && self.of(app).is_none_or(|config| config.address.is_none()) {
                continue;
            }
            let config = self.of_mut(app);
            let to_https = config.address.as_ref().is_none_or(|old| old.to_https);
            config.address = next.map(|state| Domain {
                to_https,
                ..Domain::new(host, now, state)
            });
        }
    }

    /// The wildcard is there while Havn has a DNS credential to prove it
    /// with. Without one it goes, but no sooner than every app has a
    /// certificate of its own or it ended.
    fn arrange_wildcard(
        &mut self,
        apps: &[String],
        place: &Installation,
        possible: bool,
        now: Timestamp,
    ) {
        let name = default_wildcard(&place.suffix);
        let wanted = possible && self.own_dns != DnsCredential::None;
        let relied_on = || {
            apps.iter().any(|app| {
                let address = self.of(app).and_then(|config| config.address.as_ref());
                !address.is_some_and(|address| address.is_certified(now))
            })
        };
        let stays = |domain: &Domain| {
            domain.host == name && (wanted || (domain.is_certified(now) && relied_on()))
        };
        // Looked at first: nothing is written while nothing changes.
        let goes: Vec<bool> = self
            .own
            .iter()
            .map(|domain| domain.is_wildcard() && !stays(domain))
            .collect();
        if goes.contains(&true) {
            let mut goes = goes.into_iter();
            self.own.retain(|_| !goes.next().unwrap_or_default());
        }
        if wanted && self.default_wildcard(&place.suffix).is_none() {
            let state = self.own_dns.wildcard_state(now);
            self.own.push(Domain::new(name, now, state));
        }
    }

    fn cover(&self, suffix: &str, now: Timestamp) -> Cover {
        let Some(wildcard) = self.default_wildcard(suffix) else {
            return Cover::No;
        };
        if let Some(expires) = wildcard.cert.expires() {
            let left = expires.as_millis() - now.as_millis();
            let renewed = self.own_dns != DnsCredential::None;
            return if renewed && left > COVERS_FOR_DAYS * 86_400_000 {
                Cover::Serves
            } else {
                Cover::No
            };
        }
        match self.held_up(wildcard) {
            None => Cover::OnItsWay,
            Some(_) => Cover::No,
        }
    }
}

impl Domain {
    /// Whether it has a certificate that has not ended.
    pub fn is_certified(&self, now: Timestamp) -> bool {
        self.cert != Cert::None && self.cert.expires().is_none_or(|expires| expires > now)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::super::HAVN;
    use super::*;

    const DAY: Duration = Duration::from_secs(86_400);

    fn now() -> Timestamp {
        Timestamp::from_millis(1_797_695_880_000)
    }

    fn place(address: &str, suffix: &str) -> Installation {
        Installation {
            address: address.to_owned(),
            suffix: suffix.to_owned(),
            ..Installation::default()
        }
    }

    fn public() -> Installation {
        place("203.0.113.10", "apps.example.com")
    }

    fn arrange(data: &mut Data, place: &Installation, at: Timestamp) {
        let apps = ["shop".to_owned(), "blog".to_owned()];
        data.arrange_default_addresses(&apps, place, true, at);
    }

    fn certified(domain: &mut Domain, days: u32) {
        domain.state = DomainState::Serving;
        domain.cert = Cert::LetsEncrypt {
            expires: now().plus(DAY * days),
            failing: None,
        };
    }

    fn address<'a>(data: &'a Data, app: &str) -> Option<&'a Domain> {
        data.of(app)?.address.as_ref()
    }

    fn accepted() -> DnsCredential {
        DnsCredential::accepted("deSEC")
    }

    #[test]
    fn only_a_domain_the_world_knows_can_have_certificates() {
        for real in ["apps.example.com", "example.org", "203.0.113.7.sslip.io"] {
            assert_eq!(
                no_default_certificate(&place("", real), true),
                None,
                "{real}"
            );
        }
        for not in [
            "localhost",
            "apps.localhost",
            "com",
            "server.local",
            "10.0.0.1",
        ] {
            let why = no_default_certificate(&place("", not), true);
            assert!(why.is_some_and(|why| why.contains(not)), "{not}");
        }
        assert!(no_default_certificate(&public(), false).is_some());
    }

    #[test]
    fn without_a_credential_every_app_gets_a_certificate_of_its_own() {
        let mut data = Data::default();
        arrange(&mut data, &place("127.0.0.1", "apps.example.com"), now());
        arrange(&mut data, &place("203.0.113.10", "localhost"), now());
        assert!(data.apps.is_empty(), "nothing is written down for nothing");

        arrange(&mut data, &public(), now());
        let shop = address(&data, "shop").unwrap();
        assert_eq!(shop.host, "shop.apps.example.com");
        assert_eq!(shop.state, DomainState::CheckingDns { since: now() });
        assert_eq!(data.owner_of("blog.apps.example.com"), Some("blog"));
        assert!(data.own.is_empty());

        // Named after another suffix it is another name; the choice about
        // plain http stays.
        data.of_mut("shop").address.as_mut().unwrap().to_https = false;
        arrange(&mut data, &place("203.0.113.10", "example.org"), now());
        let shop = address(&data, "shop").unwrap();
        assert_eq!(
            (shop.host.as_str(), shop.to_https),
            ("shop.example.org", false)
        );
        arrange(&mut data, &place("203.0.113.10", "localhost"), now());
        assert_eq!(address(&data, "shop").map(|shop| &shop.host), None);
    }

    #[test]
    fn havns_own_address_is_not_an_apps() {
        let mut data = Data::default();
        let own = Domain::new("shop.apps.example.com", now(), DomainState::Serving);
        data.own.push(own);
        arrange(&mut data, &public(), now());
        assert!(address(&data, "shop").is_none());
        assert!(address(&data, "blog").is_some());
        assert_eq!(data.owner_of("shop.apps.example.com"), Some(HAVN));
    }

    #[test]
    fn one_wildcard_covers_them_all_while_there_is_a_credential() {
        let mut data = Data::default();
        data.set_dns_of(
            HAVN,
            DnsCredential::Checking {
                provider: "deSEC".to_owned(),
                failing: None,
            },
            now(),
        );
        arrange(&mut data, &public(), now());
        let wildcard = |data: &Data| data.default_wildcard("apps.example.com").cloned();
        assert_eq!(wildcard(&data).unwrap().state, DomainState::NeedsCredential);
        assert!(address(&data, "shop").is_none(), "it is on its way");

        data.set_dns_of(HAVN, accepted(), now());
        arrange(&mut data, &public(), now());
        assert!(matches!(
            wildcard(&data).unwrap().state,
            DomainState::Issuing { failing: None, .. }
        ));
        assert!(address(&data, "shop").is_none(), "it still is");

        certified(&mut data.own[0], 90);
        arrange(&mut data, &public(), now());
        assert_eq!(address(&data, "shop").unwrap().state, DomainState::Covered);
        let served = data.default_certificate("shop", "apps.example.com", now());
        assert_eq!(served.unwrap().host, "*.apps.example.com");

        // Not renewed for long: each gets its own before it ends.
        let late = now().plus(DAY * 77);
        arrange(&mut data, &public(), late);
        assert_eq!(
            address(&data, "shop").unwrap().state,
            DomainState::CheckingDns { since: late }
        );
        assert!(
            data.default_certificate("shop", "apps.example.com", late)
                .is_some()
        );
        assert!(wildcard(&data).is_some());
    }

    #[test]
    fn a_wildcard_nobody_can_prove_holds_nothing_up() {
        for dns in [
            DnsCredential::Rejected {
                provider: "deSEC".to_owned(),
                reason: "no".to_owned(),
            },
            DnsCredential::Checking {
                provider: "deSEC".to_owned(),
                failing: Some(super::super::Failing {
                    since: now(),
                    reason: "it is down".to_owned(),
                    next_try: now(),
                }),
            },
        ] {
            let mut data = Data::default();
            data.set_dns_of(HAVN, dns, now());
            arrange(&mut data, &public(), now());
            assert!(address(&data, "shop").is_some());
            let wildcard = data.default_wildcard("apps.example.com").unwrap();
            assert!(
                data.held_up(wildcard)
                    .is_some_and(|why| why.contains("deSEC"))
            );
        }
    }

    #[test]
    fn a_name_an_app_has_among_its_domains_is_not_asked_for_a_second_time() {
        let among = |data: &Data, host: &str| {
            let hosts = data.domains().filter(|domain| domain.host == host);
            hosts.count()
        };
        let mut data = Data::default();
        // Added while the suffix was another one.
        data.of_mut("shop").domains = vec![
            Domain::new("*.apps.example.com", now(), DomainState::NeedsCredential),
            Domain::new("blog.apps.example.com", now(), DomainState::Serving),
            Domain::new("shop.apps.example.com", now(), DomainState::Serving),
        ];
        data.set_dns_of(HAVN, accepted(), now());
        arrange(&mut data, &public(), now());
        for host in [
            "*.apps.example.com",
            "blog.apps.example.com",
            "shop.apps.example.com",
        ] {
            assert_eq!(among(&data, host), 1, "{host}");
            assert_eq!(data.owner_of(host), Some("shop"));
        }
        assert_eq!(
            data.useless_dns(&public(), true).as_deref(),
            Some("It would do nothing: shop has *.apps.example.com among its domains.")
        );
        certified(&mut data.of_mut("shop").domains[2], 60);
        let served = data.default_certificate("shop", "apps.example.com", now());
        assert_eq!(served.unwrap().host, "shop.apps.example.com");

        // Once it is given up there, all is as it always is.
        data.of_mut("shop").domains.clear();
        arrange(&mut data, &public(), now());
        assert!(data.default_wildcard("apps.example.com").is_some());
        certified(&mut data.own[0], 60);
        arrange(&mut data, &public(), now());
        assert_eq!(address(&data, "blog").unwrap().state, DomainState::Covered);
    }

    #[test]
    fn without_its_credential_the_wildcard_stays_until_every_app_has_its_own() {
        let mut data = Data::default();
        data.set_dns_of(HAVN, accepted(), now());
        arrange(&mut data, &public(), now());
        certified(&mut data.own[0], 60);
        arrange(&mut data, &public(), now());

        data.set_dns_of(HAVN, DnsCredential::None, now());
        arrange(&mut data, &public(), now());
        assert_eq!(data.own.len(), 1);
        certified(data.of_mut("shop").address.as_mut().unwrap(), 90);
        arrange(&mut data, &public(), now());
        assert_eq!(data.own.len(), 1, "blog has none yet");
        certified(data.of_mut("blog").address.as_mut().unwrap(), 90);
        arrange(&mut data, &public(), now());
        assert!(data.own.is_empty());

        // Where no app can get its own, it stays until it ends.
        let mut data = Data::default();
        let hidden = place("127.0.0.1", "apps.example.com");
        data.set_dns_of(HAVN, accepted(), now());
        arrange(&mut data, &hidden, now());
        certified(&mut data.own[0], 60);
        arrange(&mut data, &hidden, now());
        data.set_dns_of(HAVN, DnsCredential::None, now());
        arrange(&mut data, &hidden, now());
        assert_eq!(address(&data, "shop").unwrap().state, DomainState::Covered);
        arrange(&mut data, &hidden, now().plus(DAY * 61));
        assert!(data.own.is_empty());
        assert!(address(&data, "shop").is_none(), "plain http from then on");
    }

    #[test]
    fn an_address_that_can_get_no_certificate_any_more_waits_for_none() {
        let mut data = Data::default();
        arrange(&mut data, &public(), now());
        certified(data.of_mut("shop").address.as_mut().unwrap(), 60);
        let hidden = place("127.0.0.1", "apps.example.com");
        arrange(&mut data, &hidden, now());
        assert!(address(&data, "blog").is_none());
        assert!(address(&data, "shop").is_some(), "what is there is served");
        arrange(&mut data, &hidden, now().plus(DAY * 61));
        assert!(address(&data, "shop").is_none());
    }
}

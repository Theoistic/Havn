//! The DNS side of wildcard certificates: a client for each DNS provider's
//! API, that puts and takes away the TXT record which proves a name
//! (`havn_engine::tls::DnsProviders`), and the look at the zone's own name
//! servers before an authority is told to look ([`lookup`]).
//!
//! Each provider is a module of its own that knows its API and nothing
//! else. It is given the address of that API, so that its tests run it
//! against a server of their own.

mod cloudflare;
mod desec;
mod gandi;
mod http;
pub mod lookup;
mod route53;

use std::fmt;

use async_trait::async_trait;
use havn_engine::tls::{DnsAccount, DnsError, DnsProviders, TxtRecord};
use havn_ui_contract::data::config::ROUTE_53;

use http::Http;

/// What each provider's client does, with the credential as it was typed.
#[async_trait]
trait Provider: Send + Sync + fmt::Debug {
    /// Whether the provider takes `token`, and it reaches a zone.
    async fn check(&self, token: &str) -> Result<(), DnsError>;

    /// Puts `record`, beside others of the same name.
    async fn put(&self, token: &str, record: &TxtRecord) -> Result<(), DnsError>;

    /// Takes `record` away, others of the same name staying. One that is
    /// not there is no failure; a zone that is not there is one, since the
    /// record may stand in a zone that only another credential reaches.
    async fn take_away(&self, token: &str, record: &TxtRecord) -> Result<(), DnsError>;
}

/// Every provider there is a client for, at its real address.
#[derive(Debug)]
pub struct Providers {
    cloudflare: cloudflare::Cloudflare,
    route53: route53::Route53,
    desec: desec::Desec,
    gandi: gandi::Gandi,
}

impl Providers {
    pub fn new() -> anyhow::Result<Self> {
        let http = Http::new()?;
        Ok(Self {
            cloudflare: cloudflare::Cloudflare::new(http.clone(), "https://api.cloudflare.com"),
            route53: route53::Route53::new(http.clone(), "https://route53.amazonaws.com"),
            desec: desec::Desec::new(http.clone(), "https://desec.io"),
            gandi: gandi::Gandi::new(http, "https://api.gandi.net"),
        })
    }

    /// The client for the provider with this name in `DNS_PROVIDERS`.
    fn of(&self, provider: &str) -> Result<&dyn Provider, DnsError> {
        match provider {
            "Cloudflare" => Ok(&self.cloudflare),
            ROUTE_53 => Ok(&self.route53),
            "deSEC" => Ok(&self.desec),
            "Gandi" => Ok(&self.gandi),
            _ => Err(DnsError::Failed(
                "Havn does not know this DNS provider".to_owned(),
            )),
        }
    }
}

#[async_trait]
impl DnsProviders for Providers {
    async fn check(&self, account: &DnsAccount) -> Result<(), DnsError> {
        self.of(&account.provider)?.check(&account.token).await
    }

    async fn put(&self, account: &DnsAccount, record: &TxtRecord) -> Result<(), DnsError> {
        let provider = self.of(&account.provider)?;
        provider.put(&account.token, record).await
    }

    async fn take_away(&self, account: &DnsAccount, record: &TxtRecord) -> Result<(), DnsError> {
        let provider = self.of(&account.provider)?;
        provider.take_away(&account.token, record).await
    }
}

/// The zones the record `name` can be in, the closest first:
/// `_acme-challenge.apps.example.com` is in `apps.example.com` or in
/// `example.com`.
fn possible_zones(name: &str) -> impl Iterator<Item = &str> {
    std::iter::successors(name.split_once('.'), |(_, rest)| rest.split_once('.'))
        .map(|(_, zone)| zone)
        .filter(|zone| zone.contains('.'))
}

/// `name` without the zone it is in: `_acme-challenge.apps`.
fn within<'a>(name: &'a str, zone: &str) -> &'a str {
    name.strip_suffix(zone)
        .and_then(|rest| rest.strip_suffix('.'))
        .unwrap_or(name)
}

/// The account has no zone that `name` is in.
fn no_zone(name: &str) -> DnsError {
    let host = name.strip_prefix("_acme-challenge.").unwrap_or(name);
    DnsError::NoZone(format!("the account has no zone that {host} is in"))
}

/// The credential is good, and there is nothing it can be used for.
fn reaches_nothing(needs: &str) -> DnsError {
    DnsError::Rejected(format!(
        "it takes the credential, but that reaches no zone: {needs}"
    ))
}

/// A TXT value as it stands in a zone, and in every provider's API.
fn quoted(value: &str) -> String {
    format!("\"{value}\"")
}

/// `values`, as an API gave them, with `value` among them; `None` when it
/// is already.
fn with(values: &[String], value: &str) -> Option<Vec<String>> {
    let value = quoted(value);
    (!values.contains(&value)).then(|| {
        let mut values = values.to_vec();
        values.push(value);
        values
    })
}

/// `values` without `value`; `None` when it is not among them.
fn without(values: &[String], value: &str) -> Option<Vec<String>> {
    let value = quoted(value);
    let rest: Vec<String> = values
        .iter()
        .filter(|known| **known != value)
        .cloned()
        .collect();
    (rest.len() < values.len()).then_some(rest)
}

#[cfg(test)]
mod fake;

#[cfg(test)]
mod tests {
    use havn_ui_contract::data::config::DNS_PROVIDERS;

    use super::*;

    #[test]
    fn there_is_a_client_for_every_provider_the_pages_offer() {
        let providers = Providers::new().unwrap();
        for provider in DNS_PROVIDERS {
            assert!(providers.of(provider).is_ok(), "{provider}");
        }
        assert!(providers.of("Elsewhere").is_err());
    }

    #[test]
    fn a_record_is_looked_for_in_the_closest_zone_first() {
        let name = "_acme-challenge.apps.example.com";
        let zones: Vec<&str> = possible_zones(name).collect();
        assert_eq!(zones, ["apps.example.com", "example.com"]);
        assert_eq!(within(name, "example.com"), "_acme-challenge.apps");
        assert_eq!(within(name, "apps.example.com"), "_acme-challenge");
        assert_eq!(possible_zones("_acme-challenge.com").count(), 0);
    }

    #[test]
    fn a_value_joins_and_leaves_the_others() {
        let others = vec!["\"one\"".to_owned()];
        let both = with(&others, "two").unwrap();
        assert_eq!(both, ["\"one\"", "\"two\""]);
        assert_eq!(with(&both, "two"), None);
        assert_eq!(without(&both, "two"), Some(others.clone()));
        assert_eq!(without(&others, "two"), None);
    }
}

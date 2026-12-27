//! Gandi's LiveDNS API: all records of a name and type together.
//! <https://api.gandi.net/docs/livedns/>

use async_trait::async_trait;
use havn_engine::tls::{DnsError, TxtRecord};
use reqwest::{Method, RequestBuilder, StatusCode};
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};

use super::http::{Answer, Http, json};
use super::{Provider, no_zone, possible_zones, reaches_nothing, with, within, without};

/// Seconds a record may be remembered: the least Gandi allows.
const TTL: u32 = 300;

#[derive(Debug)]
pub struct Gandi {
    http: Http,
    base: String,
}

#[derive(Deserialize, Serialize)]
struct Set {
    rrset_values: Vec<String>,
    #[serde(default)]
    rrset_ttl: u32,
}

#[derive(Deserialize)]
struct Problem {
    message: String,
}

impl Gandi {
    pub fn new(http: Http, base: &str) -> Self {
        Self {
            http,
            base: format!("{base}/v5/livedns/domains"),
        }
    }

    fn request(&self, token: &str, method: Method, path: &str) -> RequestBuilder {
        self.http
            .client
            .request(method, format!("{}{path}", self.base))
            .bearer_auth(token)
    }

    /// Its answer, or `None` when it has no such thing.
    async fn ask(&self, token: &str, request: RequestBuilder) -> Result<Option<Answer>, DnsError> {
        let answer = self.http.ask(request).await?;
        if answer.status.is_success() {
            Ok(Some(answer))
        } else if answer.status == StatusCode::NOT_FOUND {
            Ok(None)
        } else {
            let said = answer.read::<Problem>().ok();
            let said = said.as_ref().map(|problem| problem.message.as_str());
            Err(answer.refusal(said, token))
        }
    }

    async fn zone<'a>(&self, token: &str, name: &'a str) -> Result<Option<&'a str>, DnsError> {
        // A zone the token may not see is refused, not missing: it may
        // still see the one around it.
        let mut refused = None;
        for zone in possible_zones(name) {
            let request = self.request(token, Method::GET, &format!("/{zone}"));
            match self.ask(token, request).await {
                Ok(Some(_)) => return Ok(Some(zone)),
                Ok(None) => {}
                Err(error @ DnsError::Rejected(_)) => refused = Some(error),
                Err(error) => return Err(error),
            }
        }
        refused.map_or(Ok(None), Err)
    }

    /// The TXT values the record's name has now.
    async fn values(&self, token: &str, path: &str) -> Result<Vec<String>, DnsError> {
        let request = self.request(token, Method::GET, path);
        match self.ask(token, request).await? {
            Some(answer) => Ok(answer.read::<Set>()?.rrset_values),
            None => Ok(Vec::new()),
        }
    }

    async fn change(&self, token: &str, path: &str, values: Vec<String>) -> Result<(), DnsError> {
        let request = if values.is_empty() {
            self.request(token, Method::DELETE, path)
        } else {
            let set = Set {
                rrset_values: values,
                rrset_ttl: TTL,
            };
            json(self.request(token, Method::PUT, path), &set)?
        };
        self.ask(token, request).await.map(|_| ())
    }
}

/// Where the TXT records of `name` are.
fn path(name: &str, zone: &str) -> String {
    format!("/{zone}/records/{}/TXT", within(name, zone))
}

#[async_trait]
impl Provider for Gandi {
    async fn check(&self, token: &str) -> Result<(), DnsError> {
        let request = self.request(token, Method::GET, "");
        let domains: Vec<IgnoredAny> = match self.ask(token, request).await? {
            Some(answer) => answer.read()?,
            None => Vec::new(),
        };
        if domains.is_empty() {
            return Err(reaches_nothing(
                "the domain has to use Gandi's LiveDNS, and the token has to be for its organization",
            ));
        }
        Ok(())
    }

    async fn put(&self, token: &str, record: &TxtRecord) -> Result<(), DnsError> {
        let zone = self.zone(token, &record.name).await?;
        let path = path(&record.name, zone.ok_or_else(|| no_zone(&record.name))?);
        let values = self.values(token, &path).await?;
        match with(&values, &record.value) {
            Some(values) => self.change(token, &path, values).await,
            None => Ok(()),
        }
    }

    async fn take_away(&self, token: &str, record: &TxtRecord) -> Result<(), DnsError> {
        let zone = self.zone(token, &record.name).await?;
        let path = path(&record.name, zone.ok_or_else(|| no_zone(&record.name))?);
        let values = self.values(token, &path).await?;
        match without(&values, &record.value) {
            Some(values) => self.change(token, &path, values).await,
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::super::fake::{
        Asked, copes_with_a_provider_that_is_not_well, fake, keeps_the_credential_to_itself,
        record, says_that_there_is_no_zone,
    };
    use super::*;

    const TOKEN: &str = "gandi-test-token";
    const DOMAINS: &str = "/v5/livedns/domains";

    fn client(base: &str) -> Gandi {
        Gandi::new(Http::new().unwrap(), base)
    }

    fn no(status: u16, message: &str) -> (u16, String) {
        (
            status,
            serde_json::json!({ "code": status, "message": message }).to_string(),
        )
    }

    /// Holds example.com, with these values at the record's name, and does
    /// not say whose apps.example.com is.
    fn holds(records: &'static [&'static str]) -> impl Fn(&Asked) -> (u16, String) {
        let records = Mutex::new(
            records
                .iter()
                .map(|value| format!("\"{value}\""))
                .collect::<Vec<_>>(),
        );
        move |asked| {
            if asked.header("authorization") != format!("Bearer {TOKEN}") {
                return no(403, "The token is unknown.");
            }
            let mut records = records.lock().unwrap();
            let path = asked.path.strip_prefix(DOMAINS).unwrap();
            let set = "/example.com/records/_acme-challenge.apps/TXT";
            match (asked.method.as_str(), path) {
                ("GET", "") => (200, r#"[{"fqdn":"example.com"}]"#.to_owned()),
                ("GET", "/example.com") => (200, r#"{"fqdn":"example.com"}"#.to_owned()),
                ("GET", "/apps.example.com") => no(403, "Access was denied"),
                ("GET", path) if path == set && !records.is_empty() => (
                    200,
                    serde_json::json!({ "rrset_ttl": 300, "rrset_values": *records }).to_string(),
                ),
                ("PUT", path) if path == set => {
                    let new: serde_json::Value = serde_json::from_str(&asked.body).unwrap();
                    assert_eq!(new["rrset_ttl"], TTL);
                    *records = serde_json::from_value(new["rrset_values"].clone()).unwrap();
                    (201, r#"{"message":"DNS Record Created"}"#.to_owned())
                }
                ("DELETE", path) if path == set => {
                    records.clear();
                    (204, String::new())
                }
                _ => no(404, "The resource could not be found"),
            }
        }
    }

    #[tokio::test]
    async fn a_record_is_put_beside_others_and_only_it_is_taken_away() {
        for (others, last) in [(&["theirs"][..], "PUT"), (&[][..], "DELETE")] {
            let fake = fake(holds(others)).await;
            let client = client(&fake.base);
            assert_eq!(client.check(TOKEN).await, Ok(()));
            assert_eq!(client.put(TOKEN, &record("ours")).await, Ok(()));
            assert!(fake.last().body.contains("ours"), "{:?}", fake.last());
            assert_eq!(client.put(TOKEN, &record("ours")).await, Ok(()), "twice");
            assert_eq!(fake.last().method, "GET", "it is there already");
            assert_eq!(client.take_away(TOKEN, &record("ours")).await, Ok(()));
            assert_eq!(fake.last().method, last, "others stay");
            assert!(!fake.last().body.contains("ours"), "{:?}", fake.last());
            assert_eq!(client.take_away(TOKEN, &record("ours")).await, Ok(()));
            assert_eq!(fake.last().method, "GET", "it is gone already");
        }
    }

    #[tokio::test]
    async fn a_token_that_is_wrong_or_reaches_nothing_is_rejected() {
        let good = fake(holds(&[])).await;
        assert_eq!(
            client(&good.base).check("another").await,
            Err(DnsError::Rejected(
                "it answered 403: The token is unknown".to_owned()
            ))
        );
        let elsewhere = fake(|asked| match asked.path.as_str() {
            DOMAINS => (200, "[]".to_owned()),
            _ => no(404, "The resource could not be found"),
        })
        .await;
        assert_eq!(
            client(&elsewhere.base).check(TOKEN).await,
            Err(DnsError::Rejected(
                "it takes the credential, but that reaches no zone: the domain has to use Gandi's LiveDNS, and the token has to be for its organization".to_owned()
            ))
        );
        says_that_there_is_no_zone(client(&elsewhere.base), TOKEN).await;
    }

    #[tokio::test]
    async fn it_copes_with_a_provider_that_is_not_well() {
        copes_with_a_provider_that_is_not_well(Gandi::new, TOKEN).await;
        keeps_the_credential_to_itself(Gandi::new, TOKEN, |said| no(400, said).1).await;
    }
}

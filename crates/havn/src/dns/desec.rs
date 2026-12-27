//! deSEC's API: all records of a name and type together, as one set.
//! <https://desec.readthedocs.io/en/latest/dns/rrsets.html>

use async_trait::async_trait;
use havn_engine::tls::{DnsError, TxtRecord};
use reqwest::{Method, RequestBuilder, StatusCode};
use serde::{Deserialize, Serialize};

use super::http::{Answer, Http, json};
use super::{Provider, no_zone, reaches_nothing, with, within, without};

#[derive(Debug)]
pub struct Desec {
    http: Http,
    base: String,
}

#[derive(Deserialize)]
struct Domain {
    name: String,
    /// The fewest seconds a record of it may be remembered.
    #[serde(default = "an_hour")]
    minimum_ttl: u32,
}

fn an_hour() -> u32 {
    3_600
}

#[derive(Deserialize)]
struct Set {
    records: Vec<String>,
}

#[derive(Serialize)]
struct Change<'a> {
    subname: &'a str,
    r#type: &'a str,
    ttl: u32,
    /// None: the set is deleted.
    records: Vec<String>,
}

/// What it says when something is wrong with the whole request.
#[derive(Deserialize)]
struct Problem {
    detail: String,
}

impl Desec {
    pub fn new(http: Http, base: &str) -> Self {
        Self {
            http,
            base: format!("{base}/api/v1/domains/"),
        }
    }

    fn request(&self, token: &str, method: Method, path: &str) -> RequestBuilder {
        self.http
            .client
            .request(method, format!("{}{path}", self.base))
            .header("Authorization", format!("Token {token}"))
    }

    /// Its answer, when that is a good one.
    async fn ask(&self, token: &str, request: RequestBuilder) -> Result<Answer, DnsError> {
        let answer = self.http.ask(request).await?;
        if answer.status.is_success() {
            Ok(answer)
        } else {
            Err(refusal(&answer, token))
        }
    }

    async fn zone(&self, token: &str, name: &str) -> Result<Option<Domain>, DnsError> {
        let request = self.request(token, Method::GET, "");
        let owning = request.query(&[("owns_qname", name)]);
        let domains: Vec<Domain> = self.ask(token, owning).await?.read()?;
        Ok(domains.into_iter().next())
    }

    /// The TXT values the record's name has now.
    async fn values(
        &self,
        token: &str,
        zone: &Domain,
        name: &str,
    ) -> Result<Vec<String>, DnsError> {
        let path = format!("{}/rrsets/{}/TXT/", zone.name, within(name, &zone.name));
        let request = self.request(token, Method::GET, &path);
        let answer = self.http.ask(request).await?;
        if answer.status == StatusCode::NOT_FOUND {
            return Ok(Vec::new());
        }
        if !answer.status.is_success() {
            return Err(refusal(&answer, token));
        }
        Ok(answer.read::<Set>()?.records)
    }

    async fn change(
        &self,
        token: &str,
        zone: &Domain,
        name: &str,
        values: Vec<String>,
    ) -> Result<(), DnsError> {
        let change = Change {
            subname: within(name, &zone.name),
            r#type: "TXT",
            ttl: zone.minimum_ttl,
            records: values,
        };
        let path = format!("{}/rrsets/", zone.name);
        let request = self.request(token, Method::PATCH, &path);
        let request = json(request, &[change])?;
        self.ask(token, request).await.map(|_| ())
    }
}

fn refusal(answer: &Answer, token: &str) -> DnsError {
    let said = answer.read::<Problem>().ok();
    answer.refusal(said.as_ref().map(|problem| problem.detail.as_str()), token)
}

#[async_trait]
impl Provider for Desec {
    async fn check(&self, token: &str) -> Result<(), DnsError> {
        // The first page: without this an account of over 500 domains is
        // refused its list.
        let request = self.request(token, Method::GET, "");
        let first = request.query(&[("cursor", "")]);
        let domains: Vec<Domain> = self.ask(token, first).await?.read()?;
        if domains.is_empty() {
            return Err(reaches_nothing("add the domain to the account first"));
        }
        Ok(())
    }

    async fn put(&self, token: &str, record: &TxtRecord) -> Result<(), DnsError> {
        let zone = self.zone(token, &record.name).await?;
        let zone = zone.ok_or_else(|| no_zone(&record.name))?;
        let values = self.values(token, &zone, &record.name).await?;
        match with(&values, &record.value) {
            Some(values) => self.change(token, &zone, &record.name, values).await,
            None => Ok(()),
        }
    }

    async fn take_away(&self, token: &str, record: &TxtRecord) -> Result<(), DnsError> {
        let zone = self.zone(token, &record.name).await?;
        let zone = zone.ok_or_else(|| no_zone(&record.name))?;
        let values = self.values(token, &zone, &record.name).await?;
        match without(&values, &record.value) {
            Some(values) => self.change(token, &zone, &record.name, values).await,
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

    const TOKEN: &str = "desec-test-token";
    const SETS: &str = "/api/v1/domains/example.com/rrsets/";

    fn client(base: &str) -> Desec {
        Desec::new(Http::new().unwrap(), base)
    }

    /// Holds example.com, with these values at the record's name.
    fn holds(records: &'static [&'static str]) -> impl Fn(&Asked) -> (u16, String) {
        let records = Mutex::new(
            records
                .iter()
                .map(|value| format!("\"{value}\""))
                .collect::<Vec<_>>(),
        );
        move |asked| {
            if asked.header("authorization") != format!("Token {TOKEN}") {
                return (401, r#"{"detail":"Invalid token."}"#.to_owned());
            }
            let mut records = records.lock().unwrap();
            let set = format!("{SETS}_acme-challenge.apps/TXT/");
            match (asked.method.as_str(), asked.path.as_str()) {
                ("GET", "/api/v1/domains/") => (
                    200,
                    r#"[{"name":"example.com","minimum_ttl":3600}]"#.to_owned(),
                ),
                ("GET", path) if path == set && records.is_empty() => {
                    (404, r#"{"detail":"Not found."}"#.to_owned())
                }
                ("GET", path) if path == set => (
                    200,
                    serde_json::json!({ "ttl": 3600, "records": *records }).to_string(),
                ),
                ("PATCH", SETS) => {
                    let sets: serde_json::Value = serde_json::from_str(&asked.body).unwrap();
                    assert_eq!(sets[0]["subname"], "_acme-challenge.apps");
                    assert_eq!(sets[0]["type"], "TXT");
                    assert_eq!(sets[0]["ttl"], 3_600);
                    *records = serde_json::from_value(sets[0]["records"].clone()).unwrap();
                    (200, "[]".to_owned())
                }
                _ => (404, r#"{"detail":"Not found."}"#.to_owned()),
            }
        }
    }

    #[tokio::test]
    async fn a_record_is_put_beside_others_and_only_it_is_taken_away() {
        for (others, with_ours, without_ours) in [
            (
                &["theirs"][..],
                r#"["\"theirs\"","\"ours\""]"#,
                r#"["\"theirs\""]"#,
            ),
            (&[][..], r#"["\"ours\""]"#, "[]"),
        ] {
            let fake = fake(holds(others)).await;
            let client = client(&fake.base);
            assert_eq!(client.check(TOKEN).await, Ok(()));
            assert_eq!(client.put(TOKEN, &record("ours")).await, Ok(()));
            assert!(fake.last().body.contains(with_ours), "{:?}", fake.last());
            assert_eq!(client.put(TOKEN, &record("ours")).await, Ok(()), "twice");
            assert_eq!(fake.last().method, "GET", "it is there already");
            assert_eq!(client.take_away(TOKEN, &record("ours")).await, Ok(()));
            assert!(fake.last().body.contains(without_ours), "{:?}", fake.last());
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
                "it answered 401: Invalid token".to_owned()
            ))
        );
        let empty = fake(|_| (200, "[]".to_owned())).await;
        assert_eq!(
            client(&empty.base).check(TOKEN).await,
            Err(DnsError::Rejected(
                "it takes the credential, but that reaches no zone: add the domain to the account first".to_owned()
            ))
        );
        says_that_there_is_no_zone(client(&empty.base), TOKEN).await;
    }

    #[tokio::test]
    async fn it_copes_with_a_provider_that_is_not_well() {
        copes_with_a_provider_that_is_not_well(Desec::new, TOKEN).await;
        let says = |said: &str| serde_json::json!({ "detail": said }).to_string();
        keeps_the_credential_to_itself(Desec::new, TOKEN, says).await;
    }
}

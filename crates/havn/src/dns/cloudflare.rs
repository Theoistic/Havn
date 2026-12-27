//! Cloudflare's API, version 4: records one by one, each with an id.
//! <https://developers.cloudflare.com/api/>

use async_trait::async_trait;
use havn_engine::tls::{DnsError, TxtRecord};
use reqwest::{Method, StatusCode};
use serde::de::{DeserializeOwned, IgnoredAny};
use serde::{Deserialize, Serialize};

use super::http::{Http, json, not_understood};
use super::{Provider, no_zone, possible_zones, quoted, reaches_nothing};

/// Seconds a record may be remembered: the least Cloudflare allows.
const TTL: u32 = 60;
/// The error for a record that is there already.
const IDENTICAL: i64 = 81_058;
/// Errors that mean the token is no good, whatever the status they come
/// with: malformed headers, a malformed token, an invalid one.
const BAD_TOKEN: [i64; 4] = [6_003, 6_111, 9_109, 10_000];

#[derive(Debug)]
pub struct Cloudflare {
    http: Http,
    base: String,
}

/// Every answer of the API.
#[derive(Deserialize)]
struct Envelope<T> {
    success: bool,
    #[serde(default)]
    errors: Vec<Problem>,
    result: Option<T>,
}

#[derive(Deserialize)]
struct Problem {
    code: i64,
    #[serde(default)]
    message: String,
}

#[derive(Deserialize)]
struct Zone {
    id: String,
}

#[derive(Deserialize)]
struct Existing {
    id: String,
    content: String,
}

#[derive(Serialize)]
struct NewRecord<'a> {
    r#type: &'a str,
    name: &'a str,
    content: String,
    ttl: u32,
}

/// What a request came to that the caller can go on from.
enum Said<T> {
    Done(T),
    /// The error of this code, or 0 when it gave none.
    No(i64, DnsError),
}

impl<T> Said<T> {
    fn done(self) -> Result<T, DnsError> {
        match self {
            Said::Done(result) => Ok(result),
            Said::No(_, error) => Err(error),
        }
    }
}

impl Cloudflare {
    pub fn new(http: Http, base: &str) -> Self {
        Self {
            http,
            base: format!("{base}/client/v4"),
        }
    }

    async fn ask<T: DeserializeOwned>(
        &self,
        token: &str,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        record: Option<&NewRecord<'_>>,
    ) -> Result<Said<T>, DnsError> {
        let mut request = self
            .http
            .client
            .request(method, format!("{}{path}", self.base))
            .bearer_auth(token)
            .query(query);
        if let Some(record) = record {
            request = json(request, record)?;
        }
        let answer = self.http.ask(request).await?;
        let envelope = match answer.read::<Envelope<T>>() {
            Ok(envelope) => envelope,
            Err(error) if answer.status.is_success() => return Err(error),
            // A page of some proxy in between, with its status.
            Err(_) => return Ok(Said::No(0, answer.refusal(None, token))),
        };
        if answer.status.is_success() && envelope.success {
            return envelope.result.map(Said::Done).ok_or_else(not_understood);
        }
        let first = envelope.errors.first();
        let code = first.map_or(0, |problem| problem.code);
        let refusal = answer.refusal(first.map(|problem| problem.message.as_str()), token);
        Ok(Said::No(
            code,
            match refusal {
                DnsError::Failed(reason) if BAD_TOKEN.contains(&code) => DnsError::Rejected(reason),
                other => other,
            },
        ))
    }

    /// The id of the zone the record `name` is in.
    async fn zone(&self, token: &str, name: &str) -> Result<Option<String>, DnsError> {
        for zone in possible_zones(name) {
            let zones: Vec<Zone> = self
                .ask(token, Method::GET, "/zones", &[("name", zone)], None)
                .await?
                .done()?;
            if let Some(zone) = zones.into_iter().next() {
                return Ok(Some(zone.id));
            }
        }
        Ok(None)
    }
}

#[async_trait]
impl Provider for Cloudflare {
    async fn check(&self, token: &str) -> Result<(), DnsError> {
        let zones: Vec<Zone> = self
            .ask(token, Method::GET, "/zones", &[("per_page", "5")], None)
            .await?
            .done()?;
        if zones.is_empty() {
            return Err(reaches_nothing(
                "it needs the permissions Zone, Zone, Read and Zone, DNS, Edit for the domain",
            ));
        }
        Ok(())
    }

    async fn put(&self, token: &str, record: &TxtRecord) -> Result<(), DnsError> {
        let zone = self.zone(token, &record.name).await?;
        let zone = zone.ok_or_else(|| no_zone(&record.name))?;
        let new = NewRecord {
            r#type: "TXT",
            name: &record.name,
            content: quoted(&record.value),
            ttl: TTL,
        };
        let path = format!("/zones/{zone}/dns_records");
        let said = self
            .ask::<IgnoredAny>(token, Method::POST, &path, &[], Some(&new))
            .await?;
        match said {
            Said::Done(_) | Said::No(IDENTICAL, _) => Ok(()),
            Said::No(_, error) => Err(error),
        }
    }

    async fn take_away(&self, token: &str, record: &TxtRecord) -> Result<(), DnsError> {
        let zone = self.zone(token, &record.name).await?;
        let zone = zone.ok_or_else(|| no_zone(&record.name))?;
        let path = format!("/zones/{zone}/dns_records");
        let query = [("type", "TXT"), ("name", record.name.as_str())];
        let records: Vec<Existing> = self
            .ask(token, Method::GET, &path, &query, None)
            .await?
            .done()?;
        for existing in records {
            if existing.content.trim_matches('"') != record.value {
                continue;
            }
            let path = format!("{path}/{}", existing.id);
            let request = self
                .http
                .client
                .delete(format!("{}{path}", self.base))
                .bearer_auth(token);
            let answer = self.http.ask(request).await?;
            if !answer.status.is_success() && answer.status != StatusCode::NOT_FOUND {
                return Err(answer.refusal(None, token));
            }
        }
        Ok(())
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

    const TOKEN: &str = "cf-test-token";

    fn client(base: &str) -> Cloudflare {
        Cloudflare::new(Http::new().unwrap(), base)
    }

    fn done(result: &str) -> (u16, String) {
        (
            200,
            format!(r#"{{"success":true,"errors":[],"messages":[],"result":{result}}}"#),
        )
    }

    fn no(status: u16, code: i64, message: &str) -> (u16, String) {
        (
            status,
            format!(
                r#"{{"success":false,"errors":[{{"code":{code},"message":"{message}"}}],"result":null}}"#
            ),
        )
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
            if asked.header("authorization") != format!("Bearer {TOKEN}") {
                return no(403, 9_109, "Invalid access token");
            }
            let mut records = records.lock().unwrap();
            let base = "/client/v4/zones";
            match (asked.method.as_str(), asked.path.strip_prefix(base)) {
                ("GET", Some("")) if asked.query == "name=apps.example.com" => done("[]"),
                ("GET", Some("")) => done(r#"[{"id":"z1","name":"example.com"}]"#),
                ("GET", Some("/z1/dns_records")) => {
                    let listed: Vec<String> = records
                        .iter()
                        .enumerate()
                        .map(|(id, value)| {
                            format!(r#"{{"id":"{id}","content":{}}}"#, quoted_json(value))
                        })
                        .collect();
                    done(&format!("[{}]", listed.join(",")))
                }
                ("POST", Some("/z1/dns_records")) => {
                    let new: serde_json::Value = serde_json::from_str(&asked.body).unwrap();
                    assert_eq!(new["type"], "TXT");
                    assert_eq!(new["name"], "_acme-challenge.apps.example.com");
                    let content = new["content"].as_str().unwrap().to_owned();
                    if records.contains(&content) {
                        return no(400, IDENTICAL, "An identical record already exists.");
                    }
                    records.push(content);
                    done(r#"{"id":"new"}"#)
                }
                ("DELETE", Some(path)) => {
                    let id: usize = path.rsplit('/').next().unwrap().parse().unwrap();
                    records.remove(id);
                    done(r#"{"id":"gone"}"#)
                }
                _ => no(404, 7_003, "Could not route"),
            }
        }
    }

    fn quoted_json(value: &str) -> String {
        serde_json::to_string(value).unwrap()
    }

    #[tokio::test]
    async fn a_record_is_put_beside_others_and_only_it_is_taken_away() {
        let fake = fake(holds(&["theirs"])).await;
        let client = client(&fake.base);
        assert_eq!(client.check(TOKEN).await, Ok(()));
        assert_eq!(client.put(TOKEN, &record("ours")).await, Ok(()));
        assert_eq!(client.put(TOKEN, &record("ours")).await, Ok(()), "twice");
        assert_eq!(client.take_away(TOKEN, &record("ours")).await, Ok(()));
        assert!(
            fake.lines()
                .contains(&"DELETE /client/v4/zones/z1/dns_records/1".to_owned())
        );
        let before = fake.lines().len();
        assert_eq!(client.take_away(TOKEN, &record("ours")).await, Ok(()));
        let after = fake.lines().split_off(before);
        assert!(
            after.iter().all(|line| line.starts_with("GET ")),
            "{after:?}"
        );
    }

    #[tokio::test]
    async fn a_token_that_is_wrong_or_reaches_nothing_is_rejected() {
        let good = fake(holds(&[])).await;
        assert_eq!(
            client(&good.base).check("another").await,
            Err(DnsError::Rejected(
                "it answered 403: Invalid access token".to_owned()
            ))
        );
        // Cloudflare says "bad request" about a token of the wrong form.
        let malformed = fake(|_| no(400, 6_003, "Invalid request headers")).await;
        assert_eq!(
            client(&malformed.base).check(TOKEN).await,
            Err(DnsError::Rejected(
                "it answered 400: Invalid request headers".to_owned()
            ))
        );
        let empty = fake(|_| done("[]")).await;
        assert_eq!(
            client(&empty.base).check(TOKEN).await,
            Err(DnsError::Rejected(
                "it takes the credential, but that reaches no zone: it needs the permissions Zone, Zone, Read and Zone, DNS, Edit for the domain".to_owned()
            ))
        );
        says_that_there_is_no_zone(client(&empty.base), TOKEN).await;
    }

    #[tokio::test]
    async fn it_copes_with_a_provider_that_is_not_well() {
        copes_with_a_provider_that_is_not_well(Cloudflare::new, TOKEN).await;
        keeps_the_credential_to_itself(Cloudflare::new, TOKEN, |said| no(400, 1, said).1).await;
    }
}

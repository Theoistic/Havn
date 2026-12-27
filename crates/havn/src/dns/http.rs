//! Asking a DNS provider over HTTPS, and saying in plain words what went
//! wrong. That is shown to people and kept in clear, so nothing here
//! repeats what was sent, also not when the provider does.

use std::time::Duration;

use havn_engine::tls::DnsError;
use reqwest::header::CONTENT_TYPE;
use reqwest::{RequestBuilder, StatusCode};
use serde::Serialize;
use serde::de::DeserializeOwned;

const ANSWER_WITHIN: Duration = Duration::from_secs(15);
/// The longest answer that is read. A provider's are a few kilobytes.
const LONGEST_ANSWER: usize = 4 * 1024 * 1024;
/// How much of what a provider says is repeated.
const LONGEST_SAYING: usize = 200;
/// The shortest piece of a credential that is looked for in it. Shorter
/// ones are words too.
const SHORTEST_PIECE: usize = 6;

#[derive(Clone, Debug)]
pub struct Http {
    pub client: reqwest::Client,
    limit: Duration,
}

/// What a provider answered.
#[derive(Debug)]
pub struct Answer {
    pub status: StatusCode,
    pub body: Vec<u8>,
}

impl Http {
    pub fn new() -> anyhow::Result<Self> {
        Self::within(ANSWER_WITHIN)
    }

    /// One that waits no longer than `limit` for an answer.
    pub fn within(limit: Duration) -> anyhow::Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(limit)
            // A credential goes to the provider's address and nowhere else.
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("havn/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Self { client, limit })
    }

    pub async fn ask(&self, request: RequestBuilder) -> Result<Answer, DnsError> {
        let failed = |error: reqwest::Error| {
            DnsError::Failed(if error.is_timeout() {
                format!("it did not answer within {} seconds", self.limit.as_secs())
            } else if error.is_connect() {
                "it could not be connected to".to_owned()
            } else if error.is_builder() {
                "Havn could not write the request, so nothing was sent".to_owned()
            } else {
                "the connection broke off before it answered".to_owned()
            })
        };
        let mut response = request.send().await.map_err(failed)?;
        let status = response.status();
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(failed)? {
            body.extend_from_slice(&chunk);
            if body.len() > LONGEST_ANSWER {
                return Err(not_understood());
            }
        }
        Ok(Answer { status, body })
    }
}

/// `request` with `body` as JSON.
pub fn json(request: RequestBuilder, body: &impl Serialize) -> Result<RequestBuilder, DnsError> {
    let body = serde_json::to_vec(body)
        .map_err(|error| DnsError::Failed(format!("Havn could not ask: {error}")))?;
    Ok(request.header(CONTENT_TYPE, "application/json").body(body))
}

impl Answer {
    /// The JSON in it.
    pub fn read<T: DeserializeOwned>(&self) -> Result<T, DnsError> {
        serde_json::from_slice(&self.body).map_err(|_| not_understood())
    }

    /// Why this is not the answer that was hoped for. `said` is the reason
    /// the provider gave, if it gave one, and `token` the credential, which
    /// that may repeat.
    pub fn refusal(&self, said: Option<&str>, token: &str) -> DnsError {
        let said = said.map(|said| tidied(&without(said, token)));
        let said = said.filter(|said| !said.is_empty());
        let status = self.status.as_u16();
        if self.is_rejection() {
            let why = said.unwrap_or_else(|| {
                "the token is not valid, or it may not edit DNS records".to_owned()
            });
            return DnsError::Rejected(format!("it answered {status}: {why}"));
        }
        DnsError::Failed(match (self.status, said) {
            (StatusCode::TOO_MANY_REQUESTS, _) => {
                "it answered 429: it was asked too often".to_owned()
            }
            (_, Some(said)) => format!("it answered {status}: {said}"),
            (_, None) => format!("it answered {}", self.status),
        })
    }

    pub fn is_rejection(&self) -> bool {
        matches!(
            self.status,
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
        )
    }
}

pub fn not_understood() -> DnsError {
    DnsError::Failed("it answered something that Havn does not understand".to_owned())
}

/// `said` with nothing of the credential `token` in it: neither all of it,
/// nor one of its two halves, nor a piece between the signs in it.
fn without(said: &str, token: &str) -> String {
    let pieces = token
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|piece| piece.len() >= SHORTEST_PIECE);
    let halves = token.split(':').map(str::trim);
    let mut parts: Vec<&str> = std::iter::once(token)
        .chain(halves)
        .chain(pieces)
        .filter(|part| !part.is_empty())
        .collect();
    // The longest first, or its rest would stay.
    parts.sort_by_key(|part| std::cmp::Reverse(part.len()));
    parts
        .iter()
        .fold(said.to_owned(), |said, part| said.replace(part, "***"))
}

/// What a provider said, as part of a sentence of Havn's.
fn tidied(said: &str) -> String {
    let words: Vec<&str> = said.split_whitespace().collect();
    let line = words.join(" ");
    let line = line.trim_end_matches('.');
    match line.char_indices().nth(LONGEST_SAYING) {
        Some((end, _)) => format!("{}...", &line[..end]),
        None => line.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(status: u16) -> Answer {
        Answer {
            status: StatusCode::from_u16(status).unwrap(),
            body: Vec::new(),
        }
    }

    #[test]
    fn what_a_provider_says_becomes_part_of_a_sentence() {
        assert_eq!(
            answer(403).refusal(Some("Invalid\n  API Token."), "secret"),
            DnsError::Rejected("it answered 403: Invalid API Token".to_owned())
        );
        assert_eq!(
            answer(401).refusal(None, "secret"),
            DnsError::Rejected(
                "it answered 401: the token is not valid, or it may not edit DNS records"
                    .to_owned()
            )
        );
        assert_eq!(
            answer(502).refusal(Some(""), "secret"),
            DnsError::Failed("it answered 502 Bad Gateway".to_owned())
        );
        let long = answer(400).refusal(Some(&"é ".repeat(500)), "secret");
        assert!(matches!(long, DnsError::Failed(said) if said.len() < 500));
    }

    #[test]
    fn a_credential_that_a_provider_repeats_goes_no_further() {
        const ID: &str = "AKIAIOSFODNN7EXAMPLE";
        const SECRET: &str = "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY";
        let token = format!("{ID}:{SECRET}");
        let said = |text: &str| match answer(400).refusal(Some(text), &token) {
            DnsError::Failed(said) => said,
            other => panic!("{other:?}"),
        };
        assert_eq!(
            said(&format!("got '{SECRET}/20261219/us-east-1'")),
            "it answered 400: got '***/20261219/us-east-1'"
        );
        assert_eq!(
            said("no region 'wJalrXUtnFEMI', no service 'K7MDENG'"),
            "it answered 400: no region '***', no service '***'"
        );
        assert_eq!(said(&token), "it answered 400: ***");
        // Before it is cut short: half a secret is one too.
        let long = said(&format!("{}{SECRET}", "x".repeat(LONGEST_SAYING - 10)));
        assert!(!long.contains("wJal"), "{long}");
    }

    #[tokio::test]
    async fn a_request_that_cannot_be_written_is_no_trouble_with_the_network() {
        let http = Http::new().unwrap();
        let torn = http.client.get("http://127.0.0.1:1").bearer_auth("to\nken");
        assert_eq!(
            http.ask(torn).await.unwrap_err(),
            DnsError::Failed("Havn could not write the request, so nothing was sent".to_owned())
        );
    }
}

//! Extractors: who is calling, and request bodies and queries that fail
//! with the API's own error body instead of axum's plain-text rejections.

use std::net::{IpAddr, SocketAddr};

use axum::extract::{ConnectInfo, FromRequest, FromRequestParts, Query, Request};
use axum::http::HeaderMap;
use axum::http::header::{AUTHORIZATION, COOKIE, USER_AGENT};
use axum::http::request::Parts;
use havn_api_types::{LINK_HEADER, REASON_HEADER, VIA_CLI, VIA_HEADER};
use havn_engine::{Actor, Arrival, Proof};
use serde::de::DeserializeOwned;

use crate::AppState;
use crate::error::ApiFailure;
use crate::session;

/// Who sent a request, and what came with it.
pub(crate) struct Caller {
    /// Who the request is from, if what it carried proved anyone.
    pub actor: Option<Actor>,
    /// Why a request that carried a cookie or token counts as not signed
    /// in: an ended session, an expired token.
    pub refused: Option<String>,
    /// It came with a bearer token, even an empty one.
    pub by_token: bool,
    pub arrival: Arrival,
    /// The setup or invitation link the page was opened with.
    pub link: Option<String>,
    /// The reason a token gave for its command.
    pub reason: Option<String>,
}

impl Caller {
    /// The actor, or the answer for a request that is not signed in.
    pub fn signed_in(&self) -> Result<&Actor, ApiFailure> {
        self.actor.as_ref().ok_or_else(|| match &self.refused {
            Some(why) => ApiFailure::unauthorized_because(why.clone()),
            None => ApiFailure::unauthorized(),
        })
    }

    /// Whose state to show, or nobody's: a stranger's. A browser that is not
    /// signed in is given that, for its sign-in page. A program that sent a
    /// token would take it for an installation with nothing in it.
    pub fn viewer(&self) -> Result<Option<&Actor>, ApiFailure> {
        if self.by_token {
            return self.signed_in().map(Some);
        }
        Ok(self.actor.as_ref())
    }
}

impl FromRequestParts<AppState> for Caller {
    type Rejection = ApiFailure;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiFailure> {
        let header = |name| header(&parts.headers, name);
        let arrival = arrival(parts);
        // A token wins over a cookie: the CLI may run in a browser's shell.
        let proof = bearer(&parts.headers).map(Proof::Bearer).or_else(|| {
            header(COOKIE.as_str())
                .and_then(session::from_cookie_header)
                .map(Proof::Cookie)
        });
        let (actor, refused) = match proof.map(|proof| state.engine.authenticate(proof, &arrival)) {
            Some(Ok(actor)) => (Some(actor), None),
            Some(Err(why)) => (None, Some(why)),
            None => (None, None),
        };
        Ok(Self {
            actor,
            refused,
            by_token: after_bearer(&parts.headers).is_some(),
            link: header(LINK_HEADER).map(str::to_owned),
            // Written by a person, in their own language.
            reason: parts
                .headers
                .get(REASON_HEADER)
                .map(|reason| String::from_utf8_lossy(reason.as_bytes()).trim().to_owned())
                .filter(|reason| !reason.is_empty()),
            arrival,
        })
    }
}

/// The header `name`, unless it says nothing.
pub(crate) fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let value = headers.get(name)?.to_str().ok()?.trim();
    (!value.is_empty()).then_some(value)
}

/// The bearer token a request came with.
pub(crate) fn bearer(headers: &HeaderMap) -> Option<&str> {
    after_bearer(headers).filter(|token| !token.is_empty())
}

/// What follows the word `Bearer`, which counts in any case (RFC 7235), if
/// the request has it. That can be nothing.
fn after_bearer(headers: &HeaderMap) -> Option<&str> {
    let sent = header(headers, AUTHORIZATION.as_str())?;
    let (scheme, token) = sent.split_once(' ').unwrap_or((sent, ""));
    let is_bearer = scheme.eq_ignore_ascii_case("Bearer");
    is_bearer.then(|| token.trim_start())
}

/// What is known of a request before it proves who sent it.
pub(crate) fn arrival(parts: &Parts) -> Arrival {
    let header = |name| header(&parts.headers, name);
    Arrival {
        address: parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|ConnectInfo(peer)| client(peer.ip(), &parts.headers).to_string())
            .unwrap_or_default(),
        device: device(header(USER_AGENT.as_str()).unwrap_or_default()),
        cli: header(VIA_HEADER) == Some(VIA_CLI),
    }
}

/// Who is really calling: the peer, unless it is a reverse proxy on this
/// machine, Havn's own or another, which says who it answers. The last
/// address counts, the one that proxy saw; those before it are only what
/// the client claims. An IPv4 address is given as one, also where Havn or
/// that proxy listens for both families and has it as `::ffff:203.0.113.7`.
fn client(peer: IpAddr, headers: &HeaderMap) -> IpAddr {
    let peer = peer.to_canonical();
    if !peer.is_loopback() {
        return peer;
    }
    headers
        .get_all("x-forwarded-for")
        .iter()
        .next_back()
        .and_then(|value| value.to_str().ok()?.rsplit(',').next()?.trim().parse().ok())
        .map_or(peer, |claimed: IpAddr| claimed.to_canonical())
}

/// The browser and system a user agent names, in words: `Firefox on
/// macOS`. What is not recognised is said as such rather than guessed.
fn device(agent: &str) -> String {
    let browser = [
        ("Edg/", "Edge"),
        ("OPR/", "Opera"),
        ("Firefox/", "Firefox"),
        ("Chrome/", "Chrome"),
        ("Safari/", "Safari"),
        ("curl/", "curl"),
    ]
    .into_iter()
    .find(|(mark, _)| agent.contains(mark))
    .map(|(_, name)| name);
    let system = [
        ("iPhone", "iPhone"),
        ("iPad", "iPad"),
        ("Android", "Android"),
        ("Windows", "Windows"),
        ("Mac OS X", "macOS"),
        ("Macintosh", "macOS"),
        ("Linux", "Linux"),
    ]
    .into_iter()
    .find(|(mark, _)| agent.contains(mark))
    .map(|(_, name)| name);
    match (browser, system) {
        (Some(browser), Some(system)) => format!("{browser} on {system}"),
        (Some(browser), None) => browser.to_owned(),
        (None, Some(system)) => format!("A browser on {system}"),
        (None, None) => "An unknown browser".to_owned(),
    }
}

/// A JSON request body.
pub(crate) struct Body<T>(pub T);

impl<T, S> FromRequest<S> for Body<T>
where
    T: DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = ApiFailure;

    async fn from_request(request: Request, state: &S) -> Result<Self, ApiFailure> {
        match axum::Json::<T>::from_request(request, state).await {
            Ok(axum::Json(value)) => Ok(Self(value)),
            Err(rejection) => Err(ApiFailure::invalid(rejection.body_text())),
        }
    }
}

/// The query string, deserialised.
pub(crate) struct Params<T>(pub T);

impl<T, S> FromRequestParts<S> for Params<T>
where
    T: DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = ApiFailure;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiFailure> {
        match Query::<T>::from_request_parts(parts, state).await {
            Ok(Query(value)) => Ok(Self(value)),
            Err(rejection) => Err(ApiFailure::invalid(rejection.body_text())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_proxy_on_this_machine_says_who_calls_and_nobody_else_can() {
        let called = |peer: &str, forwarded: Option<&'static str>| {
            let mut headers = HeaderMap::new();
            if let Some(forwarded) = forwarded {
                headers.insert("x-forwarded-for", forwarded.parse().unwrap());
            }
            client(peer.parse().unwrap(), &headers).to_string()
        };
        assert_eq!(called("127.0.0.1", Some("198.51.100.7")), "198.51.100.7");
        assert_eq!(
            called("::1", Some("10.0.0.1, 198.51.100.7")),
            "198.51.100.7",
            "what the client claimed comes first and does not count"
        );
        assert_eq!(called("127.0.0.1", None), "127.0.0.1");
        assert_eq!(called("127.0.0.1", Some("nobody")), "127.0.0.1");
        assert_eq!(called("203.0.113.9", Some("198.51.100.7")), "203.0.113.9");
        // As a listener for both families has IPv4 addresses.
        assert_eq!(called("::ffff:203.0.113.9", None), "203.0.113.9");
        assert_eq!(
            called("::ffff:127.0.0.1", Some("::ffff:198.51.100.7")),
            "198.51.100.7"
        );
    }

    #[test]
    fn a_user_agent_becomes_a_device_in_words() {
        let firefox =
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 14.6; rv:133.0) Gecko/20100101 Firefox/133.0";
        assert_eq!(device(firefox), "Firefox on macOS");
        let edge = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0";
        assert_eq!(device(edge), "Edge on Windows");
        let safari = "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Mobile/15E148 Safari/604.1";
        assert_eq!(device(safari), "Safari on iPhone");
        assert_eq!(device(""), "An unknown browser");
    }
}

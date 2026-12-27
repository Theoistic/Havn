//! A typed client for the Havn API.
//!
//! One method per endpoint, taking and returning the types of
//! `havn-api-types`, which carry the UI contract (`havn-ui-contract`). The
//! CLI uses it natively and the web UI (through `havn-ui-http`) uses the
//! same code compiled to WebAssembly, so neither writes a URL or parses
//! JSON by hand, and neither depends on a UI framework to talk to the
//! server.
//!
//! In the browser the session is a cookie the browser keeps and sends by
//! itself; natively the client authenticates with a bearer token.

use havn_api_types::{
    ApiError, BeginResponse, CommandRequest, CommandResponse, EVENTS_TIMEOUT, Enrol, EventsQuery,
    Finish, Finished, Health, LINK_HEADER, REASON_HEADER, State, VIA_HEADER, paths,
};
#[cfg(not(target_arch = "wasm32"))]
use havn_ui_contract::data::Download;
use havn_ui_contract::data::{Command, Outcome};
use reqwest::{Method, RequestBuilder, StatusCode};
use serde::de::DeserializeOwned;

pub type Result<T, E = ClientError> = std::result::Result<T, E>;

/// What lies behind an error is its source, and not in its words: whoever
/// prints both would say it twice.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// The server answered with an error.
    #[error("{} ({status})", .error.message)]
    Api { status: StatusCode, error: ApiError },

    /// The server could not be reached, or its answer did not arrive whole.
    #[error("cannot talk to the Havn server")]
    Transport(#[from] reqwest::Error),

    /// The answer arrived and is not one this client knows: the server is
    /// another version of Havn.
    #[error("the Havn server's answer was not understood, it may be another version")]
    Unreadable(#[from] serde_json::Error),
}

impl ClientError {
    /// True when no valid session or token came with the request.
    pub fn is_unauthorized(&self) -> bool {
        matches!(self, Self::Api { status, .. } if *status == StatusCode::UNAUTHORIZED)
    }

    /// True when asking again may work: the connection broke, or Havn, or a
    /// proxy in front of it, could not answer just then.
    pub fn may_pass(&self) -> bool {
        match self {
            Self::Api { status, .. } => status.is_server_error(),
            Self::Transport(error) => error.status().is_none_or(|status| status.is_server_error()),
            Self::Unreadable(_) => false,
        }
    }
}

/// Cheap to clone; clones share one connection pool.
#[derive(Clone, Debug)]
pub struct HavnClient {
    http: reqwest::Client,
    base_url: String,
    token: Option<String>,
    via: Option<&'static str>,
    link: Option<String>,
    reason: Option<String>,
}

impl HavnClient {
    /// `base_url` is the server's origin, such as `http://127.0.0.1:7080`.
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            http: reqwest::Client::new(),
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            token: None,
            via: None,
            link: None,
            reason: None,
        }
    }

    #[must_use]
    pub fn with_token(mut self, token: impl Into<String>) -> Self {
        self.token = Some(token.into());
        self
    }

    /// Says what this client is, for the audit log, such as
    /// [`havn_api_types::VIA_CLI`].
    #[must_use]
    pub fn with_via(mut self, via: &'static str) -> Self {
        self.via = Some(via);
        self
    }

    /// Sends the setup or invitation link a page was opened with along
    /// with each request, so the state says what it offers.
    #[must_use]
    pub fn with_link(mut self, link: impl Into<String>) -> Self {
        self.link = Some(link.into());
        self
    }

    /// Gives `reason` with each command, for a person to read when the
    /// command must wait for their approval (an agent deleting something).
    #[must_use]
    pub fn with_reason(mut self, reason: &str) -> Self {
        // It travels in a header, which is one line.
        let words: Vec<&str> = reason.split_whitespace().collect();
        self.reason = Some(words.join(" "));
        self
    }

    pub async fn health(&self) -> Result<Health> {
        self.send(self.request(Method::GET, paths::HEALTH)).await
    }

    /// The state as it is now.
    pub async fn snapshot(&self) -> Result<State> {
        self.send(self.request(Method::GET, paths::SNAPSHOT)).await
    }

    /// The next state after the one at `after`; waits for a change, or
    /// for the server to say there was none for a while.
    pub async fn events(&self, after: Option<u64>) -> Result<State> {
        self.send(self.events_request(after)).await
    }

    /// The only request with a timeout: it is asked again and again, so
    /// without one a connection that died silently would be waited on for
    /// ever.
    fn events_request(&self, after: Option<u64>) -> RequestBuilder {
        self.request(Method::GET, paths::EVENTS)
            .query(&EventsQuery { after })
            .timeout(EVENTS_TIMEOUT)
    }

    /// Sends `command` and waits for the answer. A refusal is an answer,
    /// not an error: it comes back as `Ok(Err(refusal))`.
    pub async fn command(&self, id: u64, command: &Command) -> Result<Outcome> {
        let request = CommandRequest {
            id,
            command: command.clone(),
        };
        let response: CommandResponse = self
            .send(self.request(Method::POST, paths::COMMANDS).json(&request))
            .await?;
        Ok(response.outcome)
    }

    /// The file that waits at `file`, once. Only for whoever asked for it.
    #[cfg(not(target_arch = "wasm32"))]
    pub async fn download(&self, file: &Download) -> Result<Body> {
        let request = self.request(Method::GET, &file.address);
        Ok(Body(check(request.send().await?).await?))
    }

    /// The first half of signing in with a passkey.
    pub async fn sign_in_options(&self) -> Result<BeginResponse> {
        self.send(self.request(Method::POST, paths::SIGN_IN_OPTIONS))
            .await
    }

    /// The second half: what the authenticator signed. When it works the
    /// server sets the session cookie.
    pub async fn sign_in(&self, finish: &Finish) -> Result<Outcome> {
        let finished: Finished = self
            .send(self.request(Method::POST, paths::SIGN_IN).json(finish))
            .await?;
        Ok(finished.outcome)
    }

    /// The first half of making a passkey.
    pub async fn enrol_options(&self, enrol: &Enrol) -> Result<BeginResponse> {
        self.send(self.request(Method::POST, paths::ENROL_OPTIONS).json(enrol))
            .await
    }

    /// The second half: what the authenticator made.
    pub async fn enrol(&self, finish: &Finish) -> Result<Outcome> {
        let finished: Finished = self
            .send(self.request(Method::POST, paths::ENROL).json(finish))
            .await?;
        Ok(finished.outcome)
    }

    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        let mut request = self
            .http
            .request(method, format!("{}{path}", self.base_url));
        if let Some(token) = &self.token {
            request = request.bearer_auth(token);
        }
        if let Some(via) = self.via {
            request = request.header(VIA_HEADER, via);
        }
        if let Some(link) = &self.link {
            request = request.header(LINK_HEADER, link);
        }
        if let Some(reason) = &self.reason {
            request = request.header(REASON_HEADER, reason.as_bytes());
        }
        request
    }

    async fn send<T: DeserializeOwned>(&self, request: RequestBuilder) -> Result<T> {
        let body = check(request.send().await?).await?.bytes().await?;
        Ok(serde_json::from_slice(&body)?)
    }
}

/// A file that is being downloaded. It can be larger than the memory.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
pub struct Body(reqwest::Response);

#[cfg(not(target_arch = "wasm32"))]
impl Body {
    /// The next bytes, until there are no more.
    pub async fn next(&mut self) -> Result<Option<impl AsRef<[u8]> + use<>>> {
        Ok(self.0.chunk().await?)
    }
}

/// Turns an error response into [`ClientError::Api`]. One without Havn's
/// error body comes from a proxy in between that could not reach Havn.
async fn check(response: reqwest::Response) -> Result<reqwest::Response> {
    let Err(status_error) = response.error_for_status_ref() else {
        return Ok(response);
    };
    let status = response.status();
    match response.json().await {
        Ok(error) => Err(ClientError::Api { status, error }),
        Err(_) => Err(status_error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wait_for_events_ends_after_the_server_must_have_answered() {
        let request = HavnClient::new("http://localhost:7080")
            .events_request(None)
            .build()
            .unwrap();
        let timeout = request.timeout().unwrap();
        assert!(*timeout > havn_api_types::LONGEST_WAIT, "{timeout:?}");
    }
}

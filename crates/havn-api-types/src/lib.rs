//! The Havn wire contract.
//!
//! What crosses HTTP is the UI contract (`havn-ui-contract`) itself: the
//! server sends the [`Snapshot`] and takes [`Command`]s, and every client
//! (the web UI, the CLI) speaks those same types. This crate adds only the
//! envelope around them: the paths, the request and response bodies, and
//! the error body.
//!
//! Rules for this crate (checked by `tools/arch-check`):
//! - data only, and it builds for `wasm32-unknown-unknown`;
//! - within a version, only add optional fields; anything else needs `v2`.

pub mod paths;

use std::time::Duration;

use havn_ui_contract::data::{Command, Outcome, Refusal, Snapshot};
use serde::{Deserialize, Serialize};

/// A command for the server, with the id the client gave it. The answer
/// carries the id back.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CommandRequest {
    pub id: u64,
    pub command: Command,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CommandResponse {
    pub id: u64,
    pub outcome: Outcome,
}

/// The state, and the cursor to ask for the next change with.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct State {
    pub cursor: u64,
    pub snapshot: Snapshot,
}

/// The query of [`paths::EVENTS`]: the cursor of the state the client has.
/// The server answers as soon as its state is at another cursor, or after
/// a while with the same one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventsQuery {
    pub after: Option<u64>,
}

/// The longest the server keeps an events request waiting for a change
/// before it answers with the state as it is. Below the usual proxy timeouts.
pub const LONGEST_WAIT: Duration = Duration::from_secs(25);

/// How long a client waits for the answer to an events request before it
/// takes the connection for lost: the server's longest wait, and time for a
/// slow connection.
pub const EVENTS_TIMEOUT: Duration = Duration::from_secs(LONGEST_WAIT.as_secs() + 15);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Health {
    pub version: String,
}

/// The first half of a passkey ceremony, for the browser.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Begun {
    /// Names the ceremony when the browser comes back with its answer.
    pub ceremony: String,
    /// The options for `navigator.credentials.get` or `.create`, as JSON
    /// in the shape WebAuthn libraries write (`{"publicKey": {…}}`, binary
    /// values in unpadded base64url).
    pub options: String,
}

/// A ceremony begins, or is refused before the browser asks anyone for
/// anything (a lock after failed attempts, a name that is taken).
pub type BeginResponse = Result<Begun, Refusal>;

/// What someone wants a new passkey for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Enrol {
    /// The signed-in person adds one to their account.
    Passkey { name: String },
    /// Someone follows a setup or invitation link, and becomes a person.
    Join {
        link: String,
        name: String,
        email: Option<String>,
        passkey: String,
    },
}

/// The second half of a ceremony: what the browser's authenticator
/// answered, as JSON (`PublicKeyCredential`, binary values in unpadded
/// base64url).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finish {
    pub ceremony: String,
    pub credential: String,
}

/// How a ceremony ended, as a command's answer would say it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Finished {
    pub outcome: Outcome,
}

/// What a server says to join the Havn it was given a token of.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoinRequest {
    pub token: String,
    /// The name it wants to be known by.
    pub name: String,
    /// The version of the Havn on it.
    pub version: String,
    /// Whether it runs Windows.
    pub windows: bool,
}

/// A server is one of Havn's from now on.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Joined {
    /// What its agent proves which server it is with. It is told this once.
    pub credential: String,
}

/// The version of the Havn that asks for [`paths::SERVER_LINK`].
pub const VERSION_HEADER: &str = "x-havn-version";
/// What the connection to [`paths::SERVER_LINK`] is upgraded to.
pub const LINK_PROTOCOL: &str = "havn-link";

/// The setup or invitation link a page was opened with, sent along with
/// its requests for the state so the sign-in page can say what it offers.
/// A header, not the address: the link is a secret and addresses end up in
/// logs.
pub const LINK_HEADER: &str = "x-havn-link";

/// The reason a token gives for a command, kept with the request when the
/// command must wait for a person (an AI agent deleting something).
pub const REASON_HEADER: &str = "x-havn-reason";

/// How a client says what it is, for the audit log: the header
/// [`VIA_HEADER`] with one of these values. Requests without it are taken
/// as coming from the API.
pub const VIA_HEADER: &str = "x-havn-via";
pub const VIA_CLI: &str = "cli";

/// The body of every non-2xx response.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiError {
    pub code: ErrorCode,
    pub message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// Sign in first: no valid session or token came with the request.
    Unauthorized,
    NotFound,
    Invalid,
    /// It was understood and is not done, for the reason in the message.
    Refused,
    Internal,
}

#[cfg(test)]
mod tests {
    use havn_ui_contract::data::apps;

    use super::*;

    #[test]
    fn a_command_crosses_the_wire_unchanged() {
        let request = CommandRequest {
            id: 7,
            command: Command::Apps(apps::Cmd::Create {
                name: "shop".into(),
            }),
        };
        let json = serde_json::to_string(&request).unwrap();
        assert_eq!(
            json,
            r#"{"id":7,"command":{"Apps":{"Create":{"name":"shop"}}}}"#
        );
        assert_eq!(
            serde_json::from_str::<CommandRequest>(&json).unwrap(),
            request
        );
    }

    #[test]
    fn error_codes_use_snake_case_on_the_wire() {
        assert_eq!(
            serde_json::to_string(&ErrorCode::Unauthorized).unwrap(),
            r#""unauthorized""#
        );
    }
}

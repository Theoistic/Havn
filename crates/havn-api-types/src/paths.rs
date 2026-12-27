//! Every route, written once, for the server to register and the clients
//! to call.

/// Everything under this prefix is API; anything else is the web UI.
pub const API_PREFIX: &str = "/api/";

/// Needs no sign-in, so load balancers can probe it.
pub const HEALTH: &str = "/api/health";

/// `POST`, by CI or a Git host's push webhook, with no sign-in: deploys the
/// source of the app whose deploy hook the secret in the path opens.
pub const DEPLOY_HOOK: &str = "/api/hooks/deploy/{secret}";

/// `POST`: one message of an AI agent, in the Model Context Protocol. The
/// UI shows this address too, so the contract has it.
pub const MCP: &str = havn_ui_contract::data::admin::AGENTS_AT;
/// Everything under this prefix is for Git: `/git/<app>.git` is where the
/// code of an app is pushed to.
pub const GIT: &str = "/git/";
/// `GET ?service=`: what an app's repository has, asked before a push or a
/// fetch. This and the next two are Git's smart HTTP protocol, with a token
/// as the password.
pub const GIT_REFS: &str = "/git/{repository}/info/refs";
/// `POST`: a push.
pub const GIT_PUSH: &str = "/git/{repository}/git-receive-pack";
/// `POST`: a clone or a fetch.
pub const GIT_FETCH: &str = "/git/{repository}/git-upload-pack";

/// Version 1 of the UI's API.
pub const UI: &str = "/api/ui/v1";
/// `GET`: the current [`crate::State`].
pub const SNAPSHOT: &str = "/api/ui/v1/snapshot";
/// `POST` a [`crate::CommandRequest`]; the answer is a
/// [`crate::CommandResponse`].
pub const COMMANDS: &str = "/api/ui/v1/commands";
/// `GET` with [`crate::EventsQuery`]: the next [`crate::State`] (long poll).
pub const EVENTS: &str = "/api/ui/v1/events";
/// `GET`, once, by whoever asked for the file: where the answer to a command
/// says one waits (`Receipt::file`).
pub const DOWNLOAD: &str = "/api/ui/v1/files/{secret}";

/// `POST`, no body: the first half of signing in with a passkey; the answer
/// is a [`crate::BeginResponse`].
pub const SIGN_IN_OPTIONS: &str = "/api/ui/v1/passkeys/sign-in/options";
/// `POST` a [`crate::Finish`]: the second half; the answer is a
/// [`crate::Finished`], and a session cookie when it worked.
pub const SIGN_IN: &str = "/api/ui/v1/passkeys/sign-in";
/// `POST` an [`crate::Enrol`]: the first half of making a passkey; the
/// answer is a [`crate::BeginResponse`].
pub const ENROL_OPTIONS: &str = "/api/ui/v1/passkeys/enrol/options";
/// `POST` a [`crate::Finish`]: the second half; the answer is a
/// [`crate::Finished`], and a session cookie when a link was followed.
pub const ENROL: &str = "/api/ui/v1/passkeys/enrol";

/// `POST` a [`crate::JoinRequest`], by `havn join` on another server, whose
/// proof is the token in it; the answer is a [`crate::Joined`].
pub const JOIN_SERVER: &str = "/api/ui/v1/servers/join";
/// `GET`, by the agent of a server that joined, with that server's credential
/// as a bearer token, [`crate::VERSION_HEADER`], and `Upgrade` to
/// [`crate::LINK_PROTOCOL`]: after a 101 the connection is a link, over which
/// Havn reaches that server.
pub const SERVER_LINK: &str = "/api/ui/v1/servers/link";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ui_routes_are_under_their_version_and_the_api() {
        for path in [
            SNAPSHOT,
            COMMANDS,
            EVENTS,
            DOWNLOAD,
            SIGN_IN_OPTIONS,
            SIGN_IN,
            ENROL_OPTIONS,
            ENROL,
            JOIN_SERVER,
            SERVER_LINK,
        ] {
            assert!(path.starts_with(UI), "{path}");
        }
        for path in [HEALTH, UI, DEPLOY_HOOK] {
            assert!(path.starts_with(API_PREFIX), "{path}");
        }
        for path in [GIT_REFS, GIT_PUSH, GIT_FETCH] {
            assert!(path.starts_with(GIT), "{path}");
        }
    }
}

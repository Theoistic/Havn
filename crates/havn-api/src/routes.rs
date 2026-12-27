//! One handler per endpoint: request to the engine, answer to the wire.

use axum::Json;
use axum::extract::State as Shared;
use axum::http::Method;
use axum::http::header::SET_COOKIE;
use axum::response::{IntoResponse, Response};
use havn_api_types::{CommandRequest, CommandResponse, EventsQuery, Health, LONGEST_WAIT, State};
use havn_engine::{Admission, UNKNOWN_TOKEN};
use havn_ui_contract::data::{Command, Receipt, Refusal, Why, session, system};

use crate::AppState;
use crate::error::ApiFailure;
use crate::extract::{Body, Caller, Params};
use crate::session as cookie;

/// What a sign-in attempt sent as a plain command is told: proving who
/// one is takes the passkey endpoints, which the web UI uses.
const USE_A_PASSKEY: &str = "Signing in needs a passkey, which the sign-in page of the web UI asks your browser for. The CLI and the API use a token instead.";

/// The answer where something is at the address, and not for this method.
/// The router adds the header that says for which.
pub(crate) async fn wrong_method(method: Method) -> ApiFailure {
    ApiFailure::wrong_method(format!(
        "This address does not take {method}. The Allow header of this answer says what it takes."
    ))
}

pub(crate) async fn health() -> Json<Health> {
    Json(Health {
        version: env!("CARGO_PKG_VERSION").to_owned(),
    })
}

/// The state now. Someone not signed in sees only the installation's name,
/// and what the link they came with offers.
pub(crate) async fn snapshot(
    Shared(state): Shared<AppState>,
    caller: Caller,
) -> Result<Json<State>, ApiFailure> {
    current(&state, &caller).map(Json)
}

/// The next state after the one the client has.
pub(crate) async fn events(
    Shared(state): Shared<AppState>,
    caller: Caller,
    Params(query): Params<EventsQuery>,
) -> Result<Json<State>, ApiFailure> {
    caller.viewer()?;
    if let Some(after) = query.after {
        state.engine.changed_after(after, LONGEST_WAIT).await;
    }
    current(&state, &caller).map(Json)
}

fn current(state: &AppState, caller: &Caller) -> Result<State, ApiFailure> {
    let (cursor, snapshot) = match caller.viewer()? {
        Some(actor) => state.engine.view(actor),
        None => state
            .engine
            .public_view(&caller.arrival.address, caller.link.as_deref()),
    };
    // It was revoked while it waited for news.
    if caller.by_token && !snapshot.session.signed_in() {
        return Err(ApiFailure::unauthorized_because(UNKNOWN_TOKEN));
    }
    Ok(State { cursor, snapshot })
}

/// A command: checked against what the caller may do, then carried out,
/// refused as denied, or held for a person, as the engine admits it.
pub(crate) async fn command(
    Shared(state): Shared<AppState>,
    caller: Caller,
    Body(request): Body<CommandRequest>,
) -> Response {
    let CommandRequest { id, command } = request;
    let answer = |outcome| Json(CommandResponse { id, outcome });
    match command {
        // "Are you there?" needs no session: it is how a lost connection
        // is found again.
        Command::Session(session::Cmd::Ping) => answer(Ok(Receipt::silent())).into_response(),
        Command::System(system::Cmd::Attempt) => {
            answer(Err(Refusal::new(Why::Refused, USE_A_PASSKEY))).into_response()
        }
        command => {
            let actor = match caller.signed_in() {
                Ok(actor) => actor,
                Err(failure) => return failure.into_response(),
            };
            let signing_out = matches!(command, Command::Session(session::Cmd::SignOut));
            let outcome = match state.engine.admit(actor, &command) {
                Admission::Go => state.engine.answer(actor, command).await,
                Admission::Deny(refusal) => state.engine.deny(actor, &command, refusal),
                Admission::Hold => state.engine.hold(actor, command, caller.reason.as_deref()),
            };
            if signing_out {
                ([(SET_COOKIE, cookie::clear_cookie())], answer(outcome)).into_response()
            } else {
                answer(outcome).into_response()
            }
        }
    }
}

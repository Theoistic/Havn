//! The passkey ceremonies over HTTP: two requests each, with the browser's
//! authenticator in between. The engine does the WebAuthn work; these
//! handlers carry its options and answers, and set the session cookie when
//! a ceremony opened a session.

use axum::Json;
use axum::extract::State as Shared;
use axum::http::StatusCode;
use axum::http::header::{LOCATION, SET_COOKIE};
use axum::response::{IntoResponse, Response};
use havn_api_types::{BeginResponse, Begun, Enrol, Finish, Finished};
use havn_engine::{Enrolment, Signed};

use crate::AppState;
use crate::extract::{Body, Caller, Params};
use crate::session as cookie;

fn begun(begun: havn_engine::Begun) -> Begun {
    Begun {
        ceremony: begun.ceremony,
        options: begun.options,
    }
}

/// The answer to the second half, with the session's cookie if it opened one.
fn finished(state: &AppState, signed: Signed) -> Response {
    let body = Json(Finished {
        outcome: signed.outcome,
    });
    match signed.cookie {
        Some(secret) => {
            let secure = state.engine.public_origin().starts_with("https://");
            ([(SET_COOKIE, cookie::set_cookie(&secret, secure))], body).into_response()
        }
        None => body.into_response(),
    }
}

pub(crate) async fn sign_in_options(
    Shared(state): Shared<AppState>,
    caller: Caller,
) -> Json<BeginResponse> {
    Json(
        state
            .engine
            .begin_sign_in(&caller.arrival.address)
            .map(begun),
    )
}

pub(crate) async fn sign_in(
    Shared(state): Shared<AppState>,
    caller: Caller,
    Body(finish): Body<Finish>,
) -> Response {
    let signed = state
        .engine
        .finish_sign_in(&finish.ceremony, &finish.credential, &caller.arrival);
    finished(&state, signed)
}

pub(crate) async fn enrol_options(
    Shared(state): Shared<AppState>,
    caller: Caller,
    Body(enrol): Body<Enrol>,
) -> Response {
    let enrolment = match enrol {
        Enrol::Passkey { name } => {
            // Only the signed-in person adds to their own account.
            if let Err(failure) = caller.signed_in() {
                return failure.into_response();
            }
            Enrolment::Passkey { name }
        }
        Enrol::Join {
            link,
            name,
            email,
            passkey,
        } => Enrolment::Join {
            link,
            name,
            email,
            passkey,
        },
    };
    let response: BeginResponse = state
        .engine
        .begin_enrolment(enrolment, caller.actor.as_ref())
        .map(begun);
    Json(response).into_response()
}

pub(crate) async fn enrol(
    Shared(state): Shared<AppState>,
    caller: Caller,
    Body(finish): Body<Finish>,
) -> Response {
    let signed = state.engine.finish_enrolment(
        &finish.ceremony,
        &finish.credential,
        caller.actor.as_ref(),
        &caller.arrival,
    );
    finished(&state, signed)
}

/// The key a development sign-in address carries.
#[derive(serde::Deserialize)]
pub(crate) struct DevKey {
    key: String,
}

/// Development only: opens a session without a passkey and goes to the
/// front page. "Not found" unless the server was started for it and the
/// key is right.
pub(crate) async fn dev_sign_in(
    Shared(state): Shared<AppState>,
    caller: Caller,
    Params(DevKey { key }): Params<DevKey>,
) -> Response {
    match state.engine.dev_sign_in(&key, &caller.arrival) {
        Some(secret) => (
            StatusCode::SEE_OTHER,
            [
                (SET_COOKIE, cookie::set_cookie(&secret, false)),
                (LOCATION, "/".to_owned()),
            ],
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

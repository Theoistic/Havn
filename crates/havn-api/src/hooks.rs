//! Deploy hooks: CI, or the push webhook of GitHub, GitLab or Gitea, posts
//! to an app's secret address and its source is deployed.

use axum::body::{Body, Bytes};
use axum::extract::{FromRequest, Path, Request, State as Shared};
use axum::http::header::CONTENT_TYPE;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Form, Json};
use serde::Deserialize;

use crate::AppState;
use crate::error::ApiFailure;
use crate::extract::Caller;

/// The headers Git hosts name their webhook's event in.
const EVENT_HEADERS: [&str; 4] = [
    "x-github-event",
    "x-gitlab-event",
    "x-gitea-event",
    "x-gogs-event",
];

/// What a push webhook's body says was pushed.
#[derive(Deserialize)]
struct Push {
    #[serde(rename = "ref")]
    reference: String,
}

impl Push {
    /// The branch or tag, by the name an app is set up with.
    fn name(self) -> String {
        ["refs/heads/", "refs/tags/"]
            .iter()
            .find_map(|prefix| self.reference.strip_prefix(prefix).map(str::to_owned))
            .unwrap_or(self.reference)
    }
}

/// The form a Git host can be set to send that JSON in.
#[derive(Deserialize)]
struct Wrapped {
    payload: String,
}

/// The push in a webhook sent as a form.
async fn push_in_form(body: Bytes) -> Option<Push> {
    let form = Request::post("/")
        .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(body))
        .ok()?;
    let Form(Wrapped { payload }) = Form::from_request(form, &()).await.ok()?;
    serde_json::from_str(&payload).ok()
}

/// Deploys the app whose hook `secret` opens. The answer is the deploy's
/// outcome: 202 when it started, 409 when it was refused, with the
/// engine's words either way.
pub(crate) async fn deploy(
    Shared(state): Shared<AppState>,
    Path(secret): Path<String>,
    caller: Caller,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let event = EVENT_HEADERS
        .iter()
        .find_map(|name| headers.get(*name)?.to_str().ok());
    if let Some(event) = event.filter(|event| !event.to_ascii_lowercase().contains("push")) {
        return (
            StatusCode::OK,
            format!("Only pushes deploy. This {event} event was answered and changed nothing."),
        )
            .into_response();
    }
    let mut push = serde_json::from_slice::<Push>(&body).ok();
    if event.is_some() && push.is_none() {
        push = push_in_form(body).await;
        if push.is_none() {
            // Not deployed on the chance that it was the right branch, and
            // answered before the secret is looked at, so this says nothing
            // about it.
            return ApiFailure::invalid(
                "This push does not say which branch was pushed, so nothing was deployed. Set the webhook's content type to application/json.",
            )
            .into_response();
        }
    }
    let pushed = push.map(Push::name);
    match state
        .engine
        .hook(&secret, pushed.as_deref(), &caller.arrival.address)
    {
        None => ApiFailure::not_found(
            "There is no deploy hook at this address. It may have been removed, or made again with a new address.",
        )
        .into_response(),
        Some(outcome) => {
            let status = if outcome.is_ok() {
                StatusCode::ACCEPTED
            } else {
                StatusCode::CONFLICT
            };
            (status, Json(outcome)).into_response()
        }
    }
}

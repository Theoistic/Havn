//! Pushing code to Havn, and fetching it back: Git's smart HTTP protocol
//! under `/git/<app>.git`.
//!
//! Git first asks what a repository has (`info/refs`), then sends one
//! request with all it pushes, or asks for all it fetches. A Havn token is
//! the password; whatever user name comes with it does not count. The first
//! request without one is answered with 401, at which Git asks for it.
//!
//! Git shows a refusal to whoever runs it when it is plain text, and in the
//! answer to `info/refs` only. Of a refused push itself it would say no more
//! than the status, so that is answered with 200, and why it was refused is
//! told as Git tells it ([`packets`]).

mod packets;

use std::io;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{FromRequestParts, Path, Query, State as Shared};
use axum::http::header::{
    AUTHORIZATION, CACHE_CONTROL, CONTENT_ENCODING, CONTENT_TYPE, WWW_AUTHENTICATE,
};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use futures_util::stream::{self, BoxStream};
use futures_util::{StreamExt, TryStreamExt};
use havn_engine::builds::{Pieces, Service, Told};
use havn_engine::{Actor, Proof};
use havn_ui_contract::data::{Refusal, Why};
use serde::Deserialize;

use self::packets::Relay;
use crate::AppState;
use crate::extract::arrival;
use crate::gzip;

/// How often a client that waits for a deploy is sent something while there
/// is nothing to say, so that no proxy on the way takes the connection for
/// dead.
const KEEP_ALIVE: Duration = Duration::from_secs(15);

const NO_TOKEN: &str = "Give a Havn token as the password; the user name does not matter. Tokens are made in Havn, under Admin, Tokens.";

fn text(status: StatusCode, message: impl Into<String>) -> Response {
    // Git shows an answer to whoever runs it only if it is this type.
    (status, [(CONTENT_TYPE, "text/plain")], message.into()).into_response()
}

fn refused(refusal: Refusal) -> Response {
    let status = match refusal.why {
        Why::Missing => StatusCode::NOT_FOUND,
        Why::Conflict => StatusCode::CONFLICT,
        Why::Failed => StatusCode::INTERNAL_SERVER_ERROR,
        _ => StatusCode::FORBIDDEN,
    };
    text(status, refusal.message)
}

/// Who runs Git, by the token given as the password.
pub(crate) struct Pusher(Actor);

impl FromRequestParts<AppState> for Pusher {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Response> {
        let proven = match password(&parts.headers) {
            Some(token) => state
                .engine
                .authenticate(Proof::Bearer(&token), &arrival(parts)),
            None => Err(NO_TOKEN.to_owned()),
        };
        proven.map(Self).map_err(|why| {
            let ask = [(WWW_AUTHENTICATE, "Basic realm=\"Havn\"")];
            (ask, text(StatusCode::UNAUTHORIZED, why)).into_response()
        })
    }
}

/// The password of HTTP's Basic sign-in, if there is one.
fn password(headers: &HeaderMap) -> Option<String> {
    let given = headers.get(AUTHORIZATION)?.to_str().ok()?;
    let (scheme, encoded) = given.split_once(' ')?;
    let encoded = scheme.eq_ignore_ascii_case("basic").then_some(encoded)?;
    let decoded = String::from_utf8(BASE64.decode(encoded.trim()).ok()?).ok()?;
    let (_, password) = decoded.split_once(':')?;
    (!password.is_empty()).then(|| password.to_owned())
}

/// The app whose repository is called `repository` in an address.
fn app_of(repository: &str) -> &str {
    repository.strip_suffix(".git").unwrap_or(repository)
}

#[derive(Deserialize)]
pub(crate) struct Asked {
    /// Clients from before smart HTTP leave it out.
    #[serde(default)]
    service: String,
}

/// What a repository has, which Git asks before it pushes or fetches.
pub(crate) async fn refs(
    Shared(state): Shared<AppState>,
    Path(repository): Path<String>,
    Query(asked): Query<Asked>,
    Pusher(actor): Pusher,
) -> Response {
    let service = match asked.service.as_str() {
        "git-receive-pack" => Service::Receive,
        "git-upload-pack" => Service::Upload,
        _ => return text(StatusCode::BAD_REQUEST, "This Git is too old for Havn."),
    };
    match state
        .engine
        .git_refs(&actor, app_of(&repository), service)
        .await
    {
        Ok(refs) => {
            let kind = format!("application/x-{}-advertisement", asked.service);
            let mut body = packets::packet(format!("# service={}\n", asked.service).as_bytes());
            body.extend_from_slice(packets::FLUSH);
            body.extend(refs);
            git(kind, Body::from(body))
        }
        Err(refusal) => refused(refusal),
    }
}

/// Takes in a push, and says what becomes of it for as long as the client
/// listens.
pub(crate) async fn receive(
    Shared(state): Shared<AppState>,
    Path(repository): Path<String>,
    Pusher(actor): Pusher,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let request = match request("git-receive-pack", &headers, body) {
        Ok(request) => request,
        Err(refusal) => return refusal,
    };
    let push = state
        .engine
        .git_push(&actor, app_of(&repository), request)
        .await;
    // Fused: before a large push Git sends an empty one to see whether it
    // may, and nothing is said to that.
    let mut push = push.fuse();
    // The answer begins when there is something to tell, which is once the
    // client has sent everything. Not every proxy passes on one that begins
    // before.
    let first = push.next().await;
    let told = stream::iter(first).chain(push).boxed();
    git(
        "application/x-git-receive-pack-result",
        Body::from_stream(answer(told).map(Ok::<_, io::Error>)),
    )
}

/// Sends a client what it clones or fetches.
pub(crate) async fn upload(
    Shared(state): Shared<AppState>,
    Path(repository): Path<String>,
    Pusher(actor): Pusher,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let request = match request("git-upload-pack", &headers, body) {
        Ok(request) => request,
        Err(refusal) => return refusal,
    };
    match state.engine.git_fetch(&actor, app_of(&repository), request) {
        Ok(answer) => git(
            "application/x-git-upload-pack-result",
            Body::from_stream(answer),
        ),
        Err(refusal) => refused(refusal),
    }
}

/// Any other address under `/git`: opened in a browser, most likely.
pub(crate) fn elsewhere() -> Response {
    text(
        StatusCode::NOT_FOUND,
        "This address is for git push. There is nothing to see here.",
    )
}

fn git(kind: impl Into<String>, body: Body) -> Response {
    let headers = [
        (CONTENT_TYPE, kind.into()),
        (CACHE_CONTROL, "no-store".to_owned()),
    ];
    (headers, body).into_response()
}

/// The body of a client's request to `service`, a piece at a time and
/// unpacked if it came packed. Another type of request is not Git's: a page
/// could make a browser send it.
fn request(service: &str, headers: &HeaderMap, body: Body) -> Result<Pieces, Response> {
    let header = |name| headers.get(name).and_then(|value| value.to_str().ok());
    if header(CONTENT_TYPE) != Some(&format!("application/x-{service}-request")) {
        let message = "This is not a request from Git.";
        return Err(text(StatusCode::UNSUPPORTED_MEDIA_TYPE, message));
    }
    let pieces = body
        .into_data_stream()
        .map_ok(Vec::from)
        .map_err(io::Error::other)
        .boxed();
    match header(CONTENT_ENCODING) {
        None | Some("identity") => Ok(pieces),
        Some("gzip" | "x-gzip") => Ok(gzip::unpack(pieces)),
        Some(other) => Err(text(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            format!("Havn does not read requests packed with {other}."),
        )),
    }
}

/// What a client that pushes is sent: Git's answer, with Havn's lines after
/// it, and a sign of life now and then.
fn answer(told: BoxStream<'static, Result<Told, String>>) -> BoxStream<'static, Vec<u8>> {
    let listening = Some((told, Relay::default()));
    stream::unfold(listening, |listening| async move {
        let (mut told, mut relay) = listening?;
        let piece = match tokio::time::timeout(KEEP_ALIVE, told.next()).await {
            Err(_) => relay.sign_of_life(),
            Ok(Some(Ok(Told::Git(piece)))) => relay.pass_on(&piece),
            Ok(Some(Ok(Told::Line(line)))) => relay.line(&line),
            Ok(Some(Err(error))) => return Some((relay.fail(&error), None)),
            Ok(None) => return Some((relay.end(), None)),
        };
        Some((piece, Some((told, relay))))
    })
    .filter(|piece| std::future::ready(!piece.is_empty()))
    .boxed()
}

#[cfg(test)]
mod tests {
    use havn_api_types::paths;

    use super::*;

    #[test]
    fn the_address_that_is_shown_leads_here() {
        assert_eq!(format!("{}/", havn_engine::builds::PUSH_PATH), paths::GIT);
    }

    #[test]
    fn the_token_is_the_password_and_the_user_does_not_count() {
        let given = |value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(AUTHORIZATION, value.parse().unwrap());
            password(&headers)
        };
        let basic = |pair: &str| given(&format!("Basic {}", BASE64.encode(pair)));
        assert_eq!(basic("anyone:havn_1").as_deref(), Some("havn_1"));
        assert_eq!(basic(":havn_1").as_deref(), Some("havn_1"));
        assert_eq!(basic("havn:"), None);
        assert_eq!(basic("havn"), None);
        assert_eq!(given("Bearer havn_1"), None);
        assert_eq!(given("Basic ???"), None);
        assert_eq!(password(&HeaderMap::new()), None);
    }

    #[test]
    fn a_repository_is_called_after_its_app() {
        assert_eq!(app_of("shop.git"), "shop");
        assert_eq!(app_of("shop"), "shop");
    }
}

//! Other servers: one joins with a token, and its agent keeps a connection
//! open from then on, which is handed on as it is.

use axum::Json;
use axum::extract::{Request, State as Shared};
use axum::http::header::{CONNECTION, UPGRADE};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use havn_api_types::{JoinRequest, Joined, LINK_PROTOCOL, VERSION_HEADER};
use havn_engine::{Joining, Peer};
use hyper::upgrade::{OnUpgrade, Upgraded};
use hyper_util::rt::TokioIo;

use crate::AppState;
use crate::error::ApiFailure;
use crate::extract::{Body, arrival, bearer, header};

/// The connection of an agent, once the request it began as is answered. What
/// goes over it from then on is not HTTP.
pub type Connection = TokioIo<Upgraded>;

/// Takes over the connections that the agents of other servers make.
pub trait Links: Send + Sync {
    /// The agent of `server` is at the other end of `connection`.
    fn take(&self, server: Peer, connection: Connection);
}

pub(crate) async fn join(
    Shared(state): Shared<AppState>,
    parts: Parts,
    Body(request): Body<JoinRequest>,
) -> Result<Json<Joined>, ApiFailure> {
    let JoinRequest {
        token,
        name,
        version,
        windows,
    } = request;
    let joining = Joining {
        token,
        name,
        version,
        windows,
    };
    let joined = state.engine.join(joining, &arrival(&parts).address);
    match joined {
        Ok(credential) => Ok(Json(Joined { credential })),
        Err(refusal) => Err(ApiFailure::refused(refusal.message)),
    }
}

/// Whether a request asks for its connection to become a link.
fn asks_for_a_link(headers: &HeaderMap) -> bool {
    header(headers, UPGRADE.as_str())
        .is_some_and(|protocol| protocol.eq_ignore_ascii_case(LINK_PROTOCOL))
}

pub(crate) async fn link(
    Shared(state): Shared<AppState>,
    request: Request,
) -> Result<Response, ApiFailure> {
    let (mut parts, _) = request.into_parts();
    let Some(links) = state.links else {
        return Err(ApiFailure::not_found("This Havn has no other servers."));
    };
    let credential = bearer(&parts.headers).unwrap_or_default();
    let version = header(&parts.headers, VERSION_HEADER).unwrap_or_default();
    let server = match state.engine.recognise(credential, version) {
        Some(Ok(server)) => server,
        Some(Err(refusal)) => return Err(ApiFailure::refused(refusal.message)),
        None => {
            return Err(ApiFailure::unauthorized_because(
                "Havn does not know this server: it was removed there, or never joined. To add it again, make a join token on Havn's page Servers and run `havn join` here.",
            ));
        }
    };
    let upgrade = parts.extensions.remove::<OnUpgrade>();
    let Some(upgrade) = upgrade.filter(|_| asks_for_a_link(&parts.headers)) else {
        return Err(ApiFailure::upgrade_required(
            "This address is for the agent of another server, whose connection becomes a link. If an agent asked, something between it and Havn does not pass on the headers Connection and Upgrade.",
        ));
    };
    tokio::spawn(async move {
        match upgrade.await {
            Ok(connection) => links.take(server, TokioIo::new(connection)),
            Err(error) => {
                let server = server.name();
                tracing::debug!(server, %error, "an agent left before it was linked");
            }
        }
    });
    let headers = [(CONNECTION, "upgrade"), (UPGRADE, LINK_PROTOCOL)];
    Ok((StatusCode::SWITCHING_PROTOCOLS, headers).into_response())
}

//! The HTTP API, and the static web UI under every other path.
//!
//! The API is the UI contract (`havn-ui-contract`) over HTTP, under
//! `/api/ui/v1`, as `havn-api-types` spells it:
//!
//! - `GET /snapshot`: the state now, with a cursor;
//! - `GET /events?after=<cursor>`: the next state, as soon as there is one
//!   (a long poll, answered after at most 25 seconds either way);
//! - `POST /commands`: a command with the client's id; the answer is the
//!   command's outcome, a refusal included;
//! - `GET /files/<secret>`: a file a command made, once, at the address its
//!   outcome gave.
//!
//! Why a long poll: the UI wants the whole state whenever it changes, which
//! is about once a second, and a missed change costs nothing because each
//! state replaces the last. A plain request that waits does that with no
//! extra protocol on either side, through any proxy, and the browser and
//! the CLI share one client (`havn-client`). Server-sent events or a
//! WebSocket would save a request a second; worth it once there are many
//! clients or the state is sent as changes rather than whole. It is sent
//! compressed to a client that reads gzip, as every browser does.
//!
//! AI agents have an address of their own, `POST /mcp`: tools over the
//! Model Context Protocol, which end in the same commands and the same
//! state ([`mcp`]).
//!
//! # Signing in
//!
//! People sign in with a passkey, in two requests with the browser's
//! authenticator in between (`/passkeys/sign-in/options`, then
//! `/passkeys/sign-in`); a success sets a session cookie the browser sends
//! by itself from then on. Making a passkey works the same way
//! (`/passkeys/enrol…`), for the signed-in person's account or for someone
//! following the setup link `havn server` prints at its first start or an
//! invitation link. Machines send a token as a bearer token instead: one
//! made under Admin, Tokens, or the bootstrap token `havn server` was
//! started with.
//!
//! A deploy hook (`POST /api/hooks/deploy/<secret>`) needs no sign-in: the
//! secret in its address is the proof, and all it can do is deploy its
//! app's source. Pushing code ([`git`], under `/git`) takes a token as
//! Git sends one, as a password. Another server ([`servers`]) shows a join
//! token once, and a credential of its own from then on, which opens nothing
//! but the connection of its agent.
//!
//! Every command is checked before it is carried out: a token only does
//! what its scope allows, and a destructive command from a token waits for
//! a person instead (`Engine::admit`). The engine decides all of it; this
//! crate is an adapter and holds no business logic: each handler reads the
//! request, asks the [`Engine`], and writes the answer.

mod downloads;
mod error;
mod extract;
mod git;
mod gzip;
mod headers;
mod hooks;
mod mcp;
mod passkeys;
mod routes;
mod servers;
pub mod session;
mod ui;

use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::middleware::from_fn;
use axum::routing::{get, post};
use axum::{Extension, Router};
use havn_api_types::paths;
use havn_engine::Engine;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

pub use servers::{Connection, Links};
pub use ui::{UiAsset, UiAssets};

/// How long open requests get to finish at shutdown.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(10);

/// What every request handler can reach.
#[derive(Clone)]
pub struct AppState {
    /// The installation: its state, and who may sign in and do what.
    pub engine: Engine,
    /// The built web UI, if this binary embeds one.
    pub ui: Option<Arc<dyn UiAssets>>,
    /// Who takes over the connections of other servers, if they can join.
    pub links: Option<Arc<dyn Links>>,
}

/// Development only: the address that signs a browser in without a
/// passkey, with `?key=` as `havn server --dev --no-passkey` prints it.
/// Answers "not found" on a server started without that.
pub const DEV_SIGN_IN: &str = "/dev/sign-in";

/// Every route. The paths come from `havn-api-types`, where the client
/// reads them too.
pub fn router(state: AppState) -> Router {
    Router::new()
        .route(paths::HEALTH, get(routes::health))
        .route(
            paths::SNAPSHOT,
            get(routes::snapshot).layer(from_fn(gzip::compress)),
        )
        .route(
            paths::EVENTS,
            get(routes::events).layer(from_fn(gzip::compress)),
        )
        .route(paths::COMMANDS, post(routes::command))
        .route(paths::DOWNLOAD, get(downloads::fetch))
        .route(paths::DEPLOY_HOOK, post(hooks::deploy))
        .route(paths::GIT_REFS, get(git::refs))
        .route(paths::GIT_PUSH, post(git::receive))
        .route(paths::GIT_FETCH, post(git::upload))
        .route(paths::SIGN_IN_OPTIONS, post(passkeys::sign_in_options))
        .route(paths::SIGN_IN, post(passkeys::sign_in))
        .route(paths::ENROL_OPTIONS, post(passkeys::enrol_options))
        .route(paths::ENROL, post(passkeys::enrol))
        .route(paths::JOIN_SERVER, post(servers::join))
        .route(paths::SERVER_LINK, get(servers::link))
        .route(
            paths::MCP,
            post(mcp::serve).layer(Extension(mcp::Agents::default())),
        )
        .route(DEV_SIGN_IN, get(passkeys::dev_sign_in))
        .fallback(ui::serve)
        .method_not_allowed_fallback(routes::wrong_method)
        .layer(from_fn(headers::add))
        .with_state(state)
}

/// Serves until `shutdown` completes, then gives open requests ten seconds
/// to finish. A download that was paused would otherwise keep Havn from
/// stopping, while the proxy has already stopped serving the apps.
pub async fn serve(
    listener: TcpListener,
    state: AppState,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    serve_router(listener, router(state), shutdown, SHUTDOWN_GRACE).await
}

async fn serve_router(
    listener: TcpListener,
    router: Router,
    shutdown: impl Future<Output = ()> + Send + 'static,
    grace: Duration,
) -> std::io::Result<()> {
    let stopping = CancellationToken::new();
    let stop = stopping.clone();
    let serving = axum::serve(
        listener,
        router.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        shutdown.await;
        stop.cancel();
    });
    let grace_is_over = async {
        stopping.cancelled().await;
        tokio::time::sleep(grace).await;
    };
    tokio::select! {
        ended = serving.into_future() => ended,
        () = grace_is_over => {
            tracing::warn!("some requests were still open at shutdown and are cut off");
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpStream;
    use tokio_util::io::ReaderStream;

    use super::*;

    #[tokio::test]
    async fn a_download_nobody_reads_does_not_keep_the_server_from_stopping() {
        let endless = || async { Body::from_stream(ReaderStream::new(tokio::io::repeat(b'x'))) };
        let router = Router::new().route("/", get(endless));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let shutdown = CancellationToken::new();
        let serving = tokio::spawn(serve_router(
            listener,
            router,
            shutdown.clone().cancelled_owned(),
            Duration::from_millis(100),
        ));
        let mut client = TcpStream::connect(address).await.unwrap();
        client
            .write_all(b"GET / HTTP/1.1\r\nHost: havn\r\n\r\n")
            .await
            .unwrap();
        client.read_exact(&mut [0; 64]).await.unwrap();

        shutdown.cancel();
        tokio::time::timeout(Duration::from_secs(10), serving)
            .await
            .expect("it stops all the same")
            .unwrap()
            .unwrap();
    }
}

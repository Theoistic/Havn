//! Docker's API over any connection, for an engine that no socket of this
//! machine leads to.

use std::io;
use std::time::Duration;

use bollard::errors::Error as DockerError;
use bollard::{API_DEFAULT_VERSION, BollardRequest, Docker};
use hyper::body::Incoming;
use hyper::client::conn::http1;
use hyper::header::{HOST, HeaderValue};
use hyper::{Response, Uri};
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::bounded::{Bounded, Mark};

/// How long the engine may take to begin its answer, as over its own
/// socket, and as long again to end it. One with a [`Mark`] may go on for
/// as long as somebody reads it.
const TIMEOUT_SECONDS: u64 = 120;

/// A client that makes a connection with `dial` for each request.
pub(crate) fn client<D, F, S>(dial: D) -> Result<Docker, DockerError>
where
    D: Fn() -> F + Send + Sync + 'static,
    F: Future<Output = io::Result<S>> + Send + 'static,
    S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
{
    let transport = move |request| {
        let connecting = dial();
        async move { send(connecting.await?, request).await }
    };
    Docker::connect_with_custom_transport(
        transport,
        Some("http://engine"),
        TIMEOUT_SECONDS,
        API_DEFAULT_VERSION,
    )
}

async fn send(
    connection: impl AsyncRead + AsyncWrite + Send + Unpin + 'static,
    mut request: BollardRequest,
) -> Result<Response<Incoming>, DockerError> {
    let mark = request.extensions_mut().remove::<Mark>();
    let connection = Bounded::new(connection, mark, Duration::from_secs(TIMEOUT_SECONDS));
    let (mut sender, connection) = http1::handshake(TokioIo::new(connection)).await?;
    // Ends with the answer, or with whoever stops reading it: the engine
    // then sees that nobody waits for it any more. With upgrades, because a
    // command run in a container takes the connection over.
    tokio::spawn(connection.with_upgrades());
    // A server is asked for a path. Whose it is, goes beside it.
    if let Some(path) = request.uri().path_and_query() {
        *request.uri_mut() = Uri::from(path.clone());
    }
    request
        .headers_mut()
        .insert(HOST, HeaderValue::from_static("engine"));
    Ok(sender.send_request(request).await?)
}

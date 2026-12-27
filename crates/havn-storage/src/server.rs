//! The listener: HTTP/1.1 and HTTP/2 connections handed to `s3s`.

use std::future::Future;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use hyper_util::server::conn::auto;
use hyper_util::server::graceful::GracefulShutdown;
use s3s::config::{S3Config, StaticConfigProvider};
use s3s::service::{S3Service, S3ServiceBuilder};
use tokio::net::TcpListener;

use crate::access::{Gate, Rules, Secrets};
use crate::s3::Service;
use crate::store::Store;

/// How long a client gets to send a request's headers.
const HEADERS_WITHIN: Duration = Duration::from_secs(30);
/// How long uploads and downloads under way get to finish at shutdown.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(10);

/// The S3 service: Havn's operations behind `s3s`'s parsing and signature
/// checks, with every request signed unless [`Rules`] lets it through.
fn service(store: Arc<Store>, gate: Arc<Gate>) -> S3Service {
    let mut config = S3Config::default();
    // Only S3 itself is spoken here, not STS.
    config.sig_v4_allowed_services = vec!["s3".to_owned()];
    let mut builder = S3ServiceBuilder::new(Service {
        store,
        gate: Arc::clone(&gate),
    });
    builder.set_config(Arc::new(StaticConfigProvider::new(Arc::new(config))));
    builder.set_auth(Secrets(Arc::clone(&gate)));
    builder.set_access(Rules(gate));
    builder.build()
}

pub async fn serve(
    store: Arc<Store>,
    gate: Arc<Gate>,
    listener: TcpListener,
    shutdown: impl Future<Output = ()>,
) -> io::Result<()> {
    let service = service(store, gate);
    let mut builder = auto::Builder::new(TokioExecutor::new());
    builder
        .http1()
        .timer(TokioTimer::new())
        .header_read_timeout(HEADERS_WITHIN);
    let graceful = GracefulShutdown::new();
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            () = &mut shutdown => break,
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    let connection = builder
                        .serve_connection(TokioIo::new(stream), service.clone())
                        .into_owned();
                    let connection = graceful.watch(connection);
                    tokio::spawn(async move {
                        if let Err(error) = connection.await {
                            tracing::debug!(%error, "an S3 connection ended with an error");
                        }
                    });
                }
                Err(error) => {
                    // Out of file descriptors, usually: wait a little
                    // rather than spin.
                    tracing::warn!(%error, "could not accept an S3 connection");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            },
        }
    }
    drop(listener);
    if tokio::time::timeout(SHUTDOWN_GRACE, graceful.shutdown())
        .await
        .is_err()
    {
        tracing::warn!("some S3 transfers were still under way at shutdown");
    }
    Ok(())
}

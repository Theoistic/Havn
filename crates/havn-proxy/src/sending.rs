//! Sending a request on to a container, and how long its answer may take.

use std::future::Future;
use std::pin::{Pin, pin};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use bytes::Bytes;
use http::Request;
use hyper::body::{Body, Frame, Incoming, SizeHint};
use tokio::time::Instant;

/// Sends `request` with `send` and waits for the answer to begin. It may
/// take `limit` from when the last piece of the request was passed on, so a
/// long upload goes through and one that stalls is given up. `None`: no
/// answer began in time.
pub(crate) async fn answer_to<F: Future>(
    request: Request<Incoming>,
    limit: Duration,
    send: impl FnOnce(Request<Sending>) -> F,
) -> Option<F::Output> {
    let last = LastPiece(Arc::new(Mutex::new(Instant::now())));
    let request = request.map(|body| Sending {
        body,
        last: last.clone(),
    });
    let mut answer = pin!(send(request));
    loop {
        let until = *last.lock() + limit;
        if until <= Instant::now() {
            return None;
        }
        // If pieces went out while it waited, it waits on from the last one.
        if let Ok(answer) = tokio::time::timeout_at(until, &mut answer).await {
            return Some(answer);
        }
    }
}

/// When a piece of a request's body was last passed on.
#[derive(Clone)]
struct LastPiece(Arc<Mutex<Instant>>);

impl LastPiece {
    fn lock(&self) -> MutexGuard<'_, Instant> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The body of a request on its way to a container, noting when each piece
/// of it, and its end, is passed on.
pub(crate) struct Sending {
    body: Incoming,
    last: LastPiece,
}

impl Body for Sending {
    type Data = Bytes;
    type Error = hyper::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, hyper::Error>>> {
        let piece = ready!(Pin::new(&mut self.body).poll_frame(cx));
        *self.last.lock() = Instant::now();
        Poll::Ready(piece)
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

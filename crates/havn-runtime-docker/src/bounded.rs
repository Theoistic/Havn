//! How much of an answer is taken in from an engine on another server. It
//! runs there with rights of its own, and whatever became of it must not take
//! the memory of the Havn that all servers share.

use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use bollard::{BollardRequest, Docker};
use hyper::header::{CONNECTION, HeaderValue};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::watch;
use tokio::time::{Sleep, sleep};

/// The longest answer that is one whole, such as the list of containers.
const LONGEST: usize = 32 * 1024 * 1024;
/// The longest item of an answer that goes on, such as a line of a log. The
/// engine cuts what a container prints into much smaller ones.
const LONGEST_ITEM: usize = 4 * 1024 * 1024;

/// Why a connection ends before its answer does.
const TOO_LONG: (io::ErrorKind, &str) = (
    io::ErrorKind::TimedOut,
    "the engine did not end its answer in time",
);
const UNREAD: (io::ErrorKind, &str) = (
    io::ErrorKind::ConnectionAborted,
    "nobody reads the answer any more",
);

/// The items of one answer that goes on for as long as somebody reads it.
/// Every other answer is one whole, and has to end.
///
/// Whoever reads them keeps this for as long. All connections made for them
/// close with it, also those that nothing else would close: BuildKit asks
/// its questions during a build over one of its own.
#[derive(Default)]
pub(crate) struct Items {
    /// How much was read since the last one.
    read: Arc<AtomicUsize>,
    reader: watch::Sender<()>,
}

/// Marks a request as one for [`Items`].
#[derive(Clone)]
pub(crate) struct Mark {
    read: Arc<AtomicUsize>,
    reader: watch::Receiver<()>,
}

impl Mark {
    /// Returns once nobody reads the items any more.
    async fn unread(mut self) {
        while self.reader.changed().await.is_ok() {}
    }
}

impl Items {
    /// `docker` for one request with such an answer. Call [`Items::taken`]
    /// for each item it gives.
    pub fn of(docker: &Docker) -> (Docker, Self) {
        let items = Self::default();
        let mark = Mark {
            read: items.read.clone(),
            reader: items.reader.subscribe(),
        };
        let docker = docker.clone().with_request_modifier(move |mut request| {
            request.extensions_mut().insert(mark.clone());
            last(request)
        });
        (docker, items)
    }

    pub fn taken(&self) {
        self.read.store(0, Ordering::Relaxed);
    }
}

/// `request` as the last one on its connection. One that says itself what
/// becomes of the connection is left as it is.
///
/// Engines are written in Go. Its server wants the whole of a request before
/// it begins to answer, for the sake of the next one. A build's log begins
/// while its files are still on their way: the server then throws them away,
/// and the build waits for them for ever. With no next one it does not.
pub(crate) fn last(mut request: BollardRequest) -> BollardRequest {
    let close = HeaderValue::from_static("close");
    request.headers_mut().entry(CONNECTION).or_insert(close);
    request
}

/// A connection for one request, which fails when its answer is longer than
/// it may be, or does not end in time.
pub(crate) struct Bounded<S> {
    io: S,
    read: Arc<AtomicUsize>,
    most: usize,
    ends: Ends,
}

enum Ends {
    /// An answer that goes on may be quiet for as long as somebody reads it.
    WithReader(Pin<Box<dyn Future<Output = ()> + Send>>),
    /// This long after it began.
    Within(Duration),
    At(Pin<Box<Sleep>>),
}

impl<S> Bounded<S> {
    pub fn new(io: S, mark: Option<Mark>, limit: Duration) -> Self {
        let (read, most, ends) = match mark {
            Some(mark) => {
                let read = mark.read.clone();
                let ends = Ends::WithReader(Box::pin(mark.unread()));
                (read, LONGEST_ITEM, ends)
            }
            None => (Arc::default(), LONGEST, Ends::Within(limit)),
        };
        Self {
            io,
            read,
            most,
            ends,
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Bounded<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let over = match &mut this.ends {
            Ends::Within(_) => None,
            Ends::At(end) => end.as_mut().poll(cx).is_ready().then_some(TOO_LONG),
            Ends::WithReader(end) => end.as_mut().poll(cx).is_ready().then_some(UNREAD),
        };
        if let Some((kind, why)) = over {
            return Poll::Ready(Err(io::Error::new(kind, why)));
        }
        let before = buf.filled().len();
        ready!(Pin::new(&mut this.io).poll_read(cx, buf))?;
        let read = buf.filled().len() - before;
        if let Ends::Within(limit) = this.ends {
            this.ends = Ends::At(Box::pin(sleep(limit)));
        }
        if this.read.fetch_add(read, Ordering::Relaxed) + read > this.most {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the engine sent more at once than Havn takes",
            )));
        }
        Poll::Ready(Ok(()))
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Bounded<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.io).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}

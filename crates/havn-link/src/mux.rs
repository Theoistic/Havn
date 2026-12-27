//! One connection that carries many streams, and why it ended.

use std::fmt;
use std::future::poll_fn;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::sync::{mpsc, oneshot, watch};
use tokio_util::compat::{Compat, TokioAsyncReadCompatExt as _};
use yamux::{Config, Connection, Mode};

use crate::Io;
use crate::places::STREAMS;
use crate::wire::{Heard, Wire};

/// How long nothing at all may be heard from the other side.
pub const SILENCE: Duration = Duration::from_secs(20);

/// The most streams the agent has at once. Havn counts one as closed as soon
/// as it has let go of it, the agent once it has noticed.
pub(crate) const ANSWERED: usize = 2 * STREAMS;
/// yamux ends the connection when there are more than this.
const STREAMS_LIMIT: usize = 3 * STREAMS;
/// The window every stream starts with.
const WINDOW: usize = yamux::DEFAULT_CREDIT as usize;
/// What yamux may add to the windows of streams that carry much, such as an
/// image on its way to another server. So one of them has at most 1 MiB on
/// its way, which is still 80 Mbit/s when an answer takes 100 ms. Everything
/// else on the link waits behind that: about a second at 10 Mbit/s. yamux
/// would otherwise go on until every buffer on the way is full.
const EXTRA_WINDOW: usize = 768 * 1024;

/// Why a link has ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ended {
    /// This side closed it.
    Here,
    /// The other side closed it, or its program ended.
    There,
    /// Nothing was heard from the other side for [`SILENCE`].
    Silent,
    /// The connection failed, or carried something that is no link.
    Failed(String),
}

impl fmt::Display for Ended {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Here => write!(f, "the link was closed on this side"),
            Self::There => write!(f, "the other side closed the link"),
            Self::Silent => write!(
                f,
                "nothing was heard from the other side for {} seconds",
                SILENCE.as_secs()
            ),
            Self::Failed(why) => write!(f, "the link failed: {why}"),
        }
    }
}

/// Whether a link has ended, and why, as its streams see it.
#[derive(Clone)]
pub(crate) struct Fate {
    ended: watch::Receiver<Option<Ended>>,
    /// Held while yamux carries something.
    carrying: Arc<Mutex<()>>,
}

impl Fate {
    /// Waits until the link has ended.
    pub async fn ended(&mut self) -> Ended {
        match self.ended.wait_for(Option::is_some).await {
            Ok(why) => why.clone().unwrap_or(Ended::Here),
            // What carried the link was dropped, with its runtime.
            Err(_) => Ended::Here,
        }
    }

    /// Why it has ended, if it has. yamux ends the streams before it says
    /// that the connection is gone, so this waits until it has said so.
    pub fn now(&self) -> Option<Ended> {
        drop(self.carrying.lock().unwrap_or_else(PoisonError::into_inner));
        self.ended.borrow().clone()
    }
}

/// Someone who waits for a new stream.
pub(crate) type Ask = oneshot::Sender<yamux::Stream>;

pub(crate) struct Mux<S> {
    connection: Connection<Compat<Wire<S>>>,
    heard: Heard,
    asks: mpsc::Receiver<Ask>,
    /// The ask a stream is being opened for.
    asked: Option<Ask>,
    ended: watch::Sender<Option<Ended>>,
    fate: Fate,
}

impl<S: Io> Mux<S> {
    /// Havn's side, which opens a stream for each of `asks`.
    pub fn opening(io: S, asks: mpsc::Receiver<Ask>) -> Self {
        Self::new(io, Mode::Client, asks)
    }

    /// The agent's side, which opens none.
    pub fn answering(io: S) -> Self {
        Self::new(io, Mode::Server, mpsc::channel(1).1)
    }

    fn new(io: S, mode: Mode, asks: mpsc::Receiver<Ask>) -> Self {
        let mut config = Config::default();
        config
            .set_max_connection_receive_window(Some(STREAMS_LIMIT * WINDOW + EXTRA_WINDOW))
            .set_max_num_streams(STREAMS_LIMIT);
        let wire = Wire::new(io);
        let (ended, ends) = watch::channel(None);
        Self {
            heard: wire.heard(),
            connection: Connection::new(wire.compat(), config, mode),
            asks,
            asked: None,
            ended,
            fate: Fate {
                ended: ends,
                carrying: Arc::default(),
            },
        }
    }

    pub fn fate(&self) -> Fate {
        self.fate.clone()
    }

    /// Ends the link. Its streams can say why.
    pub fn end(self, why: Ended) {
        self.ended.send_replace(Some(why));
    }

    /// The next stream the other side opens, or why the link has ended.
    /// Everything on the link moves only while this is awaited; it may be
    /// given up and called again.
    pub async fn accept(&mut self) -> Result<yamux::Stream, Ended> {
        loop {
            let too_long = tokio::time::sleep_until(self.heard.at() + SILENCE);
            tokio::select! {
                // First, so that what has arrived counts as heard even when
                // this program was held up for longer than that.
                biased;
                accepted = poll_fn(|cx| self.poll_accept(cx)) => return accepted,
                () = too_long => {}
            }
            if self.heard.at().elapsed() >= SILENCE {
                self.ended.send_replace(Some(Ended::Silent));
                return Err(Ended::Silent);
            }
        }
    }

    fn poll_accept(&mut self, cx: &mut Context<'_>) -> Poll<Result<yamux::Stream, Ended>> {
        let carrying = self.fate.carrying.clone();
        let _carrying = carrying.lock().unwrap_or_else(PoisonError::into_inner);
        let accepted = self.poll_connection(cx);
        if let Poll::Ready(Err(why)) = &accepted {
            self.ended.send_replace(Some(why.clone()));
        }
        accepted
    }

    fn poll_connection(&mut self, cx: &mut Context<'_>) -> Poll<Result<yamux::Stream, Ended>> {
        loop {
            if let Poll::Ready(next) = self.connection.poll_next_inbound(cx) {
                return Poll::Ready(match next {
                    Some(Ok(stream)) => Ok(stream),
                    Some(Err(error)) => Err(Ended::Failed(error.to_string())),
                    None => Err(Ended::There),
                });
            }
            if self.asked.is_none() {
                let Poll::Ready(Some(ask)) = self.asks.poll_recv(cx) else {
                    return Poll::Pending;
                };
                self.asked = Some(ask);
            }
            match self.connection.poll_new_outbound(cx) {
                Poll::Ready(Ok(stream)) => {
                    if let Some(ask) = self.asked.take() {
                        // Whoever asked may have stopped waiting.
                        let _ = ask.send(stream);
                    }
                }
                Poll::Ready(Err(error)) => {
                    return Poll::Ready(Err(Ended::Failed(error.to_string())));
                }
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

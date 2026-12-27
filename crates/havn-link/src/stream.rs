//! One stream of a link, as a connection.
//!
//! Every yamux frame of a stream begins with a byte that says what it is:
//! data, or the end of what this side sends. yamux has an end of its own,
//! but reports a stream that was cut off in the same way, and says nothing
//! to the other side when a stream that was ended is then dropped. Here an
//! end is an end, everything else is an error, and dropping a stream always
//! tells the other side.

use std::future::poll_fn;
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, ready};

use futures_util::io::AsyncWrite as _;
use futures_util::stream::StreamExt as _;
use tokio::io::{AsyncBufRead, AsyncRead, AsyncWrite, ReadBuf};

use crate::mux::{Ended, Fate};
use crate::places::Place;

const DATA: u8 = 0;
const END: u8 = 1;

/// How much of a write goes into one frame: what yamux sends at once, less
/// the byte that says what it is.
pub(crate) const PIECE: usize = 16 * 1024 - 1;

/// A connection to somewhere on the other server.
///
/// A way that was ended reads as an end. A stream that was let go of, or
/// whose link is gone, fails, so that half an answer never passes for a
/// whole one. What had arrived by then is read first.
pub struct Stream {
    receiving: Receiving,
    sending: Sending,
}

/// What both halves use.
struct Shared {
    yamux: Mutex<yamux::Stream>,
    link: Fate,
    /// Its place among the streams Havn may have open.
    _place: Option<Place>,
}

impl Shared {
    fn yamux(&self) -> MutexGuard<'_, yamux::Stream> {
        self.yamux.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Why nothing goes through any more.
    fn cut(&self) -> io::Error {
        match self.link.now() {
            Some(ended) => cut_by(&ended),
            None => io::Error::new(
                io::ErrorKind::ConnectionReset,
                "the other side let go of this connection",
            ),
        }
    }
}

/// What is said on a stream that `ended` has cut.
fn cut_by(ended: &Ended) -> io::Error {
    io::Error::new(io::ErrorKind::ConnectionReset, ended.to_string())
}

impl Stream {
    pub(crate) fn new(yamux: yamux::Stream, link: Fate, place: Option<Place>) -> Self {
        let shared = Arc::new(Shared {
            yamux: Mutex::new(yamux),
            link,
            _place: place,
        });
        Self {
            receiving: Receiving {
                shared: shared.clone(),
                frame: None,
                ended: false,
            },
            sending: Sending {
                shared,
                frame: Vec::new(),
                ended: false,
            },
        }
    }

    /// Tells the other side that the stream has arrived. yamux opens no
    /// more while 256 are not known to have, so those that wait for a place
    /// that does not answer would hold up all others.
    pub(crate) async fn acknowledge(&mut self) -> io::Result<()> {
        self.sending.frame.clear();
        self.sending.frame.push(DATA);
        poll_fn(|cx| self.sending.poll_send(cx)).await.map(drop)
    }

    pub(crate) fn into_split(self) -> (Receiving, Sending) {
        (self.receiving, self.sending)
    }
}

/// The half of a stream that reads.
pub(crate) struct Receiving {
    shared: Arc<Shared>,
    /// The frame being read, and how far.
    frame: Option<(yamux::Packet, usize)>,
    ended: bool,
}

impl Receiving {
    /// Fails once the link has ended.
    pub fn link_ended(&self) -> impl Future<Output = io::Error> + use<> {
        let mut link = self.shared.link.clone();
        async move { cut_by(&link.ended().await) }
    }

    /// Whether the other side has let go of the stream, or the link has
    /// ended. What had arrived by then can still be read.
    pub fn is_abandoned(&self) -> bool {
        self.shared.yamux().is_closed()
    }

    /// For when nobody wants to read more: drops what still comes, and says
    /// when the other side has let go of the stream or the link has ended.
    pub fn poll_abandoned(&mut self, cx: &mut Context<'_>) -> Poll<io::Error> {
        loop {
            if !matches!(ready!(self.shared.yamux().poll_next_unpin(cx)), Some(Ok(_))) {
                return Poll::Ready(self.shared.cut());
            }
        }
    }

    /// Makes sure that there is a frame with something left to read, unless
    /// the other side has ended its way.
    fn poll_frame(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        while !self.ended
            && self
                .frame
                .as_ref()
                .is_none_or(|(frame, at)| *at == frame.as_ref().len())
        {
            self.frame = None;
            let Some(Ok(frame)) = ready!(self.shared.yamux().poll_next_unpin(cx)) else {
                return Poll::Ready(Err(self.shared.cut()));
            };
            match frame.as_ref().first() {
                Some(&DATA) => self.frame = Some((frame, 1)),
                Some(&END) => self.ended = true,
                _ => {
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "the other side sent something that is neither data nor an end",
                    )));
                }
            }
        }
        Poll::Ready(Ok(()))
    }
}

impl AsyncBufRead for Receiving {
    fn poll_fill_buf(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<&[u8]>> {
        let this = self.get_mut();
        ready!(this.poll_frame(cx))?;
        Poll::Ready(Ok(this
            .frame
            .as_ref()
            .map_or(&[], |(frame, at)| &frame.as_ref()[*at..])))
    }

    fn consume(mut self: Pin<&mut Self>, amount: usize) {
        if let Some((_, at)) = &mut self.frame {
            *at += amount;
        }
    }
}

impl AsyncRead for Receiving {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let data = ready!(self.as_mut().poll_fill_buf(cx))?;
        let taken = data.len().min(buf.remaining());
        buf.put_slice(&data[..taken]);
        self.consume(taken);
        Poll::Ready(Ok(()))
    }
}

/// The half of a stream that writes.
pub(crate) struct Sending {
    shared: Arc<Shared>,
    /// The frame being sent.
    frame: Vec<u8>,
    ended: bool,
}

impl Sending {
    /// Sends `self.frame`, or the beginning of it: says how much.
    fn poll_send(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<usize>> {
        Pin::new(&mut *self.shared.yamux())
            .poll_write(cx, &self.frame)
            .map_err(|_| self.shared.cut())
    }
}

impl AsyncWrite for Sending {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.ended {
            return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
        }
        if buf.is_empty() {
            return Poll::Ready(Ok(0));
        }
        self.frame.clear();
        self.frame.push(DATA);
        self.frame.extend_from_slice(&buf[..buf.len().min(PIECE)]);
        loop {
            // One byte is only what the frame is: the window had no room
            // for more.
            let sent = ready!(self.poll_send(cx))?;
            if sent > 1 {
                return Poll::Ready(Ok(sent - 1));
            }
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut *self.shared.yamux())
            .poll_flush(cx)
            .map_err(|_| self.shared.cut())
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if !self.ended {
            self.frame.clear();
            self.frame.push(END);
            ready!(self.poll_send(cx))?;
            self.ended = true;
        }
        self.poll_flush(cx)
    }
}

impl AsyncRead for Stream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.receiving).poll_read(cx, buf)
    }
}

impl AsyncWrite for Stream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.sending).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.sending).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.sending).poll_shutdown(cx)
    }
}

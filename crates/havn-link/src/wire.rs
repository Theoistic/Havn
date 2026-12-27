//! The connection below the streams, as yamux reads and writes it.

use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, ready};

use bytes::{Buf as _, BytesMut};
use tokio::io::{AsyncRead, AsyncWrite, BufWriter, ReadBuf};
use tokio::time::Instant;
use tokio_util::io::poll_read_buf;

use crate::Io;

/// Room for a frame and its header, so that they go out in one write.
const WRITE_BUFFER: usize = 32 * 1024;
/// How much is asked of the connection at once.
const READ: usize = 64 * 1024;
/// How much is read ahead while a write is stuck. More than what two
/// systems keep in the buffers of one connection.
const READ_AHEAD: usize = 8 * 1024 * 1024;

/// Buffers both ways, notes when something was last heard, and keeps reading
/// while a write is stuck.
///
/// yamux does not read while it has an answer to a ping to write. Two sides
/// that both send as fast as they can could so wait for each other for ever:
/// each cannot write because the other does not read. Reading ahead here
/// always lets the other side finish what it is writing.
pub(crate) struct Wire<S> {
    io: BufWriter<S>,
    ahead: BytesMut,
    heard: Heard,
}

/// When something was last heard from the other side.
#[derive(Clone)]
pub(crate) struct Heard(Arc<Mutex<Instant>>);

impl Heard {
    pub fn at(&self) -> Instant {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn now(&self) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Instant::now();
    }
}

impl<S: Io> Wire<S> {
    pub fn new(io: S) -> Self {
        Self {
            io: BufWriter::with_capacity(WRITE_BUFFER, io),
            ahead: BytesMut::new(),
            heard: Heard(Arc::new(Mutex::new(Instant::now()))),
        }
    }

    pub fn heard(&self) -> Heard {
        self.heard.clone()
    }

    /// Reads once. Zero means that the other side has ended the connection.
    fn poll_fill(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<usize>> {
        self.ahead.reserve(READ);
        let read = ready!(poll_read_buf(Pin::new(&mut self.io), cx, &mut self.ahead))?;
        if read > 0 {
            self.heard.now();
        }
        Poll::Ready(Ok(read))
    }
}

impl<S: Io> AsyncRead for Wire<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.ahead.is_empty() {
            ready!(this.poll_fill(cx))?;
        }
        let ready = this.ahead.len().min(buf.remaining());
        buf.put_slice(&this.ahead[..ready]);
        this.ahead.advance(ready);
        Poll::Ready(Ok(()))
    }
}

impl<S: Io> AsyncWrite for Wire<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let written = Pin::new(&mut this.io).poll_write(cx, buf);
        if written.is_pending() {
            // An end or an error met here is met again by the next read.
            while this.ahead.len() < READ_AHEAD
                && matches!(this.poll_fill(cx), Poll::Ready(Ok(read)) if read > 0)
            {}
        }
        written
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().io).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().io).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, duplex};

    use super::*;

    /// Each side only reads once it has written everything, as yamux does
    /// with the answer to a ping.
    #[tokio::test]
    async fn two_sides_that_both_write_do_not_wait_for_each_other() {
        const LENGTH: usize = 1024 * 1024;
        let (one, other) = duplex(1024);
        let side = |io, byte: u8| async move {
            let mut wire = Wire::new(io);
            wire.write_all(&vec![byte; LENGTH]).await.expect("write");
            let mut received = vec![0; LENGTH];
            // What is left in the write buffer goes out while the other
            // side still writes.
            let (flushed, read) = {
                let (mut from, mut to) = tokio::io::split(wire);
                tokio::join!(to.flush(), from.read_exact(&mut received))
            };
            flushed.expect("flush");
            read.expect("read");
            received
        };
        let both = async { tokio::join!(side(one, 1), side(other, 2)) };
        let (by_one, by_other) = tokio::time::timeout(Duration::from_secs(30), both)
            .await
            .expect("neither waits for ever");
        assert!(by_one.iter().all(|byte| *byte == 2));
        assert!(by_other.iter().all(|byte| *byte == 1));
    }
}

//! Carrying bytes between a stream and a connection of this machine.
//!
//! Each way goes on by itself. Where nothing can be written any more, the
//! other way still carries what had been said before: a command that ends
//! while it is typed to has printed something. Where nothing can be read any
//! more though it had not ended, the connection is lost, and both ways are
//! over.

use std::future::poll_fn;
use std::io;
use std::pin::{Pin, pin};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use tokio::io::{AsyncBufRead, AsyncRead, AsyncWrite, BufReader, copy, sink, split};
use tokio::net::TcpStream;
use tokio::time::{Instant, sleep, timeout};

use crate::Stream;
use crate::stream::PIECE;

/// How long nothing may move between a visitor and an app that does not take
/// what it is sent, or once one way of the connection is over. A visitor that
/// has left looks just like one that has said everything, and one that leaves
/// while the app does not take its last words is not noticed at all. Havn's
/// proxy waits as long for an app.
const PATIENCE: Duration = Duration::from_secs(60);
/// How often the agent looks whether anybody still wants what an app or the
/// engine does not take. yamux only tells those who read on.
const LOOK: Duration = Duration::from_secs(5);
/// How long a visitor may take to notice that it has its whole answer.
const LEAVING: Duration = Duration::from_secs(5);

/// Who is at the end of a connection of this machine.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Local {
    /// On Havn's server: someone who came over a way.
    Visitor,
    /// On the agent's server.
    App,
    /// On the agent's server, with a socket that knows no reset: when it can
    /// no longer be written to, its answer can still have an end.
    Engine,
}

/// How far one way of a connection has come.
enum At {
    /// It waits for something to carry.
    Reading,
    /// It has something that the other end does not take yet.
    Writing,
    /// Everything was read, and the other end is being told so.
    Ending,
    Ended,
    /// The other end takes no more. What there is to read is still there.
    Refused(io::Error),
    /// Nothing more can be read, though there was no end.
    Lost(io::Error),
}

/// One way of a connection: what is read from one side is written to the
/// other.
struct Way<R, W> {
    from: R,
    to: W,
    at: At,
}

impl<R: AsyncBufRead + Unpin, W: AsyncWrite + Unpin> Way<R, W> {
    fn new(from: R, to: W) -> Self {
        Self {
            from,
            to,
            at: At::Reading,
        }
    }

    fn is_over(&self) -> bool {
        matches!(self.at, At::Ended | At::Refused(_) | At::Lost(_))
    }

    /// Carries what it can now, and says whether it got any further. An end
    /// that is not `trusted` counts as a loss.
    fn poll_carry(&mut self, cx: &mut Context<'_>, trusted: bool) -> bool {
        let mut further = false;
        while !self.is_over() && self.poll_step(cx, trusted).is_ready() {
            further = true;
        }
        further
    }

    fn poll_step(&mut self, cx: &mut Context<'_>, trusted: bool) -> Poll<()> {
        self.at = match self.at {
            At::Reading => match ready!(Pin::new(&mut self.from).poll_fill_buf(cx)) {
                Ok([]) if trusted => At::Ending,
                Ok([]) => At::Lost(io::ErrorKind::ConnectionReset.into()),
                Ok(_) => At::Writing,
                Err(error) => At::Lost(error),
            },
            // What was read is still there until it is consumed.
            At::Writing => match ready!(Pin::new(&mut self.from).poll_fill_buf(cx)) {
                Ok(piece) => match ready!(Pin::new(&mut self.to).poll_write(cx, piece)) {
                    Ok(0) => At::Refused(io::ErrorKind::WriteZero.into()),
                    Ok(written) => {
                        Pin::new(&mut self.from).consume(written);
                        At::Reading
                    }
                    Err(error) => At::Refused(error),
                },
                Err(error) => At::Lost(error),
            },
            At::Ending => match ready!(Pin::new(&mut self.to).poll_shutdown(cx)) {
                Ok(()) => At::Ended,
                Err(error) => At::Refused(error),
            },
            At::Ended | At::Refused(_) | At::Lost(_) => return Poll::Pending,
        };
        Poll::Ready(())
    }
}

/// Carries both ways until both are over, or until nobody is left at the
/// other end of one of them. Fails unless all that came over the stream was
/// passed on, up to its end: `local` must then not look as if it had ended.
pub(crate) async fn carry(
    stream: Stream,
    local: &mut (impl AsyncRead + AsyncWrite + Unpin),
    who: Local,
) -> io::Result<()> {
    let (receiving, sending) = stream.into_split();
    let (from_local, to_local) = split(local);
    let link_ended = receiving.link_ended();
    let mut inward = Way::new(receiving, to_local);
    let mut outward = Way::new(BufReader::with_capacity(PIECE, from_local), sending);

    let limit = match who {
        Local::Visitor => PATIENCE,
        Local::App | Local::Engine => LOOK,
    };
    let mut waited = pin!(sleep(limit));
    let carrying = poll_fn(|cx| {
        let mut further = inward.poll_carry(cx, true);
        // TCP takes no more only once the connection was reset, and may say
        // so just once: what then looks like an end is none.
        let trusted = who == Local::Engine || !matches!(inward.at, At::Refused(_));
        further |= outward.poll_carry(cx, trusted);
        if inward.is_over() && outward.is_over()
            || matches!(inward.at, At::Lost(_))
            || matches!(outward.at, At::Lost(_))
        {
            return Poll::Ready(Ok(()));
        }
        if inward.is_over()
            && let Poll::Ready(why) = inward.from.poll_abandoned(cx)
        {
            return Poll::Ready(Err(why));
        }

        if further {
            waited.as_mut().reset(Instant::now() + limit);
        }
        let not_taken = matches!(inward.at, At::Writing | At::Ending);
        let idle = matches!((&inward.at, &outward.at), (At::Reading, At::Reading));
        let limited = match who {
            // It may read as slowly as it likes, and use the connection
            // when it likes.
            Local::Visitor => !not_taken && !idle,
            Local::App | Local::Engine => not_taken,
        };
        while limited && waited.as_mut().poll(cx).is_ready() {
            if who == Local::Visitor {
                return Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("nothing moved for {} seconds", limit.as_secs()),
                )));
            }
            if inward.from.is_abandoned() {
                return Poll::Ready(Err(io::ErrorKind::ConnectionReset.into()));
            }
            waited.as_mut().reset(Instant::now() + limit);
        }
        Poll::Pending
    });
    let given_up = tokio::select! {
        // First, so that what has arrived is passed on if it is taken.
        biased;
        over = carrying => over,
        why = link_ended => Err(why),
    };
    match (inward.at, outward.at) {
        (At::Ended, _) => Ok(()),
        (At::Refused(why) | At::Lost(why), _) | (_, At::Lost(why)) => Err(why),
        _ => given_up,
    }
}

/// Carries a stream to an app.
pub(crate) async fn carry_app(stream: Stream, mut app: TcpStream) -> io::Result<()> {
    carry_tcp(stream, &mut app, Local::App).await
}

/// Carries a stream to someone who came over a way.
pub(crate) async fn carry_visitor(stream: Stream, mut visitor: TcpStream) -> io::Result<()> {
    carry_tcp(stream, &mut visitor, Local::Visitor).await?;
    // An app may answer and leave before it was told everything. To close
    // while the visitor still speaks would reset its connection, and could
    // take the end of the answer away from it.
    let _ = timeout(LEAVING, copy(&mut visitor, &mut sink())).await;
    Ok(())
}

/// One whose stream was cut off is reset, so that whoever is at its end does
/// not take half an answer for a whole one.
async fn carry_tcp(stream: Stream, tcp: &mut TcpStream, who: Local) -> io::Result<()> {
    // Small pieces are passed on at once: the ends decide what to gather.
    let _ = tcp.set_nodelay(true);
    let carried = carry(stream, tcp, who).await;
    if carried.is_err() {
        reset(tcp);
    }
    carried
}

/// Makes a connection end in an error for whoever is at its other end, once
/// it is dropped.
pub(crate) fn reset(tcp: &TcpStream) {
    let _ = tcp.set_zero_linger();
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, DuplexStream, ReadBuf, duplex};
    use tokio::task::JoinHandle;

    use super::*;
    use crate::Link;
    use crate::testing::{linked, stream};

    const DAY: Duration = Duration::from_secs(24 * 3600);
    /// More than there is room for on the way.
    const LARGE: usize = 4 * 1024 * 1024;

    /// A visitor, an app that it is carried to, and how that goes.
    async fn carried() -> (Link, DuplexStream, DuplexStream, JoinHandle<io::Result<()>>) {
        let (link, mut connections) = linked();
        let stream = link.engine().await.expect("it opens");
        let app = connections.recv().await.expect("it arrives");
        let (visitor, mut local) = duplex(1024);
        let carrying = tokio::spawn(async move { carry(stream, &mut local, Local::Visitor).await });
        (link, visitor, app, carrying)
    }

    async fn outcome(carrying: JoinHandle<io::Result<()>>) -> io::Result<()> {
        let ended = timeout(2 * PATIENCE, carrying).await;
        ended
            .expect("it does not last for ever")
            .expect("it goes on")
    }

    /// The other server has let go of `app` too.
    async fn is_let_go(mut app: DuplexStream) {
        let mut rest = Vec::new();
        app.read_to_end(&mut rest).await.expect("what was sent");
        while app.write_all(b"too late").await.is_ok() {
            sleep(Duration::from_millis(1)).await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_visitor_that_leaves_an_app_that_never_answers_is_forgotten() {
        for takes_it in [true, false] {
            let (_link, mut visitor, app, carrying) = carried().await;
            let asked = vec![1; if takes_it { 100 } else { LARGE }];
            let asking = timeout(Duration::from_secs(1), visitor.write_all(&asked)).await;
            assert_eq!(asking.is_ok(), takes_it);
            drop(visitor);

            let since = Instant::now();
            let given_up = outcome(carrying).await.unwrap_err();
            assert_eq!(given_up.kind(), io::ErrorKind::TimedOut);
            assert!(since.elapsed() <= PATIENCE);
            is_let_go(app).await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_connection_may_be_idle_and_a_visitor_may_read_when_it_likes() {
        let (_link, mut visitor, mut app, carrying) = carried().await;
        sleep(DAY).await;
        visitor.write_all(b"hello").await.expect("it is there");
        let mut heard = [0; 5];
        app.read_exact(&mut heard).await.expect("it is there");

        let answering = tokio::spawn(async move {
            app.write_all(&vec![2; LARGE]).await.expect("it is taken");
        });
        sleep(DAY).await;
        assert!(!answering.is_finished());
        let mut answer = Vec::new();
        visitor.read_to_end(&mut answer).await.expect("it is there");
        assert_eq!(answer.len(), LARGE);
        drop(visitor);
        outcome(carrying).await.expect("it ended well");
    }

    #[tokio::test(start_paused = true)]
    async fn a_visitor_that_does_not_read_is_cut_off_with_the_link() {
        let (link, visitor, mut app, carrying) = carried().await;
        let answering = app.write_all(&[2; LARGE]);
        assert!(timeout(Duration::from_secs(1), answering).await.is_err());
        link.close();
        let since = Instant::now();
        let cut = outcome(carrying).await.unwrap_err();
        assert_eq!(cut.to_string(), "the link was closed on this side");
        assert_eq!(since.elapsed(), Duration::ZERO);
        drop(visitor);
        is_let_go(app).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_answer_arrives_though_its_question_was_not_heard_to_the_end() {
        for _ in 0..100 {
            let (_link, visitor, mut app, carrying) = carried().await;
            let (mut hearing, mut asking) = split(visitor);
            let asking =
                tokio::spawn(async move { while asking.write_all(&[1; 1000]).await.is_ok() {} });
            app.read_exact(&mut [0; 5000]).await.expect("the question");
            app.write_all(b"too large").await.expect("the answer");
            drop(app);
            let mut answer = String::new();
            hearing.read_to_string(&mut answer).await.expect("it ends");
            assert_eq!(answer, "too large");
            outcome(carrying).await.expect("it ended well");
            asking.await.expect("it goes on");
        }
    }

    /// Something that listens no more once it is spoken to, and a moment
    /// later says why and is gone.
    #[derive(Default)]
    struct Leaving {
        spoken_to: bool,
        looked_at: usize,
    }

    impl AsyncRead for Leaving {
        fn poll_read(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            self.looked_at += usize::from(self.spoken_to);
            match self.looked_at {
                0 | 1 => {
                    cx.waker().wake_by_ref();
                    return Poll::Pending;
                }
                2 => buf.put_slice(b"no such file"),
                _ => {}
            }
            Poll::Ready(Ok(()))
        }
    }

    impl AsyncWrite for Leaving {
        fn poll_write(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
            _: &[u8],
        ) -> Poll<io::Result<usize>> {
            self.spoken_to = true;
            Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()))
        }

        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn what_was_said_before_leaving_arrives_and_of_an_app_it_is_not_all() {
        for (who, is_all) in [(Local::Engine, true), (Local::App, false)] {
            let (mut havn, agent) = stream().await;
            let carrying =
                tokio::spawn(async move { carry(agent, &mut Leaving::default(), who).await });
            havn.write_all(b"are you there?").await.expect("it is sent");
            let mut said = Vec::new();
            let read = timeout(PATIENCE, havn.read_to_end(&mut said)).await;
            assert_eq!(said, b"no such file");
            assert_eq!(read.expect("it does not last for ever").is_ok(), is_all);
            outcome(carrying).await.expect_err("it was not heard");
        }
    }
}

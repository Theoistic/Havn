//! A link from both of its sides, with nothing but this process between.

#![allow(clippy::unwrap_used)] // test code; clippy only exempts `#[test]` functions

mod common;

use std::future::poll_fn;
use std::io::{self, ErrorKind};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use common::{Line, Server, app, echo, exchange, linked, no_app, pattern};
use futures_util::{AsyncReadExt as _, AsyncWriteExt as _};
use havn_link::{Ended, Io, Link, SILENCE, Targets, serve};
use tokio::io::{
    AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, DuplexStream, ReadBuf, duplex,
};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep, timeout};
use tokio_util::compat::TokioAsyncReadCompatExt as _;
use yamux::{Config, Connection, Mode};

const SOON: Duration = Duration::from_secs(30);

#[tokio::test(flavor = "multi_thread")]
async fn many_streams_run_at_once() {
    let port = app(echo).await;
    let (link, _agent, _line) = linked(Server::new(echo));
    let mut streams = JoinSet::new();
    for number in 0..300_usize {
        let link = link.clone();
        streams.spawn(async move {
            let stream = if number % 2 == 0 {
                link.port(port).await.unwrap()
            } else {
                link.engine().await.unwrap()
            };
            let body = pattern(number as u8, 1000 + number * 97);
            assert!(exchange(stream, body.clone()).await.unwrap() == body);
        });
    }
    while let Some(ended) = timeout(SOON, streams.join_next()).await.unwrap() {
        ended.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn large_bodies_pass_both_ways_at_once_beside_a_stream_nobody_reads() {
    const LARGE: usize = 24 * 1024 * 1024;
    let port = app(async |stream| {
        let received = exchange(stream, pattern(2, LARGE)).await.unwrap();
        assert!(received == pattern(1, LARGE));
    })
    .await;
    let poured = Arc::new(AtomicUsize::new(0));
    let pour = {
        let poured = poured.clone();
        move |mut stream: DuplexStream| {
            let poured = poured.clone();
            async move {
                while stream.write_all(&[7; 1024]).await.is_ok() {
                    poured.fetch_add(1024, Ordering::Relaxed);
                }
            }
        }
    };
    let (link, _agent, _line) = linked(Server::new(pour));

    let mut slow = link.engine().await.unwrap();
    for _ in 0..2 {
        let stream = link.port(port).await.unwrap();
        let received = timeout(SOON, exchange(stream, pattern(1, LARGE))).await;
        assert!(received.unwrap().unwrap() == pattern(2, LARGE));
    }

    // The one that nobody reads was held up, and goes on when it is read.
    let held = poured.load(Ordering::Relaxed);
    assert!(held < 2 * 1024 * 1024, "{held} bytes were taken in");
    let mut more = vec![0; 4 * held];
    timeout(SOON, slow.read_exact(&mut more))
        .await
        .unwrap()
        .unwrap();
    assert!(more.iter().all(|byte| *byte == 7));
}

#[tokio::test]
async fn one_way_ends_while_the_other_goes_on() {
    let port = app(async |mut stream| {
        let mut asked = String::new();
        stream.read_to_string(&mut asked).await.unwrap();
        stream
            .write_all(format!("you said {asked}").as_bytes())
            .await
            .unwrap();
    })
    .await;
    let (link, _agent, _line) = linked(Server::new(echo));
    let mut stream = link.port(port).await.unwrap();
    stream.write_all(b"hello").await.unwrap();
    stream.shutdown().await.unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).await.unwrap();
    assert_eq!(answer, "you said hello");
}

#[tokio::test]
async fn a_port_on_which_nothing_listens_is_refused_and_the_link_goes_on() {
    let (link, _agent, _line) = linked(Server::new(echo));
    let refused = link.port(no_app().await).await.err().unwrap();
    assert_eq!(refused.kind(), ErrorKind::ConnectionRefused);
    assert_eq!(link.host().await.unwrap(), b"a server");
}

#[tokio::test]
async fn a_server_says_what_it_was_told_to_or_why_it_cannot() {
    let said: Vec<u8> = pattern(3, 1_000_000);
    let (link, _agent, _line) = linked(Server::new(echo).saying(Ok(said.clone())));
    assert!(link.host().await.unwrap() == said);

    let failing = Server::new(echo).saying(Err(io::Error::other("its disk cannot be read")));
    let (link, _agent, _line) = linked(failing);
    let refused = link.host().await.unwrap_err();
    assert_eq!(refused.to_string(), "its disk cannot be read");

    let (link, _agent, _line) = linked(Server::new(echo).saying(Ok(vec![0; 1024 * 1024 + 1])));
    let refused = link.host().await.unwrap_err();
    assert_eq!(refused.kind(), ErrorKind::InvalidData);
}

#[tokio::test]
async fn a_link_cut_in_mid_stream_fails_both_ends_of_it() {
    let (seen, mut sees) = mpsc::unbounded_channel();
    let port = app(move |mut stream| {
        let seen = seen.clone();
        async move {
            stream.write_all(b"half an answ").await.unwrap();
            let mut asked = Vec::new();
            seen.send(stream.read_to_end(&mut asked).await).unwrap();
        }
    })
    .await;
    let (link, agent, line) = linked(Server::new(echo));
    let mut stream = link.port(port).await.unwrap();
    stream.write_all(b"half a quest").await.unwrap();
    let mut answer = [0; 12];
    stream.read_exact(&mut answer).await.unwrap();

    line.cut();
    let read = timeout(SOON, stream.read(&mut answer)).await.unwrap();
    assert_eq!(read.unwrap_err().kind(), ErrorKind::ConnectionReset);
    assert!(stream.write_all(b"ion").await.is_err());
    let app_read = timeout(SOON, sees.recv()).await.unwrap().unwrap();
    assert!(app_read.is_err(), "the app takes it for a whole question");

    assert_eq!(link.closed().await, Ended::There);
    assert_eq!(agent.await.unwrap(), Ended::There);
    let refused = link.engine().await.err().unwrap();
    assert_eq!(refused.kind(), ErrorKind::NotConnected);
    assert_eq!(refused.to_string(), "the other side closed the link");
}

#[tokio::test]
async fn closing_a_link_or_dropping_it_ends_it_for_the_agent_too() {
    let (link, agent, _line) = linked(Server::new(echo));
    let mut stream = link.engine().await.unwrap();
    link.close();
    assert!(stream.read_u8().await.is_err());
    assert_eq!(link.closed().await, Ended::Here);
    assert_eq!(agent.await.unwrap(), Ended::There);

    let (link, agent, _line) = linked(Server::new(echo));
    let mut stream = link.engine().await.unwrap();
    drop(link);
    assert!(stream.read_u8().await.is_err());
    assert_eq!(agent.await.unwrap(), Ended::There);
}

/// An engine behind a named pipe: it cannot be told that one way has ended,
/// says nothing, and only sees that its connection is closed. It takes what
/// it is sent, or not even that.
struct Pipe {
    takes: bool,
    _open: mpsc::Sender<()>,
}

impl AsyncRead for Pipe {
    fn poll_read(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Poll::Pending
    }
}

impl AsyncWrite for Pipe {
    fn poll_write(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.takes {
            Poll::Ready(Ok(buf.len()))
        } else {
            Poll::Pending
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

struct Piped {
    takes: bool,
    open: mpsc::Sender<()>,
}

#[async_trait]
impl Targets for Piped {
    async fn engine(&self) -> io::Result<Box<dyn Io>> {
        Ok(Box::new(Pipe {
            takes: self.takes,
            _open: self.open.clone(),
        }))
    }

    async fn host(&self) -> io::Result<Vec<u8>> {
        std::future::pending().await
    }
}

/// The agent's server has let go of everything it opened for Havn, once the
/// `Piped` that opened it is gone too.
async fn all_closed(mut open: mpsc::Receiver<()>) {
    assert_eq!(timeout(SOON, open.recv()).await.unwrap(), None);
}

#[tokio::test(start_paused = true)]
async fn a_stream_that_is_dropped_closes_its_connection_also_when_nothing_moves() {
    for (takes, ended_first) in [(true, false), (true, true), (false, false)] {
        let (opened, open) = mpsc::channel(1);
        let (link, agent, line) = linked(Piped {
            takes,
            open: opened,
        });
        let mut stream = link.engine().await.unwrap();
        stream.write_all(b"build this").await.unwrap();
        if ended_first {
            stream.shutdown().await.unwrap();
        }
        // The connection closes with the stream, not with the link.
        let with_it = open.sender_strong_count();
        drop(stream);
        timeout(SOON, async {
            while open.sender_strong_count() == with_it {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        line.cut();
        agent.await.unwrap();
        all_closed(open).await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_connection_that_takes_nothing_is_closed_with_the_link() {
    let (opened, open) = mpsc::channel(1);
    let (link, agent, line) = linked(Piped {
        takes: false,
        open: opened,
    });
    let mut stream = link.engine().await.unwrap();
    let pour = async { while stream.write_all(&[1; 1000]).await.is_ok() {} };
    timeout(Duration::from_secs(1), pour).await.unwrap_err();
    let since = Instant::now();
    line.cut();
    agent.await.unwrap();
    all_closed(open).await;
    assert_eq!(since.elapsed(), Duration::ZERO);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_app_that_falls_over_has_not_ended_its_answer() {
    let port = app(async |mut stream| {
        stream.read_exact(&mut [0; 5000]).await.unwrap();
        stream.write_all(b"half an answ").await.unwrap();
        // Resets the connection.
        stream.set_zero_linger().unwrap();
    })
    .await;
    let (link, _agent, _line) = linked(Server::new(echo));
    for _ in 0..50 {
        let (mut from, mut to) = tokio::io::split(link.port(port).await.unwrap());
        let asking = tokio::spawn(async move { while to.write_all(&[1; 1000]).await.is_ok() {} });
        let read = timeout(SOON, from.read_to_end(&mut Vec::new())).await;
        assert_eq!(
            read.unwrap().unwrap_err().kind(),
            ErrorKind::ConnectionReset
        );
        asking.await.unwrap();
    }
}

#[tokio::test]
async fn there_is_a_most_of_streams_and_a_free_place_once_one_is_dropped() {
    let (opened, _open) = mpsc::channel(1);
    let (link, _agent, _line) = linked(Piped {
        takes: true,
        open: opened,
    });
    let mut streams = Vec::new();
    let refused = loop {
        match link.engine().await {
            Ok(stream) => streams.push(stream),
            Err(refused) => break refused,
        }
    };
    assert_eq!(streams.len(), 1024);
    assert_eq!(
        refused.to_string(),
        "there are 1024 connections open to the container engine of that server already, which is the most"
    );
    // Over and over: the agent's side is not left with those let go of.
    for _ in 0..3 {
        streams.truncate(24);
        while streams.len() < 1024 {
            streams.push(link.engine().await.unwrap());
        }
    }
}

#[tokio::test(start_paused = true)]
async fn streams_let_go_of_faster_than_the_agent_notices_do_not_end_the_link() {
    let (opened, _open) = mpsc::channel(1);
    let (link, _agent, _line) = linked(Piped {
        takes: false,
        open: opened,
    });
    let mut let_go = 0;
    for _ in 0..20_000 {
        match link.engine().await {
            Ok(mut stream) => stream.write_all(b"build this").await.unwrap(),
            Err(_) => let_go += 1,
        }
    }
    assert!(let_go > 0, "the agent took them all");
    sleep(Duration::from_secs(10)).await;
    link.engine().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn places_that_do_not_answer_hold_up_no_other() {
    let (opened, _open) = mpsc::channel(1);
    let (link, _agent, _line) = linked(Piped {
        takes: true,
        open: opened,
    });
    let mut asking = JoinSet::new();
    for _ in 0..1000 {
        let link = link.clone();
        asking.spawn(async move { link.host().await });
    }
    sleep(Duration::from_secs(1)).await;
    let since = Instant::now();
    link.engine().await.unwrap();
    assert_eq!(since.elapsed(), Duration::ZERO);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_large_transfer_does_not_keep_the_others_waiting() {
    let pour = async |mut stream: DuplexStream| {
        while stream.write_all(&[7; 16 * 1024]).await.is_ok() {}
    };
    // The buffers on the way take a second and a half to empty.
    let (havn, agent, line) = Line::carrying(10_000_000, 16 * 1024 * 1024);
    let _agent = tokio::spawn(serve(agent, Arc::new(Server::new(pour))));
    let link = Link::new(havn);
    // An answer that takes long at first makes yamux widen its windows.
    line.fall_silent();
    let widening = tokio::spawn({
        let link = link.clone();
        async move { link.engine().await }
    });
    sleep(Duration::from_millis(500)).await;
    line.flow_again();
    let mut transfer = widening.await.unwrap().unwrap();
    let reading = tokio::spawn(async move {
        let mut buffer = vec![0; 64 * 1024];
        while let Ok(1..) = transfer.read(&mut buffer).await {}
    });
    sleep(Duration::from_secs(4)).await;
    for _ in 0..3 {
        let since = Instant::now();
        link.host().await.unwrap();
        let took = since.elapsed();
        assert!(took < Duration::from_millis(700), "it took {took:?}");
    }
    assert!(!reading.is_finished());
}

#[tokio::test(start_paused = true)]
async fn a_line_that_is_slow_to_begin_is_as_good_as_any() {
    let (link, agent, line) = linked(Server::new(echo));
    line.fall_silent();
    sleep(Duration::from_secs(11)).await;
    line.flow_again();
    sleep(Duration::from_secs(3600)).await;
    assert_eq!(link.host().await.unwrap(), b"a server");
    assert!(!agent.is_finished());
}

#[tokio::test(flavor = "multi_thread")]
async fn every_stream_can_say_why_its_link_has_ended() {
    for _ in 0..100 {
        let (link, _agent, line) = linked(Server::new(echo));
        let mut streams = JoinSet::new();
        for _ in 0..8 {
            let mut stream = link.engine().await.unwrap();
            streams.spawn(async move { stream.read_u8().await.unwrap_err().to_string() });
        }
        line.cut();
        while let Some(why) = streams.join_next().await {
            assert_eq!(why.unwrap(), "the other side closed the link");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn an_idle_link_stays_and_a_silent_one_is_given_up_on_both_sides() {
    let (link, agent, line) = linked(Server::new(echo));
    let mut stream = link.engine().await.unwrap();
    sleep(Duration::from_secs(24 * 3600)).await;
    stream.write_all(b"still there?").await.unwrap();
    let mut answer = [0; 12];
    stream.read_exact(&mut answer).await.unwrap();
    assert_eq!(&answer, b"still there?");

    line.fall_silent();
    let since = Instant::now();
    assert!(stream.read_u8().await.is_err());
    assert!(since.elapsed() <= SILENCE);
    assert!(since.elapsed() > SILENCE / 2);
    assert_eq!(link.closed().await, Ended::Silent);
    assert_eq!(agent.await.unwrap(), Ended::Silent);
    let refused = link.engine().await.err().unwrap();
    assert_eq!(
        refused.to_string(),
        "nothing was heard from the other side for 20 seconds"
    );
}

#[tokio::test(start_paused = true)]
async fn a_place_that_does_not_answer_is_given_up_in_time() {
    let (opened, _open) = mpsc::channel(1);
    let (link, _agent, _line) = linked(Piped {
        takes: true,
        open: opened,
    });
    let since = Instant::now();
    let refused = link.host().await.unwrap_err();
    assert_eq!(refused.to_string(), "there was no answer within 8 seconds");
    assert!(since.elapsed() < Duration::from_secs(10));
}

#[tokio::test]
async fn what_is_no_link_ends_with_the_reason() {
    let words = b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n";

    let (near, mut far) = duplex(1024);
    let link = Link::new(near);
    far.write_all(words).await.unwrap();
    assert!(matches!(link.closed().await, Ended::Failed(_)));

    let (near, mut far) = duplex(1024);
    let agent = tokio::spawn(serve(near, Arc::new(Server::new(echo))));
    far.write_all(words).await.unwrap();
    assert!(matches!(agent.await.unwrap(), Ended::Failed(_)));
}

/// One side of a link as something else than Havn would play it: it opens a
/// stream, sends `bytes` on it and gives what comes back until the stream
/// is let go of.
fn stranger(connection: DuplexStream, mode: Mode, bytes: Vec<u8>) -> oneshot::Receiver<Vec<u8>> {
    let (say, said) = oneshot::channel();
    tokio::spawn(async move {
        let mut connection = Connection::new(connection.compat(), Config::default(), mode);
        let mut stream = poll_fn(|cx| connection.poll_new_outbound(cx))
            .await
            .unwrap();
        tokio::spawn(async move {
            stream.write_all(&bytes).await.unwrap();
            stream.flush().await.unwrap();
            let mut back = Vec::new();
            let _ = stream.read_to_end(&mut back).await;
            let _ = say.send(back);
        });
        while let Some(Ok(_)) = poll_fn(|cx| connection.poll_next_inbound(cx)).await {}
    });
    said
}

/// A message as it goes over a stream.
fn message(length: u32, body: &[u8]) -> Vec<u8> {
    [&[0], &length.to_be_bytes()[..], body].concat()
}

#[tokio::test(start_paused = true)]
async fn an_agent_refuses_an_opening_it_does_not_know_and_goes_on() {
    let unknown = br#"{"to":"the moon"}"#;
    for bytes in [
        message(unknown.len() as u32, unknown),
        message(3, b"\xff\xfe\xfd"),
        message(u32::MAX, b"{"),
        vec![9, 9, 9],
    ] {
        let (far, near) = duplex(64 * 1024);
        let agent = tokio::spawn(serve(near, Arc::new(Server::new(echo))));
        let back = stranger(far, Mode::Client, bytes).await.unwrap();
        let back = String::from_utf8_lossy(&back).into_owned();
        assert!(back.contains("Update it."), "{back}");
        assert!(!agent.is_finished());
    }
}

#[tokio::test(start_paused = true)]
async fn an_agent_does_not_wait_for_ever_for_an_opening() {
    let (far, near) = duplex(64 * 1024);
    let _agent = tokio::spawn(serve(near, Arc::new(Server::new(echo))));
    let since = Instant::now();
    let back = stranger(far, Mode::Client, vec![0, 0, 0]).await.unwrap();
    // Only that the stream has arrived.
    assert_eq!(back, [0]);
    assert_eq!(since.elapsed().as_secs(), 10);
}

#[tokio::test]
async fn havn_ends_a_link_whose_other_side_opens_a_stream() {
    let (far, near) = duplex(64 * 1024);
    let link = Link::new(near);
    let _back = stranger(far, Mode::Server, vec![0, 1, 2, 3]);
    assert_eq!(
        link.closed().await.to_string(),
        "the link failed: it opened a stream, which only Havn does"
    );
}

/// Frames that look right and make no sense: whatever they do to the link,
/// neither side falls over.
#[tokio::test]
async fn nonsense_in_the_shape_of_frames_ends_the_link_at_worst() {
    let mut random = 0x2545_f491_4f6c_dd1d_u64;
    let mut next = move || {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        random
    };
    for _ in 0..500 {
        let mut bytes = Vec::new();
        for _ in 0..20 {
            let kind = (next() % 4) as u8;
            let flags = (next() % 16) as u16;
            let stream = (next() % 6) as u32;
            let length = match next() % 4 {
                0 => u32::MAX,
                _ => (next() % 64) as u32,
            };
            bytes.extend([0, kind]);
            bytes.extend(flags.to_be_bytes());
            bytes.extend(stream.to_be_bytes());
            bytes.extend(length.to_be_bytes());
            if kind == 0 {
                bytes.extend((0..length.min(64)).map(|_| next() as u8));
            }
        }
        let play = async |mut far: DuplexStream| {
            let _ = far.write_all(&bytes).await;
            let _ = far.shutdown().await;
            let _ = timeout(SOON, far.read_to_end(&mut Vec::new())).await;
        };

        let (near, far) = duplex(64 * 1024);
        let agent = tokio::spawn(serve(near, Arc::new(Server::new(echo))));
        play(far).await;
        agent.await.expect("the agent goes on");

        let (near, far) = duplex(64 * 1024);
        let link = Link::new(near);
        play(far).await;
        assert_ne!(link.closed().await, Ended::Here, "the link fell over");
    }
}

#[tokio::test]
async fn a_line_that_is_never_answered_does_not_hold_a_link_up() {
    // Nobody reads the other end: opening gives up by itself.
    tokio::time::pause();
    let (near, _far, _line) = Line::new();
    let link = Link::new(near);
    let refused = link.engine().await.err().unwrap();
    assert_eq!(refused.kind(), ErrorKind::TimedOut);
    assert_eq!(link.closed().await, Ended::Silent);
}

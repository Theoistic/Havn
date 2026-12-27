//! Loopback addresses that lead over a link.

#![allow(clippy::unwrap_used)] // test code; clippy only exempts `#[test]` functions

mod common;

use std::net::SocketAddr;
use std::time::Duration;

use common::{Server, app, echo, exchange, linked, no_app, pattern};
use havn_link::{Current, Ended, Ways};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::{advance, timeout};

const SOON: Duration = Duration::from_secs(30);

async fn says(stream: &mut TcpStream, words: &[u8]) {
    stream.write_all(words).await.unwrap();
    let mut back = vec![0; words.len()];
    timeout(SOON, stream.read_exact(&mut back))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(back, words);
}

async fn is_cut(stream: &mut TcpStream) {
    let read = timeout(SOON, stream.read_u8()).await.unwrap();
    let error = read.unwrap_err();
    assert_ne!(
        error.kind(),
        std::io::ErrorKind::UnexpectedEof,
        "it takes what it has for everything"
    );
}

async fn nobody_listens(address: SocketAddr) {
    assert!(TcpStream::connect(address).await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_way_leads_to_the_port_for_many_at_once() {
    let port = app(echo).await;
    let (link, _agent, _line) = linked(Server::new(echo));
    let current = Current::default();
    current.replace(link);
    let ways = Ways::new(current);
    let way = ways.to(port).unwrap();
    assert!(way.ip().is_loopback());
    assert_ne!(way.port(), port);
    assert_eq!(ways.to(port).unwrap(), way);

    let mut visitors = JoinSet::new();
    for number in 0..100_usize {
        visitors.spawn(async move {
            let stream = TcpStream::connect(way).await.unwrap();
            let body = pattern(number as u8, number * 10_000);
            assert!(exchange(stream, body.clone()).await.unwrap() == body);
        });
    }
    while let Some(ended) = timeout(SOON, visitors.join_next()).await.unwrap() {
        ended.unwrap();
    }
}

#[tokio::test]
async fn a_way_keeps_its_address_while_the_link_is_replaced() {
    let port = app(echo).await;
    let current = Current::default();
    let ways = Ways::new(current.clone());
    let way = ways.to(port).unwrap();
    // Not connected yet: whoever tries is told at once.
    is_cut(&mut TcpStream::connect(way).await.unwrap()).await;

    let (older, older_agent, _older_line) = linked(Server::new(echo));
    current.replace(older.clone());
    let mut visitor = TcpStream::connect(way).await.unwrap();
    says(&mut visitor, b"over the older link").await;

    let (newer, _agent, line) = linked(Server::new(echo));
    current.replace(newer.clone());
    is_cut(&mut visitor).await;
    assert_eq!(older.closed().await, Ended::Here);
    assert_eq!(older_agent.await.unwrap(), Ended::There);
    assert_eq!(ways.to(port).unwrap(), way);
    let mut visitor = TcpStream::connect(way).await.unwrap();
    says(&mut visitor, b"over the newer link").await;

    line.cut();
    is_cut(&mut visitor).await;
    assert_eq!(newer.closed().await, Ended::There);
    is_cut(&mut TcpStream::connect(way).await.unwrap()).await;
}

#[tokio::test]
async fn a_way_to_a_port_on_which_nothing_listens_resets() {
    let (link, _agent, _line) = linked(Server::new(echo));
    let current = Current::default();
    current.replace(link);
    let ways = Ways::new(current);
    let way = ways.to(no_app().await).unwrap();
    is_cut(&mut TcpStream::connect(way).await.unwrap()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_answer_arrives_over_a_way_though_the_app_did_not_want_everything() {
    let port = app(async |mut stream| {
        stream.read_exact(&mut [0; 5000]).await.unwrap();
        stream.write_all(&pattern(1, 200_000)).await.unwrap();
        stream.shutdown().await.unwrap();
        // It hangs up a moment later, as servers do, with a lot unread.
        tokio::time::sleep(Duration::from_millis(50)).await;
    })
    .await;
    let (link, _agent, _line) = linked(Server::new(echo));
    let current = Current::default();
    current.replace(link);
    let ways = Ways::new(current);
    let way = ways.to(port).unwrap();
    for _ in 0..20 {
        let visitor = TcpStream::connect(way).await.unwrap();
        let (mut from, mut to) = visitor.into_split();
        let asking = tokio::spawn(async move { while to.write_all(&[1; 1000]).await.is_ok() {} });
        // It is slow to look at the answer.
        tokio::time::sleep(Duration::from_millis(100)).await;
        let mut answer = Vec::new();
        timeout(SOON, from.read_to_end(&mut answer))
            .await
            .unwrap()
            .unwrap();
        assert!(answer == pattern(1, 200_000));
        drop(from);
        asking.abort();
    }
}

/// Lets minutes pass in no time. Not while a socket is waited for: the
/// clock would run ahead of it.
async fn pass(minutes: u64, mut each: impl FnMut()) {
    tokio::time::pause();
    for _ in 0..minutes {
        each();
        for _ in 0..60 {
            advance(Duration::from_secs(1)).await;
            // Lets the link show that it is there.
            for _ in 0..20 {
                tokio::task::yield_now().await;
            }
        }
    }
    tokio::time::resume();
}

#[tokio::test]
async fn a_way_closes_once_nobody_asks_for_it_or_uses_it() {
    let used_port = app(echo).await;
    let (link, _agent, _line) = linked(Server::new(echo));
    let current = Current::default();
    current.replace(link);
    let ways = Ways::new(current);
    let asked_for = ways.to(1).unwrap();
    let forgotten = ways.to(2).unwrap();
    let used = ways.to(used_port).unwrap();
    let mut visitor = TcpStream::connect(used).await.unwrap();
    says(&mut visitor, b"hello").await;

    pass(11, || assert_eq!(ways.to(1).unwrap(), asked_for)).await;
    nobody_listens(forgotten).await;
    TcpStream::connect(asked_for).await.unwrap();
    says(&mut visitor, b"still here").await;

    // The next one to ask gets a new way.
    TcpStream::connect(ways.to(2).unwrap()).await.unwrap();

    drop(visitor);
    // The way sees that its visitor has left.
    tokio::time::sleep(Duration::from_millis(200)).await;
    pass(11, || ()).await;
    nobody_listens(used).await;
}

#[tokio::test]
async fn visitors_that_leave_an_app_that_hangs_do_not_hold_its_way_open() {
    let (hang, mut hung) = mpsc::unbounded_channel();
    let port = app(move |stream| {
        let hang = hang.clone();
        async move { hang.send(stream).unwrap() }
    })
    .await;
    let (link, _agent, _line) = linked(Server::new(echo));
    let current = Current::default();
    current.replace(link);
    let ways = Ways::new(current);
    let way = ways.to(port).unwrap();
    let mut connections = Vec::new();
    for _ in 0..20 {
        let mut visitor = TcpStream::connect(way).await.unwrap();
        visitor.write_all(b"are you well?").await.unwrap();
        connections.push(timeout(SOON, hung.recv()).await.unwrap().unwrap());
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    pass(12, || ()).await;
    nobody_listens(way).await;
    // The other server has let go of them too.
    for mut connection in connections {
        let too_late = async { while connection.write_all(b"yes").await.is_ok() {} };
        timeout(SOON, too_late).await.unwrap();
    }
}

#[tokio::test]
async fn ways_that_are_dropped_take_nobody_and_leave_the_rest_to_the_link() {
    let port = app(echo).await;
    let (link, _agent, _line) = linked(Server::new(echo));
    let current = Current::default();
    current.replace(link.clone());
    let ways = Ways::new(current);
    let way = ways.to(port).unwrap();
    let mut visitor = TcpStream::connect(way).await.unwrap();
    says(&mut visitor, b"hello").await;
    drop(ways);
    tokio::time::sleep(Duration::from_millis(200)).await;
    nobody_listens(way).await;
    says(&mut visitor, b"still here").await;
    link.close();
    is_cut(&mut visitor).await;
}

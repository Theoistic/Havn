//! What the tests stand on: a line that can be cut or fall silent, an agent
//! at its end, and small programs for the agent to lead to.

#![allow(clippy::unwrap_used, dead_code)] // test code; each test file uses its part

use std::future::Future;
use std::io;
use std::net::Ipv4Addr;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use havn_link::{Ended, Io, Link, Targets, serve};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, DuplexStream, copy, duplex, split};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep_until};

/// How much more a line carries at once than its speed allows, because this
/// system does not wake it any more often.
const TICK: Duration = Duration::from_millis(20);

/// What stands in for the network between Havn and an agent.
pub struct Line {
    flowing: watch::Sender<bool>,
    carrying: [JoinHandle<()>; 2],
}

impl Line {
    pub fn new() -> (DuplexStream, DuplexStream, Self) {
        Self::carrying(usize::MAX, 64 * 1024)
    }

    /// One that carries so many bytes a second, and takes as many as `room`
    /// that are not on their way yet.
    pub fn carrying(speed: usize, room: usize) -> (DuplexStream, DuplexStream, Self) {
        let (havn, near) = duplex(room);
        let (agent, far) = duplex(room);
        let (flowing, flows) = watch::channel(true);
        let (from_havn, to_havn) = split(near);
        let (from_agent, to_agent) = split(far);
        let carrying = [
            tokio::spawn(carry(from_havn, to_agent, speed, flows.clone())),
            tokio::spawn(carry(from_agent, to_havn, speed, flows)),
        ];
        (havn, agent, Self { flowing, carrying })
    }

    /// Both ends see that the connection is gone.
    pub fn cut(&self) {
        for way in &self.carrying {
            way.abort();
        }
    }

    /// Nothing arrives any more, and neither end is told.
    pub fn fall_silent(&self) {
        self.flowing.send_replace(false);
    }

    /// Ends the silence: what was sent in the meantime arrives.
    pub fn flow_again(&self) {
        self.flowing.send_replace(true);
    }
}

async fn carry(
    mut from: impl tokio::io::AsyncRead + Unpin,
    mut to: impl tokio::io::AsyncWrite + Unpin,
    speed: usize,
    mut flowing: watch::Receiver<bool>,
) {
    let mut buffer = vec![0; 64 * 1024];
    let mut arrives = Instant::now();
    while let Ok(read @ 1..) = from.read(&mut buffer).await {
        if speed < usize::MAX {
            arrives = arrives.max(Instant::now() - TICK)
                + Duration::from_secs_f64(read as f64 / speed as f64);
            sleep_until(arrives).await;
        }
        if flowing.wait_for(|flowing| *flowing).await.is_err()
            || to.write_all(&buffer[..read]).await.is_err()
        {
            return;
        }
    }
    let _ = to.shutdown().await;
}

type Task = Pin<Box<dyn Future<Output = ()> + Send>>;

/// An agent's server: what stands in for its engine, and what it says about
/// itself.
pub struct Server {
    engine: Box<dyn Fn(DuplexStream) -> Task + Send + Sync>,
    host: io::Result<Vec<u8>>,
}

impl Server {
    /// `engine` is run for each connection to the engine.
    pub fn new<F: Future<Output = ()> + Send + 'static>(
        engine: impl Fn(DuplexStream) -> F + Send + Sync + 'static,
    ) -> Self {
        Self {
            engine: Box::new(move |stream| Box::pin(engine(stream))),
            host: Ok(b"a server".to_vec()),
        }
    }

    pub fn saying(mut self, host: io::Result<Vec<u8>>) -> Self {
        self.host = host;
        self
    }
}

#[async_trait]
impl Targets for Server {
    async fn engine(&self) -> io::Result<Box<dyn Io>> {
        let (near, far) = duplex(64 * 1024);
        tokio::spawn((self.engine)(far));
        Ok(Box::new(near))
    }

    async fn host(&self) -> io::Result<Vec<u8>> {
        match &self.host {
            Ok(said) => Ok(said.clone()),
            Err(error) => Err(io::Error::new(error.kind(), error.to_string())),
        }
    }
}

/// Sends back what it is sent, and ends when that has ended.
pub async fn echo(stream: impl Io) {
    let (mut from, mut to) = split(stream);
    if copy(&mut from, &mut to).await.is_ok() {
        let _ = to.shutdown().await;
    }
}

/// A link to an agent that leads to `server`.
pub fn linked(server: impl Targets) -> (Link, JoinHandle<Ended>, Line) {
    let (havn, agent, line) = Line::new();
    let agent = tokio::spawn(serve(agent, Arc::new(server)));
    (Link::new(havn), agent, line)
}

/// A program that listens on a port of this machine, for as long as the
/// test runs. `each` is run for every connection.
pub async fn app<F: Future<Output = ()> + Send + 'static>(
    each: impl Fn(TcpStream) -> F + Send + 'static,
) -> u16 {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(each(stream));
        }
    });
    port
}

/// A port on which nothing listens.
pub async fn no_app() -> u16 {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    listener.local_addr().unwrap().port()
}

/// `length` bytes that differ from place to place and by `seed`.
pub fn pattern(seed: u8, length: usize) -> Vec<u8> {
    (0..length)
        .map(|at| (at / 251) as u8 ^ (at % 251) as u8 ^ seed)
        .collect()
}

/// Sends one body while it receives another, and gives what it received.
pub async fn exchange(stream: impl Io, body: Vec<u8>) -> io::Result<Vec<u8>> {
    let (mut from, mut to) = split(stream);
    let mut received = Vec::new();
    let send = async {
        to.write_all(&body).await?;
        to.shutdown().await
    };
    tokio::try_join!(send, from.read_to_end(&mut received))?;
    Ok(received)
}

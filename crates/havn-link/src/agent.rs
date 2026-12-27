//! The agent's side of a link.

use std::io;
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio::io::AsyncWriteExt as _;
use tokio::net::TcpStream;
use tokio::task::JoinSet;
use tokio::time::Instant;

use crate::carry::{Local, carry, carry_app};
use crate::mux::{ANSWERED, Ended, Mux};
use crate::opening::{Answer, OPENING, Opening, REACHING, receive, send};
use crate::{Io, Stream, pulse, within};

/// How long the agent waits before it dials again: this long at first, then
/// twice as long each time, up to the longest.
const FIRST_WAIT: Duration = Duration::from_secs(1);
const LONGEST_WAIT: Duration = Duration::from_secs(30);
/// How long one attempt may take.
const DIALLING: Duration = Duration::from_secs(30);

/// The places on the agent's server that a stream can go to, besides the
/// ports on its loopback address.
#[async_trait]
pub trait Targets: Send + Sync + 'static {
    /// A new connection to the container engine's API.
    async fn engine(&self) -> io::Result<Box<dyn Io>>;

    /// What this server says about itself, in a form that this crate need
    /// not know.
    async fn host(&self) -> io::Result<Vec<u8>>;
}

/// Opens what Havn asks for until the link ends.
pub async fn serve(connection: impl Io, targets: Arc<dyn Targets>) -> Ended {
    let mut mux = Mux::answering(connection);
    let link = mux.fate();
    let mut answers = JoinSet::new();
    let why = loop {
        tokio::select! {
            accepted = mux.accept() => match accepted {
                // One too many is let go of. To yamux it would be a reason
                // to end the link.
                Ok(stream) if answers.len() < ANSWERED => {
                    let stream = Stream::new(stream, link.clone(), None);
                    answers.spawn(answer(stream, targets.clone()));
                }
                Ok(_) => tracing::debug!("Havn has more streams open than this server answers"),
                Err(why) => break why,
            },
            Some(_) = answers.join_next() => {}
        }
    };
    // Every stream fails with the link. Each task sees that by itself and
    // resets the connection it had here.
    answers.detach_all();
    why
}

/// Links this server to Havn for ever: dials again whenever the link has
/// ended or could not be made.
pub async fn stay_linked<C: Io, D: Future<Output = io::Result<C>>>(
    dial: impl Fn() -> D,
    targets: Arc<dyn Targets>,
) {
    let mut wait = FIRST_WAIT;
    loop {
        match within(DIALLING, dial()).await {
            Ok(connection) => {
                tracing::info!("linked to Havn");
                let since = Instant::now();
                let ended = serve(connection, targets.clone()).await;
                tracing::warn!("no longer linked to Havn: {ended}");
                // One that ends at once is no better than none: only a link
                // that held is a reason to be quick again.
                if since.elapsed() >= LONGEST_WAIT {
                    wait = FIRST_WAIT;
                }
            }
            Err(error) => tracing::warn!("cannot reach Havn: {error}"),
        }
        tokio::time::sleep(wait).await;
        wait = (wait * 2).min(LONGEST_WAIT);
    }
}

/// Takes one stream where it goes.
async fn answer(mut stream: Stream, targets: Arc<dyn Targets>) -> io::Result<()> {
    stream.acknowledge().await?;
    let opening = match within(OPENING, receive(&mut stream)).await {
        Ok(opening) => opening,
        Err(error) if error.kind() == io::ErrorKind::InvalidData => {
            let why = "The agent of this server does not know what Havn asked for. Update it.";
            return send(&mut stream, &Answer::Refused(why.to_owned())).await;
        }
        Err(error) => return Err(error),
    };
    match opening {
        Opening::Pulse => {
            send(&mut stream, &Answer::Opened).await?;
            pulse::beat(stream).await;
            Ok(())
        }
        Opening::Engine => {
            let mut engine = reach(&mut stream, targets.engine()).await?;
            carry(stream, &mut engine, Local::Engine).await
        }
        Opening::Port { port } => {
            let app = TcpStream::connect((Ipv4Addr::LOCALHOST, port));
            let app = reach(&mut stream, app).await?;
            carry_app(stream, app).await
        }
        Opening::Host => {
            let said = reach(&mut stream, targets.host()).await?;
            stream.write_all(&said).await?;
            stream.shutdown().await
        }
    }
}

/// Reaches a place, and tells Havn whether that worked.
async fn reach<T>(
    stream: &mut Stream,
    place: impl Future<Output = io::Result<T>>,
) -> io::Result<T> {
    let reached = within(REACHING, place).await;
    let answer = match &reached {
        Ok(_) => Answer::Opened,
        Err(why) => Answer::refused(why),
    };
    send(stream, &answer).await?;
    reached
}

//! Havn's side of a link.

use std::io;
use std::sync::{Arc, Mutex, PoisonError};

use tokio::io::AsyncReadExt as _;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::mux::{Ask, Ended, Fate, Mux};
use crate::opening::{Answer, OPENING, Opening, receive, send};
use crate::places::{Place, Places};
use crate::{Io, Stream, pulse, within};

/// The most a server may say about itself: twice what a report is that lists
/// as much as Havn keeps.
const LONGEST_HOST_ANSWER: u64 = 1024 * 1024;

/// A link to one other server. It is closed when the last clone is dropped;
/// a stream does not keep it.
#[derive(Clone)]
pub struct Link(Arc<Inner>);

struct Inner {
    opener: Opener,
    places: Places,
    closing: CancellationToken,
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.closing.cancel();
    }
}

impl Link {
    /// Takes over a connection an agent has made. Must be called within a
    /// tokio runtime, which carries the link from then on.
    pub fn new(connection: impl Io) -> Self {
        let (asks, asked) = mpsc::channel(64);
        let closing = CancellationToken::new();
        let mux = Mux::opening(connection, asked);
        let opener = Opener {
            asks,
            link: mux.fate(),
        };
        tokio::spawn(run(mux, closing.clone()));
        tokio::spawn(show(opener.clone()));
        Self(Arc::new(Inner {
            opener,
            places: Places::default(),
            closing,
        }))
    }

    /// A new connection to the API of that server's container engine.
    pub async fn engine(&self) -> io::Result<Stream> {
        let place = self.0.places.own()?;
        self.0.opener.open(Opening::Engine, Some(place)).await
    }

    /// A new connection to a port on that server's loopback address.
    pub async fn port(&self, port: u16) -> io::Result<Stream> {
        let place = self.0.places.to_port(port)?;
        self.0
            .opener
            .open(Opening::Port { port }, Some(place))
            .await
    }

    /// What that server says about itself now, as its agent was told to.
    pub async fn host(&self) -> io::Result<Vec<u8>> {
        let place = self.0.places.own()?;
        let stream = self.0.opener.open(Opening::Host, Some(place)).await?;
        let mut said = Vec::new();
        within(OPENING, async {
            stream
                .take(LONGEST_HOST_ANSWER + 1)
                .read_to_end(&mut said)
                .await
        })
        .await?;
        if said.len() as u64 > LONGEST_HOST_ANSWER {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the server said more about itself than Havn reads",
            ));
        }
        Ok(said)
    }

    /// Ends the link and every stream on it at once.
    pub fn close(&self) {
        self.0.closing.cancel();
    }

    /// Waits until the link has ended, and says why.
    pub async fn closed(&self) -> Ended {
        self.0.opener.link.clone().ended().await
    }
}

/// Carries a link until it ends.
async fn run<S: Io>(mut mux: Mux<S>, closing: CancellationToken) {
    let why = tokio::select! {
        biased;
        () = closing.cancelled() => Ended::Here,
        accepted = mux.accept() => match accepted {
            Ok(_) => Ended::Failed("it opened a stream, which only Havn does".to_owned()),
            Err(why) => why,
        },
    };
    mux.end(why);
}

/// Shows the agent that Havn is there, until the link has ended.
async fn show(opener: Opener) {
    let mut link = opener.link.clone();
    let showing = async {
        loop {
            // On a line that is slow to begin this can take longer than a
            // stream may take to open.
            if let Ok(stream) = opener.open(Opening::Pulse, None).await {
                pulse::beat(stream).await;
            }
            tokio::time::sleep(pulse::EVERY).await;
        }
    };
    tokio::select! {
        _ = link.ended() => {}
        () = showing => {}
    }
}

/// Opens streams on a link, without keeping it.
#[derive(Clone)]
struct Opener {
    asks: mpsc::Sender<Ask>,
    link: Fate,
}

impl Opener {
    async fn open(&self, to: Opening, place: Option<Place>) -> io::Result<Stream> {
        let opening = async {
            let (ask, opened) = oneshot::channel();
            let yamux = match self.asks.send(ask).await {
                Ok(()) => opened.await.ok(),
                Err(_) => None,
            };
            let Some(yamux) = yamux else {
                let why = self.link.clone().ended().await.to_string();
                return Err(io::Error::new(io::ErrorKind::NotConnected, why));
            };
            let mut stream = Stream::new(yamux, self.link.clone(), place);
            send(&mut stream, &to).await?;
            match receive(&mut stream).await? {
                Answer::Opened => Ok(stream),
                Answer::Refused(why) => Err(io::Error::new(io::ErrorKind::ConnectionRefused, why)),
            }
        };
        within(OPENING, opening).await
    }
}

/// The link of one server, whichever is the newest.
#[derive(Clone, Default)]
pub struct Current(Arc<Mutex<Option<Link>>>);

impl Current {
    /// Uses `link` from now on. The one before it is closed: its agent has
    /// dialled again, so it is dead or about to be.
    pub fn replace(&self, link: Link) {
        let before = self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .replace(link);
        if let Some(before) = before {
            before.close();
        }
    }

    /// The newest link, which may have ended: it says so when it is used.
    pub fn link(&self) -> io::Result<Link> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotConnected,
                    "that server has not connected to Havn yet",
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use crate::testing::linked;

    #[tokio::test]
    async fn an_app_with_too_many_connections_can_still_be_stopped() {
        let (link, _connections) = linked();
        let app: Vec<_> = std::iter::from_fn(|| link.0.places.to_port(1).ok()).collect();
        assert!(app.len() > 1000);
        assert!(link.port(1).await.is_err());
        link.engine().await.expect("Havn reaches the engine");
        link.host().await.expect("Havn hears about the server");
        let other = link.port(0).await.err().expect("no app is there");
        assert_eq!(other.kind(), std::io::ErrorKind::ConnectionRefused);
    }
}

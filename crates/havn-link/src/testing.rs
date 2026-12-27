//! For the tests inside this crate: both ends of a stream, and a link to an
//! agent whose engine is the test itself.

use std::io;
use std::sync::Arc;

use async_trait::async_trait;
use tokio::io::{DuplexStream, duplex};
use tokio::sync::{mpsc, oneshot};

use crate::mux::Mux;
use crate::{Io, Link, Stream, Targets, serve};

/// The two ends of one stream.
pub(crate) async fn stream() -> (Stream, Stream) {
    let (near, far) = duplex(64 * 1024);
    let (asks, asked) = mpsc::channel(1);
    let mut opening = Mux::opening(near, asked);
    let mut answering = Mux::answering(far);
    let (near_link, far_link) = (opening.fate(), answering.fate());
    tokio::spawn(async move { opening.accept().await.map(drop) });

    let (ask, opened) = oneshot::channel();
    asks.send(ask).await.expect("it is asked");
    let mut near = Stream::new(opened.await.expect("it opens"), near_link, None);
    near.acknowledge().await.expect("it is said");
    let far = answering.accept().await.expect("it arrives");
    tokio::spawn(async move { answering.accept().await.map(drop) });
    (near, Stream::new(far, far_link, None))
}

struct Engine(mpsc::UnboundedSender<DuplexStream>);

#[async_trait]
impl Targets for Engine {
    async fn engine(&self) -> io::Result<Box<dyn Io>> {
        let (near, far) = duplex(1024);
        self.0.send(far).map_err(io::Error::other)?;
        Ok(Box::new(near))
    }

    async fn host(&self) -> io::Result<Vec<u8>> {
        Ok(b"a server".to_vec())
    }
}

/// The link, and the engine's end of each connection to it.
pub(crate) fn linked() -> (Link, mpsc::UnboundedReceiver<DuplexStream>) {
    let (havn, agent) = duplex(64 * 1024);
    let (engine, connections) = mpsc::unbounded_channel();
    tokio::spawn(serve(agent, Arc::new(Engine(engine))));
    (Link::new(havn), connections)
}

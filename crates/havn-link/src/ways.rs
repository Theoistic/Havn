//! Loopback addresses of this machine that lead to ports of another server.

use std::collections::HashMap;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::carry::{carry_visitor, reset};
use crate::link::Current;

/// How long a way stays that nobody asks for or uses.
const KEPT: Duration = Duration::from_secs(10 * 60);
/// The most ways there are to one server at a time. It runs far fewer web
/// containers, and each way takes one of this machine's ports.
const MOST: usize = 1024;
/// How long to wait when the system has no room for another connection.
const NO_ROOM: Duration = Duration::from_millis(100);

/// The ways to the ports of one server. Each is a listener on a loopback
/// address, whose connections are carried over the server's current link: it
/// keeps its address while that link is replaced. When this is dropped, no
/// way takes a connection any more; those under way last as long as the link.
///
/// A connection may be idle for as long as it likes. One that waits for an
/// app, because it has said everything or the app takes no more, is given up
/// when nothing has moved for a minute.
pub struct Ways {
    link: Current,
    open: Open,
    closing: CancellationToken,
}

/// The ways there are, by the port they lead to.
type Open = Arc<Mutex<HashMap<u16, Way>>>;

struct Way {
    address: SocketAddr,
    asked: Instant,
}

fn lock(open: &Open) -> MutexGuard<'_, HashMap<u16, Way>> {
    open.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Ways {
    pub fn new(link: Current) -> Self {
        Self {
            link,
            open: Open::default(),
            closing: CancellationToken::new(),
        }
    }

    /// The address on this machine that leads to `port` on the loopback
    /// address of that server. Ask each time it is needed rather than keep
    /// it: a way that was neither asked for nor used for ten minutes is
    /// closed, and the next one has another address. Must be called within a
    /// tokio runtime.
    ///
    /// While the server cannot be reached, connections to the address are
    /// reset.
    pub fn to(&self, port: u16) -> io::Result<SocketAddr> {
        let mut open = lock(&self.open);
        if let Some(way) = open.get_mut(&port) {
            way.asked = Instant::now();
            return Ok(way.address);
        }
        if open.len() >= MOST {
            return Err(io::Error::other(format!(
                "there are {MOST} ways to that server already"
            )));
        }
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let listener = TcpListener::from_std(listener)?;
        let address = listener.local_addr()?;
        tokio::spawn(keep(
            listener,
            port,
            self.link.clone(),
            self.open.clone(),
            self.closing.clone(),
        ));
        let asked = Instant::now();
        open.insert(port, Way { address, asked });
        Ok(address)
    }
}

impl Drop for Ways {
    fn drop(&mut self) {
        self.closing.cancel();
    }
}

/// Carries the connections of one way until nobody needs it any more.
async fn keep(
    listener: TcpListener,
    port: u16,
    link: Current,
    open: Open,
    closing: CancellationToken,
) {
    let mut carried = JoinSet::new();
    let mut used = Instant::now();
    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((visitor, _)) => {
                    carried.spawn(carry_over(link.clone(), port, visitor));
                }
                Err(error) => {
                    tracing::warn!(port, "cannot take a connection for another server: {error}");
                    tokio::time::sleep(NO_ROOM).await;
                }
            },
            Some(_) = carried.join_next() => used = Instant::now(),
            () = closing.cancelled() => {
                carried.detach_all();
                return;
            }
            () = tokio::time::sleep_until(used + KEPT), if carried.is_empty() => {
                // Under the lock, so that nobody is given the address of a
                // way that is about to close.
                let mut open = lock(&open);
                let Some(way) = open.get(&port) else { return };
                if way.asked.elapsed() >= KEPT {
                    open.remove(&port);
                    return;
                }
                used = way.asked;
            }
        }
    }
}

async fn carry_over(link: Current, port: u16, visitor: TcpStream) {
    let opened = match link.link() {
        Ok(link) => link.port(port).await,
        Err(error) => Err(error),
    };
    let carried = match opened {
        Ok(stream) => carry_visitor(stream, visitor).await,
        Err(error) => {
            reset(&visitor);
            Err(error)
        }
    };
    if let Err(error) = carried {
        tracing::debug!(port, "a connection to another server ended: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_server_gets_only_so_many_ways() -> io::Result<()> {
        let ways = Ways::new(Current::default());
        let first = ways.to(1)?;
        for port in 2..=u16::try_from(MOST).unwrap_or(u16::MAX) {
            ways.to(port)?;
        }
        let refused = ways.to(5_000).map_err(|error| error.to_string());
        let why = "there are 1024 ways to that server already".to_owned();
        assert_eq!(refused, Err(why));
        assert_eq!(ways.to(1)?, first, "those there are stay");
        Ok(())
    }
}

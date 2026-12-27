//! The link between Havn and the agent of another server.
//!
//! The agent dials out to Havn, so its server needs no open port. Over that
//! one connection, whatever it is ([`Io`]), run as many streams as Havn
//! asks for, each to one place on the other server: its container engine, a
//! port on its loopback address, or what it says about itself.
//!
//! - The agent's side: [`serve`], with the [`Targets`] it opens, and
//!   [`stay_linked`], which dials again whenever the link has ended.
//! - Havn's side: a [`Link`] opens the streams. [`Current`] is the newest
//!   link of one server, and [`Ways`] are loopback addresses of this machine
//!   that lead to ports of that server over it.
//!
//! Only Havn opens streams. A stream begins with one message that says where
//! it goes and one that says whether it got there (`opening`); after that it
//! carries bytes, each way until that way is ended.
//!
//! Both sides send something every few seconds (`pulse`). A side that hears
//! nothing at all for [`SILENCE`] takes the link for dead, and every stream
//! on it fails at once.
//!
//! The streams share one connection, so none may take it for itself: how many
//! there are, and for whom, is bounded (`places`), and so is how much of one
//! is on its way (`mux`). What the connection has taken and not yet sent
//! still goes before anything new. Whoever makes it should keep that little,
//! on Linux with `TCP_NOTSENT_LOWAT`, at both ends.
//!
//! The streams are carried by yamux. This crate knows no container engine and
//! no HTTP: who may connect, and how, is decided before it is handed a
//! connection.

mod agent;
mod carry;
mod link;
mod mux;
mod opening;
mod places;
mod pulse;
mod stream;
#[cfg(test)]
mod testing;
mod ways;
mod wire;

use std::io;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite};

pub use agent::{Targets, serve, stay_linked};
pub use link::{Current, Link};
pub use mux::{Ended, SILENCE};
pub use stream::Stream;
pub use ways::Ways;

/// A connection, of any kind.
pub trait Io: AsyncRead + AsyncWrite + Send + Unpin + 'static {}

impl<T: AsyncRead + AsyncWrite + Send + Unpin + 'static> Io for T {}

/// Gives up on what takes longer than `limit`.
async fn within<T>(limit: Duration, what: impl Future<Output = io::Result<T>>) -> io::Result<T> {
    tokio::time::timeout(limit, what).await.unwrap_or_else(|_| {
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!("there was no answer within {} seconds", limit.as_secs()),
        ))
    })
}

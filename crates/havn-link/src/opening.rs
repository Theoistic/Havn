//! How a stream begins: Havn says where it goes, the agent says whether it
//! got there. Each says it in one JSON message with its length before it.

use std::io;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use crate::Stream;

/// How long Havn waits for a stream to get where it goes, and the agent for
/// the word where that is.
pub(crate) const OPENING: Duration = Duration::from_secs(10);
/// How long the agent tries to reach the place. Shorter, so that Havn hears
/// why it did not.
pub(crate) const REACHING: Duration = Duration::from_secs(8);

/// The longest message.
const LONGEST: usize = 4 * 1024;
/// The longest reason, which fits into a message however it is escaped.
const LONGEST_REASON: usize = 500;

/// Where a stream goes.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "to", rename_all = "snake_case")]
pub(crate) enum Opening {
    /// Nowhere: both sides show on it that they are there.
    Pulse,
    /// The API of the container engine.
    Engine,
    /// A port on the loopback address.
    Port { port: u16 },
    /// What the server says about itself, all of it at once.
    Host,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Answer {
    Opened,
    Refused(String),
}

impl Answer {
    pub fn refused(why: &io::Error) -> Self {
        Self::Refused(why.to_string().chars().take(LONGEST_REASON).collect())
    }
}

pub(crate) async fn send(stream: &mut Stream, message: &impl Serialize) -> io::Result<()> {
    let body = serde_json::to_vec(message)?;
    let mut bytes = u32::try_from(body.len())
        .map_err(io::Error::other)?
        .to_be_bytes()
        .to_vec();
    bytes.extend(body);
    stream.write_all(&bytes).await?;
    stream.flush().await
}

/// Fails with `InvalidData` when what came is no such message.
pub(crate) async fn receive<T: DeserializeOwned>(stream: &mut Stream) -> io::Result<T> {
    let length = stream.read_u32().await?;
    let length = usize::try_from(length).unwrap_or(usize::MAX);
    if length > LONGEST {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the other side sent too long a message",
        ));
    }
    let mut body = vec![0; length];
    stream.read_exact(&mut body).await?;
    serde_json::from_slice(&body).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

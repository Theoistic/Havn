use std::collections::BTreeMap;
use std::fmt;

use async_trait::async_trait;
use futures_core::stream::BoxStream;

use crate::Result;

/// A command to run inside a running container.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExecSpec {
    pub command: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub working_dir: Option<String>,
    /// Allocate a terminal of this size, as the browser terminal does.
    pub tty: Option<TtySize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TtySize {
    pub cols: u16,
    pub rows: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExecEvent {
    Stdout(Vec<u8>),
    Stderr(Vec<u8>),
    /// Always the last event of a session.
    Exited {
        code: i64,
    },
}

/// The writing half of an exec session.
#[async_trait]
pub trait ExecInput: Send {
    async fn write(&mut self, data: &[u8]) -> Result<()>;
    async fn resize(&mut self, size: TtySize) -> Result<()>;
}

/// A running command. Dropping the session ends it.
pub struct ExecSession {
    pub output: BoxStream<'static, Result<ExecEvent>>,
    pub input: Box<dyn ExecInput>,
}

impl fmt::Debug for ExecSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExecSession").finish_non_exhaustive()
    }
}

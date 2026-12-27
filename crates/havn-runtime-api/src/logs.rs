use futures_core::stream::BoxStream;
use havn_types::Timestamp;

use crate::Result;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LogOpts {
    /// Keep the stream open and deliver new lines as they are written.
    pub follow: bool,
    /// Start with at most this many of the newest lines. `None` means all.
    pub tail: Option<u32>,
    pub since: Option<Timestamp>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogSource {
    Stdout,
    Stderr,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogLine {
    /// `None` when the engine did not record a time for the line.
    pub at: Option<Timestamp>,
    pub source: LogSource,
    pub line: String,
}

pub type LogStream = BoxStream<'static, Result<LogLine>>;

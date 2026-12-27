use std::time::Duration;

use futures_core::stream::BoxStream;
use havn_types::{ByteSize, ContainerId, Timestamp};

use crate::Result;

/// One reading of a container's resource counters.
///
/// Fields named `*_total` are cumulative since the container started, as
/// engines report them. The agent turns consecutive samples into rates.
#[derive(Clone, Debug, PartialEq)]
pub struct StatsSample {
    pub container: ContainerId,
    pub at: Timestamp,
    /// CPU time consumed, summed over all cores.
    pub cpu_usage_total: Duration,
    /// Time the container wanted CPU but was held back by its quota.
    pub cpu_throttled_total: Duration,
    pub memory_rss: ByteSize,
    pub memory_cache: ByteSize,
    pub memory_limit: Option<ByteSize>,
    pub network_rx_total: u64,
    pub network_tx_total: u64,
    pub disk_read_total: u64,
    pub disk_write_total: u64,
    pub pids: u32,
}

pub type StatsStream = BoxStream<'static, Result<StatsSample>>;

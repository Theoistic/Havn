use std::time::Duration;

use havn_types::{AppName, ByteSize, MilliCpu, ProcessName};

/// Everything the rules know about one app process.
#[derive(Clone, Debug, PartialEq)]
pub struct ProcessProfile {
    pub app: AppName,
    pub process: ProcessName,
    /// Stateful processes, such as databases, are never changed automatically.
    pub stateful: bool,
    pub replicas: u32,
    pub min_replicas: u32,
    pub max_replicas: u32,
    pub cpu_limit: Option<MilliCpu>,
    pub memory_limit: Option<ByteSize>,
    pub usage: Usage,
}

/// Measured behaviour. A window is `None` when nothing was recorded for it.
/// Each window says how much history it covers; the rules decide whether
/// that is enough.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Usage {
    /// CPU over the scale-out window.
    pub cpu_short: Option<CpuWindow>,
    /// CPU over the scale-in window.
    pub cpu_long: Option<CpuWindow>,
    /// Memory over the right-sizing window.
    pub memory: Option<MemoryWindow>,
    /// `None` until request metrics from the proxy exist.
    pub request_rate_flat: Option<bool>,
    /// Out-of-memory kills within the right-sizing window.
    pub oom_kills: u32,
    /// Restarts within the restart-loop window, of the container that had
    /// the most.
    pub recent_restarts: u32,
    pub last_exit_code: Option<i64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CpuWindow {
    pub history: Duration,
    /// The 95th percentile of CPU use, in cores, of each replica.
    pub p95_cores_per_replica: Vec<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MemoryWindow {
    pub history: Duration,
    /// The highest resident memory of any replica.
    pub peak: ByteSize,
    /// The 99th percentile of resident memory across replicas.
    pub p99: ByteSize,
}

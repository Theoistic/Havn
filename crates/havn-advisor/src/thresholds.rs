use std::time::Duration;

const MINUTE: u64 = 60;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;

/// When each rule fires. Every one of them can be changed.
#[derive(Clone, Debug, PartialEq)]
pub struct Thresholds {
    /// A window counts as observed when at least this share of it has data.
    pub min_coverage: f64,

    pub scale_out_window: Duration,
    /// Scale out when p95 CPU exceeds this share of the limit.
    pub scale_out_cpu: f64,

    pub scale_in_window: Duration,
    /// Scale in when p95 CPU stays under this share of the limit.
    pub scale_in_cpu: f64,

    pub memory_window: Duration,
    /// Shrink the memory limit when peak use stays under this share of it.
    pub memory_low_water: f64,
    /// Room left above the 99th percentile when a new limit is proposed.
    pub memory_headroom: f64,

    /// Lower the CPU limit when every replica's p95 stays under this share
    /// of it over the scale-in window.
    pub cpu_low_water: f64,
    /// Limits below this many cores are left alone: there is little to win.
    pub cpu_least_limit: f64,

    pub restart_window: Duration,
    /// Restarts within the window that count as a loop.
    pub restart_count: u32,
}

impl Default for Thresholds {
    fn default() -> Self {
        Self {
            min_coverage: 0.9,
            scale_out_window: Duration::from_secs(15 * MINUTE),
            scale_out_cpu: 0.75,
            scale_in_window: Duration::from_secs(6 * HOUR),
            scale_in_cpu: 0.25,
            memory_window: Duration::from_secs(30 * DAY),
            memory_low_water: 0.40,
            memory_headroom: 0.25,
            cpu_low_water: 0.30,
            cpu_least_limit: 0.5,
            restart_window: Duration::from_secs(10 * MINUTE),
            restart_count: 3,
        }
    }
}

impl Thresholds {
    /// True when `history` covers enough of `window` to draw a conclusion.
    pub(crate) fn observed(&self, history: Duration, window: Duration) -> bool {
        history.as_secs_f64() >= window.as_secs_f64() * self.min_coverage
    }
}

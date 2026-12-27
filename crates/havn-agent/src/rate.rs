use std::collections::HashMap;

use havn_runtime_api::StatsSample;
use havn_types::{ByteSize, ContainerId};

/// What one container uses.
#[derive(Clone, Debug, PartialEq)]
pub struct Sample {
    pub container: ContainerId,
    /// Cores in use, over the time since the sample before. `None` if there
    /// is none to compare with.
    pub cores: Option<f64>,
    pub memory: ByteSize,
}

/// Turns an engine's samples into the two figures Havn keeps: cores in use
/// and memory in use.
///
/// The engine counts CPU time since the container started, so cores need
/// two samples.
#[derive(Default)]
pub struct RateTracker {
    previous: HashMap<ContainerId, StatsSample>,
}

impl RateTracker {
    pub fn observe(&mut self, stats: StatsSample) -> Sample {
        let container = stats.container.clone();
        let memory = stats.memory_rss;
        let used = stats.cpu_usage_total;
        let at = stats.at;
        let cores = self
            .previous
            .insert(container.clone(), stats)
            .and_then(|before| {
                let seconds = at.duration_since(before.at).as_secs_f64();
                // A counter that went down means the container restarted.
                // `saturating_sub` turns that one interval into a zero.
                let cpu = used.saturating_sub(before.cpu_usage_total);
                (seconds > 0.0).then_some(cpu.as_secs_f64() / seconds)
            });
        Sample {
            container,
            cores,
            memory,
        }
    }

    /// Forgets containers that are no longer running.
    pub fn retain(&mut self, running: &[ContainerId]) {
        self.previous.retain(|id, _| running.contains(id));
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use havn_types::Timestamp;

    use super::*;

    fn sample(second: i64, cpu_seconds: f64) -> StatsSample {
        StatsSample {
            container: ContainerId::new("c1"),
            at: Timestamp::from_millis(second * 1000),
            cpu_usage_total: Duration::from_secs_f64(cpu_seconds),
            cpu_throttled_total: Duration::ZERO,
            memory_rss: ByteSize::mib(100),
            memory_cache: ByteSize::mib(10),
            memory_limit: None,
            network_rx_total: 0,
            network_tx_total: 0,
            disk_read_total: 0,
            disk_write_total: 0,
            pids: 7,
        }
    }

    #[test]
    fn the_first_sample_yields_memory_only() {
        assert_eq!(
            RateTracker::default().observe(sample(0, 5.0)),
            Sample {
                container: ContainerId::new("c1"),
                cores: None,
                memory: ByteSize::mib(100),
            }
        );
    }

    #[test]
    fn cores_are_cpu_time_per_second() {
        let mut rates = RateTracker::default();
        rates.observe(sample(0, 5.0));
        // Two seconds later: one CPU-second more.
        assert_eq!(rates.observe(sample(2, 6.0)).cores, Some(0.5));
        // The same moment again says nothing about cores.
        assert_eq!(rates.observe(sample(2, 6.0)).cores, None);
    }

    #[test]
    fn a_counter_reset_reads_as_zero_not_as_a_spike() {
        let mut rates = RateTracker::default();
        rates.observe(sample(0, 50.0));
        assert_eq!(rates.observe(sample(1, 0.1)).cores, Some(0.0));
    }

    #[test]
    fn a_forgotten_container_starts_over() {
        let mut rates = RateTracker::default();
        rates.observe(sample(0, 5.0));
        rates.retain(&[]);
        assert_eq!(rates.observe(sample(1, 6.0)).cores, None);
    }
}

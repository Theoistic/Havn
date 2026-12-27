//! Made-up but plausible load, so charts and the advisor have something to show.
//!
//! Each container gets a load shape derived from its name, so the same name
//! always behaves the same way.

use std::f64::consts::TAU;
use std::time::{Duration, Instant};

use havn_runtime_api::StatsSample;
use havn_types::{ByteSize, ContainerId, Timestamp};

const MIB: f64 = 1024.0 * 1024.0;

pub(crate) struct SyntheticLoad {
    shape: Shape,
    born: Instant,
    last_sample: Instant,
    cpu_usage_total: Duration,
    network_rx_total: f64,
    network_tx_total: f64,
    disk_read_total: f64,
    disk_write_total: f64,
}

/// CPU and memory follow a sine wave between a base and a peak.
struct Shape {
    cpu_base_cores: f64,
    cpu_swing_cores: f64,
    period_secs: f64,
    memory_base: f64,
    memory_swing: f64,
    pids: u32,
}

impl SyntheticLoad {
    pub(crate) fn new(name: &str, now: Instant) -> Self {
        let seed = stable_hash(name.as_bytes());
        // Four independent values in 0..=1 from the four 16-bit parts of the seed.
        let part = |index: u32| f64::from(((seed >> (index * 16)) & 0xFFFF) as u16) / 65535.0;
        Self {
            shape: Shape {
                cpu_base_cores: 0.05 + 0.25 * part(0),
                cpu_swing_cores: 0.10 + 0.70 * part(1),
                period_secs: 60.0 + 240.0 * part(2),
                memory_base: (48.0 + 160.0 * part(3)) * MIB,
                memory_swing: 32.0 * MIB * part(0),
                pids: 4 + (seed % 20) as u32,
            },
            born: now,
            last_sample: now,
            cpu_usage_total: Duration::ZERO,
            network_rx_total: 0.0,
            network_tx_total: 0.0,
            disk_read_total: 0.0,
            disk_write_total: 0.0,
        }
    }

    /// Call when the container starts, so time spent stopped adds no load.
    pub(crate) fn resume(&mut self, now: Instant) {
        self.last_sample = now;
    }

    pub(crate) fn sample(
        &mut self,
        now: Instant,
        at: Timestamp,
        container: &ContainerId,
        memory_limit: Option<ByteSize>,
    ) -> StatsSample {
        let elapsed = now.saturating_duration_since(self.last_sample);
        self.last_sample = now;

        let age = now.saturating_duration_since(self.born).as_secs_f64();
        // 0..=1, one full cycle per period.
        let wave = 0.5 + 0.5 * (age / self.shape.period_secs * TAU).sin();

        let cores = self.shape.cpu_base_cores + self.shape.cpu_swing_cores * wave;
        self.cpu_usage_total += elapsed.mul_f64(cores);

        let seconds = elapsed.as_secs_f64();
        self.network_rx_total += (20_000.0 + 400_000.0 * wave) * seconds;
        self.network_tx_total += (10_000.0 + 200_000.0 * wave) * seconds;
        self.disk_read_total += 4_000.0 * seconds;
        self.disk_write_total += (2_000.0 + 30_000.0 * wave) * seconds;

        StatsSample {
            container: container.clone(),
            at,
            cpu_usage_total: self.cpu_usage_total,
            cpu_throttled_total: Duration::ZERO,
            memory_rss: ByteSize((self.shape.memory_base + self.shape.memory_swing * wave) as u64),
            memory_cache: ByteSize((8.0 * MIB) as u64),
            memory_limit,
            network_rx_total: self.network_rx_total as u64,
            network_tx_total: self.network_tx_total as u64,
            disk_read_total: self.disk_read_total as u64,
            disk_write_total: self.disk_write_total as u64,
            pids: self.shape.pids,
        }
    }
}

/// `hash` of what came before `bytes`, taken on to their end.
pub(crate) fn fnv(hash: u64, bytes: &[u8]) -> u64 {
    bytes.iter().fold(hash, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// A small hash that is stable across Rust releases, unlike `std`'s hasher.
///
/// FNV-1a, then a mixing step: FNV alone barely changes when only the last
/// byte differs, and replica names differ only there.
pub(crate) fn stable_hash(bytes: &[u8]) -> u64 {
    let mut mixed = fnv(0xcbf2_9ce4_8422_2325, bytes);
    mixed = (mixed ^ (mixed >> 33)).wrapping_mul(0xff51_afd7_ed55_8ccd);
    mixed = (mixed ^ (mixed >> 33)).wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    mixed ^ (mixed >> 33)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counters_never_go_backwards() {
        let start = Instant::now();
        let id = ContainerId::new("c1");
        let mut load = SyntheticLoad::new("shop-web-r1-0", start);

        let mut previous = load.sample(start, Timestamp::from_millis(0), &id, None);
        for second in 1..=120 {
            let now = start + Duration::from_secs(second);
            let at = Timestamp::from_millis(second as i64 * 1000);
            let sample = load.sample(now, at, &id, None);
            assert!(sample.cpu_usage_total > previous.cpu_usage_total);
            assert!(sample.network_rx_total >= previous.network_rx_total);
            assert!(sample.disk_write_total >= previous.disk_write_total);
            previous = sample;
        }
    }

    #[test]
    fn replicas_of_one_service_behave_differently() {
        let now = Instant::now();
        let first = SyntheticLoad::new("shop-web-r1-0", now);
        let second = SyntheticLoad::new("shop-web-r1-1", now);
        let difference = (first.shape.cpu_base_cores - second.shape.cpu_base_cores).abs();
        assert!(difference > 0.01, "bases differ by only {difference}");
    }

    #[test]
    fn the_same_name_gets_the_same_shape() {
        let now = Instant::now();
        let a = SyntheticLoad::new("shop-web", now);
        let b = SyntheticLoad::new("shop-web", now);
        assert_eq!(a.shape.cpu_base_cores, b.shape.cpu_base_cores);
        assert_eq!(a.shape.period_secs, b.shape.period_secs);
    }
}

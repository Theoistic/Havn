//! Requests, errors and response times per app per minute.
//!
//! Response times go into a histogram of buckets that grow by a tenth, so
//! a minute costs the same memory at one request or a million, and a
//! percentile is read as the upper bound of its bucket: never below the
//! true value, at most a tenth above it.

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use havn_types::Timestamp;
use havn_types::routing::TrafficMinute;

/// How many minutes are kept per app.
pub(crate) const KEPT_MINUTES: usize = 60;
/// Each bucket's bound is this much above the one before.
const GROWTH: f64 = 1.1;
/// Bucket 0 holds up to 1 ms; the last one everything above about three
/// minutes.
const BUCKETS: usize = 128;
const MINUTE_MS: i64 = 60_000;

#[derive(Default)]
pub(crate) struct Meter {
    apps: Mutex<HashMap<String, VecDeque<Minute>>>,
}

struct Minute {
    /// Milliseconds since the epoch at which it began.
    start: i64,
    requests: u64,
    errors: u64,
    histogram: Box<[u32; BUCKETS]>,
}

impl Minute {
    fn new(start: i64) -> Self {
        Self {
            start,
            requests: 0,
            errors: 0,
            histogram: Box::new([0; BUCKETS]),
        }
    }

    /// The upper bound of the bucket that holds the `share` quantile.
    fn percentile(&self, share: f64) -> u32 {
        let total: u64 = self.histogram.iter().map(|count| u64::from(*count)).sum();
        if total == 0 {
            return 0;
        }
        // The rank of the request at that share, counting from one.
        let rank = ((total as f64) * share).ceil().max(1.0) as u64;
        let mut seen = 0;
        for (bucket, count) in self.histogram.iter().enumerate() {
            seen += u64::from(*count);
            if seen >= rank {
                return bucket_bound_ms(bucket);
            }
        }
        bucket_bound_ms(BUCKETS - 1)
    }
}

fn bucket_of(elapsed: Duration) -> usize {
    let ms = elapsed.as_secs_f64() * 1_000.0;
    if ms <= 1.0 {
        return 0;
    }
    let bucket = (ms.ln() / GROWTH.ln()).ceil() as usize;
    bucket.min(BUCKETS - 1)
}

fn bucket_bound_ms(bucket: usize) -> u32 {
    GROWTH.powi(bucket as i32).ceil() as u32
}

impl Meter {
    /// Counts one response of `app` with `status`, which took `elapsed` to
    /// begin, at `now`.
    pub fn record(&self, app: &str, now: Timestamp, status: u16, elapsed: Duration) {
        let start = now.as_millis().div_euclid(MINUTE_MS) * MINUTE_MS;
        let mut apps = self.apps.lock().unwrap_or_else(PoisonError::into_inner);
        let minutes = match apps.get_mut(app) {
            Some(minutes) => minutes,
            None => apps.entry(app.to_owned()).or_default(),
        };
        // Minutes of a clock that was ahead and was set right would take in
        // every request until it is there again.
        while minutes
            .back()
            .is_some_and(|last| last.start > start + 2 * MINUTE_MS)
        {
            minutes.pop_back();
        }
        if minutes.back().is_none_or(|last| last.start < start) {
            minutes.push_back(Minute::new(start));
            while minutes.len() > KEPT_MINUTES {
                minutes.pop_front();
            }
        }
        // A clock that stepped back a little counts into the newest minute.
        let Some(minute) = minutes.back_mut() else {
            return;
        };
        minute.requests += 1;
        if status >= 500 {
            minute.errors += 1;
        }
        minute.histogram[bucket_of(elapsed)] += 1;
    }

    /// Every minute kept, the one under way included, oldest first per app.
    /// Apps are in name order.
    pub fn minutes(&self) -> Vec<TrafficMinute> {
        let apps = self.apps.lock().unwrap_or_else(PoisonError::into_inner);
        let mut names: Vec<&String> = apps.keys().collect();
        names.sort();
        names
            .into_iter()
            .flat_map(|app| {
                apps[app].iter().map(move |minute| TrafficMinute {
                    app: app.clone(),
                    minute: Timestamp::from_millis(minute.start),
                    requests: minute.requests,
                    errors: minute.errors,
                    p50_ms: minute.percentile(0.50),
                    p95_ms: minute.percentile(0.95),
                    p99_ms: minute.percentile(0.99),
                })
            })
            .collect()
    }

    /// Forgets apps not in `keep`, so a deleted app's figures go with it.
    pub fn retain(&self, keep: &[&str]) {
        let mut apps = self.apps.lock().unwrap_or_else(PoisonError::into_inner);
        apps.retain(|app, _| keep.contains(&app.as_str()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(minute: i64, second: i64) -> Timestamp {
        Timestamp::from_millis(1_800_000_000_000 + minute * MINUTE_MS + second * 1_000)
    }

    fn ms(value: u64) -> Duration {
        Duration::from_millis(value)
    }

    #[test]
    fn requests_and_errors_are_counted_per_minute() {
        let meter = Meter::default();
        meter.record("shop", at(0, 1), 200, ms(10));
        meter.record("shop", at(0, 59), 502, ms(10));
        meter.record("shop", at(1, 0), 404, ms(10));
        meter.record("blog", at(1, 0), 500, ms(10));
        let minutes = meter.minutes();
        let summary: Vec<(&str, u64, u64)> = minutes
            .iter()
            .map(|m| (m.app.as_str(), m.requests, m.errors))
            .collect();
        assert_eq!(summary, [("blog", 1, 1), ("shop", 2, 1), ("shop", 1, 0)]);
        assert_eq!(minutes[1].minute.as_millis() % MINUTE_MS, 0);
    }

    #[test]
    fn a_clock_that_is_set_back_starts_minutes_of_its_own() {
        let meter = Meter::default();
        meter.record("shop", at(60, 0), 200, ms(10));
        // By a second or so: the newest minute goes on.
        meter.record("shop", at(59, 59), 200, ms(10));
        assert_eq!(meter.minutes()[0].requests, 2);
        // By an hour: what was counted ahead of time goes.
        for minute in 0..2 {
            meter.record("shop", at(minute, 0), 200, ms(10));
        }
        let minutes: Vec<(Timestamp, u64)> = meter
            .minutes()
            .iter()
            .map(|minute| (minute.minute, minute.requests))
            .collect();
        assert_eq!(minutes.len(), 2);
        assert!(
            minutes
                .iter()
                .all(|(at, requests)| *at <= self::tests::at(1, 0) && *requests == 1)
        );
    }

    #[test]
    fn percentiles_are_within_a_tenth_above_the_truth() {
        let meter = Meter::default();
        // 1..=100 ms, one request each.
        for value in 1..=100 {
            meter.record("shop", at(0, 0), 200, ms(value));
        }
        let minute = &meter.minutes()[0];
        for (reported, truth) in [
            (minute.p50_ms, 50),
            (minute.p95_ms, 95),
            (minute.p99_ms, 99),
        ] {
            assert!(
                reported >= truth && f64::from(reported) <= f64::from(truth) * 1.1 + 1.0,
                "reported {reported} for {truth}"
            );
        }
    }

    #[test]
    fn a_slow_tail_shows_in_p99_not_p50() {
        let meter = Meter::default();
        for _ in 0..98 {
            meter.record("shop", at(0, 0), 200, ms(5));
        }
        meter.record("shop", at(0, 0), 200, ms(3_000));
        meter.record("shop", at(0, 0), 200, ms(3_000));
        let minute = &meter.minutes()[0];
        assert!(minute.p50_ms <= 6);
        assert!(minute.p99_ms >= 3_000);
    }

    #[test]
    fn only_the_last_hour_is_kept() {
        let meter = Meter::default();
        for minute in 0..90 {
            meter.record("shop", at(minute, 0), 200, ms(1));
        }
        let minutes = meter.minutes();
        assert_eq!(minutes.len(), KEPT_MINUTES);
        assert_eq!(
            minutes[0].minute,
            Timestamp::from_millis(at(30, 0).as_millis())
        );
    }

    #[test]
    fn very_fast_and_very_slow_responses_fit() {
        assert_eq!(bucket_of(Duration::ZERO), 0);
        assert_eq!(bucket_of(Duration::from_secs(3_600)), BUCKETS - 1);
    }

    #[test]
    fn apps_no_longer_routed_are_forgotten() {
        let meter = Meter::default();
        meter.record("shop", at(0, 0), 200, ms(1));
        meter.record("gone", at(0, 0), 200, ms(1));
        meter.retain(&["shop"]);
        assert!(meter.minutes().iter().all(|minute| minute.app == "shop"));
    }
}

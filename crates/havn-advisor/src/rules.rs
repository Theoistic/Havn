//! One function per rule. Each returns `None` unless the profile holds
//! enough evidence, and cites that evidence when it fires.

use std::time::Duration;

use havn_types::{ByteSize, MilliCpu};

use crate::{Action, Evidence, ProcessProfile, Recommendation, Rule, Thresholds};

/// New memory limits are rounded up to a multiple of this.
const MEMORY_STEP: u64 = 16 * 1024 * 1024;

pub(crate) fn scale_out(profile: &ProcessProfile, t: &Thresholds) -> Option<Recommendation> {
    let limit = profile.cpu_limit?.cores();
    let window = profile.usage.cpu_short.as_ref()?;
    if !t.observed(window.history, t.scale_out_window) || profile.replicas >= profile.max_replicas {
        return None;
    }

    let replicas = window.p95_cores_per_replica.len();
    let busy = window
        .p95_cores_per_replica
        .iter()
        .filter(|cores| **cores > limit * t.scale_out_cpu)
        .count();
    // "Most replicas": more than half.
    if busy * 2 <= replicas {
        return None;
    }

    let target = profile.replicas + 1;
    Some(Recommendation {
        rule: Rule::ScaleOut,
        evidence: vec![
            Evidence::new(
                "Busiest replica, p95 CPU",
                share_of(max(&window.p95_cores_per_replica), limit),
            ),
            Evidence::new(
                "Threshold",
                format!("{} of limit", percent(t.scale_out_cpu)),
            ),
            Evidence::new("Observed for", span(window.history)),
            Evidence::new(
                "Replicas",
                format!("{} now, {} allowed", profile.replicas, profile.max_replicas),
            ),
        ],
        action: Action::SetReplicas(target),
    })
}

pub(crate) fn scale_in(profile: &ProcessProfile, t: &Thresholds) -> Option<Recommendation> {
    let limit = profile.cpu_limit?.cores();
    let window = profile.usage.cpu_long.as_ref()?;
    if !t.observed(window.history, t.scale_in_window)
        || profile.replicas <= profile.min_replicas
        || profile.usage.request_rate_flat == Some(false)
    {
        return None;
    }

    let busiest = max(&window.p95_cores_per_replica);
    if window.p95_cores_per_replica.is_empty() || busiest >= limit * t.scale_in_cpu {
        return None;
    }

    let target = profile.replicas - 1;
    let request_rate = match profile.usage.request_rate_flat {
        Some(_) => "flat",
        None => "not measured yet",
    };
    Some(Recommendation {
        rule: Rule::ScaleIn,
        evidence: vec![
            Evidence::new("Busiest replica, p95 CPU", share_of(busiest, limit)),
            Evidence::new("Threshold", format!("{} of limit", percent(t.scale_in_cpu))),
            Evidence::new("Observed for", span(window.history)),
            Evidence::new("Request rate", request_rate),
            Evidence::new(
                "Replicas",
                format!(
                    "{} now, {} required",
                    profile.replicas, profile.min_replicas
                ),
            ),
        ],
        action: Action::SetReplicas(target),
    })
}

pub(crate) fn right_size_memory(
    profile: &ProcessProfile,
    t: &Thresholds,
) -> Option<Recommendation> {
    let limit = profile.memory_limit?;
    let window = profile.usage.memory;

    if profile.usage.oom_kills > 0 {
        // Killed at the limit: the observed peak understates the need, and
        // a process killed before it was ever measured needs room all the
        // same.
        let with_headroom =
            window.map_or(0.0, |w| w.p99.bytes() as f64 * (1.0 + t.memory_headroom));
        let raised = (limit.bytes() as f64 * (1.0 + t.memory_headroom)).max(with_headroom);
        let target = round_up(raised);
        return Some(Recommendation {
            rule: Rule::RightSizeMemory,
            evidence: vec![
                Evidence::new("Out-of-memory kills", profile.usage.oom_kills.to_string()),
                Evidence::new("Memory limit", mib(limit)),
                Evidence::new(
                    "p99 memory",
                    window.map_or_else(|| "not measured yet".to_owned(), |w| mib(w.p99)),
                ),
            ],
            action: Action::SetMemoryLimit(target),
        });
    }

    let window = window?;
    let with_headroom = window.p99.bytes() as f64 * (1.0 + t.memory_headroom);
    let low_water = limit.bytes() as f64 * t.memory_low_water;
    if !t.observed(window.history, t.memory_window) || window.peak.bytes() as f64 >= low_water {
        return None;
    }
    let target = round_up(with_headroom);
    if target >= limit {
        return None;
    }
    Some(Recommendation {
        rule: Rule::RightSizeMemory,
        evidence: vec![
            Evidence::new(
                "Peak memory",
                format!(
                    "{} ({} of limit)",
                    mib(window.peak),
                    percent(window.peak.bytes() as f64 / limit.bytes() as f64)
                ),
            ),
            Evidence::new("p99 memory", mib(window.p99)),
            Evidence::new("Headroom kept", percent(t.memory_headroom)),
            Evidence::new("Observed for", span(window.history)),
        ],
        action: Action::SetMemoryLimit(target),
    })
}

/// A CPU limit far above what the process ever uses: lower it to twice the
/// busiest replica's p95, in quarter cores. Never below a quarter core, nor
/// below half of what it is at once.
pub(crate) fn right_size_cpu(profile: &ProcessProfile, t: &Thresholds) -> Option<Recommendation> {
    let limit = profile.cpu_limit?.cores();
    let window = profile.usage.cpu_long.as_ref()?;
    if !t.observed(window.history, t.scale_in_window)
        || limit < t.cpu_least_limit
        || window.p95_cores_per_replica.is_empty()
    {
        return None;
    }
    let busiest = max(&window.p95_cores_per_replica);
    if busiest >= limit * t.cpu_low_water {
        return None;
    }
    let wanted = (busiest * 2.0 * 4.0).ceil() / 4.0;
    let target = wanted.clamp(0.25, limit / 2.0);
    let why = if wanted > target {
        "half the limit it has"
    } else {
        "twice the busiest p95, in steps of a quarter core"
    };
    let target = MilliCpu((target * 1_000.0).round() as u32);
    if target.cores() >= limit {
        return None;
    }
    Some(Recommendation {
        rule: Rule::RightSizeCpu,
        evidence: vec![
            Evidence::new("Busiest replica, p95 CPU", share_of(busiest, limit)),
            Evidence::new("New limit", format!("{:.2} cores: {why}", target.cores())),
            Evidence::new("Observed for", span(window.history)),
        ],
        action: Action::SetCpuLimit(target),
    })
}

pub(crate) fn restart_loop(profile: &ProcessProfile, t: &Thresholds) -> Option<Recommendation> {
    let restarts = profile.usage.recent_restarts;
    if restarts < t.restart_count {
        return None;
    }
    let exit_code = profile
        .usage
        .last_exit_code
        .map_or_else(|| "unknown".to_owned(), |code| code.to_string());
    Some(Recommendation {
        rule: Rule::RestartLoop,
        evidence: vec![
            Evidence::new("Restarts", restarts.to_string()),
            Evidence::new("Window", span(t.restart_window)),
            Evidence::new("Last exit code", exit_code),
        ],
        action: Action::Investigate,
    })
}

fn max(values: &[f64]) -> f64 {
    values.iter().copied().fold(0.0, f64::max)
}

fn round_up(bytes: f64) -> ByteSize {
    ByteSize((bytes.ceil() as u64).div_ceil(MEMORY_STEP) * MEMORY_STEP)
}

fn percent(ratio: f64) -> String {
    format!("{:.0}%", ratio * 100.0)
}

fn share_of(cores: f64, limit: f64) -> String {
    format!(
        "{} of limit ({cores:.2} of {limit:.2} cores)",
        percent(cores / limit)
    )
}

fn mib(size: ByteSize) -> String {
    format!("{} MiB", size.bytes().div_ceil(1024 * 1024))
}

/// A duration in its largest whole unit, e.g. `15 min` or `30 d`.
fn span(duration: Duration) -> String {
    match duration.as_secs() {
        s if s >= 86_400 => format!("{} d", s / 86_400),
        s if s >= 3_600 => format!("{} h", s / 3_600),
        s if s >= 60 => format!("{} min", s / 60),
        s => format!("{s} s"),
    }
}

#[cfg(test)]
mod tests {
    use havn_types::{AppName, ProcessName};

    use super::*;
    use crate::{CpuWindow, MemoryWindow, Usage, evaluate};

    fn profile() -> ProcessProfile {
        ProcessProfile {
            app: AppName::parse("shop").unwrap(),
            process: ProcessName::parse("web").unwrap(),
            stateful: false,
            replicas: 2,
            min_replicas: 1,
            max_replicas: 4,
            cpu_limit: Some(MilliCpu(1000)),
            memory_limit: Some(ByteSize::mib(512)),
            usage: Usage::default(),
        }
    }

    fn cpu(history: Duration, per_replica: &[f64]) -> Option<CpuWindow> {
        Some(CpuWindow {
            history,
            p95_cores_per_replica: per_replica.to_vec(),
        })
    }

    fn rules_fired(profile: &ProcessProfile) -> Vec<Rule> {
        evaluate(profile, &Thresholds::default())
            .iter()
            .map(|r| r.rule)
            .collect()
    }

    #[test]
    fn a_quiet_process_gets_no_advice() {
        assert!(rules_fired(&profile()).is_empty());
    }

    #[test]
    fn scales_out_when_most_replicas_are_busy() {
        let t = Thresholds::default();
        let mut p = profile();
        p.usage.cpu_short = cpu(t.scale_out_window, &[0.9, 0.8]);

        let advice = evaluate(&p, &t);
        assert_eq!(advice.len(), 1);
        assert_eq!(advice[0].action, Action::SetReplicas(3));
        assert!(!advice[0].evidence.is_empty(), "advice cites its evidence");
    }

    #[test]
    fn does_not_scale_out_on_one_busy_replica_of_two() {
        let mut p = profile();
        p.usage.cpu_short = cpu(Thresholds::default().scale_out_window, &[0.9, 0.2]);
        assert!(rules_fired(&p).is_empty());
    }

    #[test]
    fn does_not_scale_out_past_the_maximum_or_on_thin_history() {
        let t = Thresholds::default();

        let mut at_max = profile();
        at_max.replicas = at_max.max_replicas;
        at_max.usage.cpu_short = cpu(t.scale_out_window, &[0.9, 0.9, 0.9, 0.9]);
        assert!(rules_fired(&at_max).is_empty());

        let mut too_new = profile();
        too_new.usage.cpu_short = cpu(Duration::from_secs(60), &[0.9, 0.9]);
        assert!(rules_fired(&too_new).is_empty());
    }

    #[test]
    fn scales_in_when_idle_but_never_below_the_minimum() {
        let t = Thresholds::default();
        let mut p = profile();
        p.usage.cpu_long = cpu(t.scale_in_window, &[0.1, 0.05]);
        assert_eq!(evaluate(&p, &t)[0].action, Action::SetReplicas(1));

        p.replicas = p.min_replicas;
        p.usage.cpu_long = cpu(t.scale_in_window, &[0.1]);
        assert!(!rules_fired(&p).contains(&Rule::ScaleIn));
    }

    #[test]
    fn does_not_scale_in_while_request_rate_is_moving() {
        let mut p = profile();
        p.usage.cpu_long = cpu(Thresholds::default().scale_in_window, &[0.1, 0.05]);
        p.usage.request_rate_flat = Some(false);
        assert!(!rules_fired(&p).contains(&Rule::ScaleIn));
    }

    #[test]
    fn lowers_an_oversized_memory_limit_with_headroom() {
        let t = Thresholds::default();
        let mut p = profile();
        p.usage.memory = Some(MemoryWindow {
            history: t.memory_window,
            peak: ByteSize::mib(120),
            p99: ByteSize::mib(100),
        });
        // 100 MiB plus 25% is 125 MiB, rounded up to the next 16 MiB step.
        let advice = evaluate(&p, &t);
        assert_eq!(advice[0].action, Action::SetMemoryLimit(ByteSize::mib(128)));
    }

    #[test]
    fn raises_the_memory_limit_after_an_oom_kill_whatever_the_history() {
        let mut p = profile();
        p.usage.oom_kills = 1;
        p.usage.memory = Some(MemoryWindow {
            history: Duration::from_secs(60),
            peak: ByteSize::mib(512),
            p99: ByteSize::mib(500),
        });
        let advice = evaluate(&p, &Thresholds::default());
        assert_eq!(advice[0].action, Action::SetMemoryLimit(ByteSize::mib(640)));
    }

    #[test]
    fn raises_the_memory_limit_after_an_oom_kill_even_unmeasured() {
        let mut p = profile();
        p.usage.oom_kills = 2;
        let advice = evaluate(&p, &Thresholds::default());
        assert_eq!(advice[0].action, Action::SetMemoryLimit(ByteSize::mib(640)));
        assert!(
            advice[0]
                .evidence
                .iter()
                .any(|e| e.value == "not measured yet"),
            "no figure is invented: {:?}",
            advice[0].evidence
        );
    }

    #[test]
    fn lowers_a_cpu_limit_that_is_never_used() {
        let t = Thresholds::default();
        let mut p = profile();
        p.replicas = p.min_replicas;
        p.usage.cpu_long = cpu(t.scale_in_window, &[0.1]);
        let advice = evaluate(&p, &t);
        assert_eq!(advice.len(), 1, "{advice:?}");
        assert_eq!(advice[0].rule, Rule::RightSizeCpu);
        // Twice 0.1 cores, rounded up to a quarter core.
        assert_eq!(advice[0].action, Action::SetCpuLimit(MilliCpu(250)));
    }

    #[test]
    fn leaves_a_small_or_busy_cpu_limit_alone() {
        let t = Thresholds::default();
        let mut busy = profile();
        busy.replicas = busy.min_replicas;
        busy.usage.cpu_long = cpu(t.scale_in_window, &[0.5]);
        assert!(rules_fired(&busy).is_empty());

        let mut small = profile();
        small.replicas = small.min_replicas;
        small.cpu_limit = Some(MilliCpu(250));
        small.usage.cpu_long = cpu(t.scale_in_window, &[0.01]);
        assert!(rules_fired(&small).is_empty());
    }

    #[test]
    fn flags_a_restart_loop() {
        let mut p = profile();
        p.usage.recent_restarts = 3;
        p.usage.last_exit_code = Some(137);
        let advice = evaluate(&p, &Thresholds::default());
        assert_eq!(advice[0].rule, Rule::RestartLoop);
        assert_eq!(advice[0].action, Action::Investigate);
    }
}

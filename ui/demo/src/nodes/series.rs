//! A container's figures over a longer time: made up, but the same each
//! time they are asked for.

use havn_types::Timestamp;
use havn_ui_core::clock;
use havn_ui_core::data::cluster::Container;
use havn_ui_core::data::nodes::{Range, Series, marks};

use crate::World;

/// A quiet stretch this afternoon, when the agents restarted for an update.
fn quiet_stretch() -> (i64, i64) {
    (
        clock::utc(2026, 12, 19, 15, 20, 0).as_millis(),
        clock::utc(2026, 12, 19, 15, 31, 0).as_millis(),
    )
}

pub(super) fn answer(world: &World, container: &Container, range: Range, end: Timestamp) -> Series {
    let clock = world.data.session.clock;
    let now = world.now();
    let step = (range.seconds() * 1_000 / Range::POINTS as u64) as i64;
    let first = end.as_millis() - range.seconds() as i64 * 1_000;
    let started = container.started.as_millis();
    let (quiet_from, quiet_to) = quiet_stretch();
    let node = world.data.node(&container.node);
    let silent_since = node.and_then(|node| node.state.silent_since());
    let leaks = world
        .flaky
        .iter()
        .any(|(app, process)| *app == container.app && *process == container.process);
    let id = container.id.as_str();

    let (mut cpu, mut memory) = (Vec::new(), Vec::new());
    let (mut before_start, mut in_quiet, mut in_silence, mut ahead) = (false, false, false, false);
    for index in 0..Range::POINTS as i64 {
        let (from, to) = (first + index * step, first + (index + 1) * step);
        let missing = if to <= started {
            before_start = true;
            true
        } else if from >= quiet_from && to <= quiet_to {
            in_quiet = true;
            true
        } else if silent_since.is_some_and(|since| from >= since.as_millis()) {
            in_silence = true;
            true
        } else if from >= now.as_millis() {
            ahead = true;
            true
        } else {
            false
        };
        if missing {
            cpu.push(None);
            memory.push(None);
            continue;
        }
        let bucket = (to / step) as u64;
        // Busier in working hours, when the stretch is long enough to show it.
        let hour = clock.civil(Timestamp::from_millis(to)).hour;
        let daytime = if (8..17).contains(&hour) { 1.0 } else { 0.55 };
        let level = 0.15
            + 0.45 * World::noise(id, 1)
            + 0.10 * (bucket as f64 / 7.0).sin()
            + 0.08 * World::noise(id, bucket);
        cpu.push(Some(
            (level * daytime).clamp(0.01, 1.0) * container.cpu_limit,
        ));
        let held = if leaks {
            0.72 + 0.26 * World::noise(id, bucket)
        } else {
            0.35 + 0.35 * World::noise(id, 2) + 0.03 * (bucket as f64 / 11.0).sin()
        };
        memory.push(Some(
            held.clamp(0.0, 1.0) * container.memory_limit.bytes() as f64,
        ));
    }

    let mut notes = Vec::new();
    if before_start {
        notes.push(format!(
            "Nothing before {}: this container started then.",
            clock.short(now, container.started)
        ));
    }
    if in_quiet {
        notes.push(format!(
            "No data from {} to {}: the agent on {} restarted and sent nothing.",
            clock.time(Timestamp::from_millis(quiet_from)),
            clock.time(Timestamp::from_millis(quiet_to)),
            container.node
        ));
    }
    if let (true, Some(since)) = (in_silence, silent_since) {
        notes.push(format!(
            "Nothing since {}: {} is not reporting.",
            clock.short(now, since),
            container.node
        ));
    }
    if ahead {
        notes.push("The stretch reaches past now; the rest has not happened yet.".to_owned());
    }
    Series {
        container: container.id.clone(),
        range,
        end,
        cpu,
        memory,
        marks: marks(&world.data, container, range, end),
        notes,
    }
}

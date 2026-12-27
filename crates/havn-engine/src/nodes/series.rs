//! A container's figures over a longer stretch, what happened to it
//! meanwhile, and why the empty parts are empty.

use havn_types::Timestamp;
use havn_ui_contract::clock;
use havn_ui_contract::data::cluster::Container;
use havn_ui_contract::data::nodes::{Range, Series, marks};

use crate::container_history::Answer;
use crate::world::World;

pub(super) fn answer(world: &World, container: &Container, range: Range, end: Timestamp) -> Series {
    let clock = world.data.session.clock;
    let now = world.now();
    let span = range.seconds() as i64 * 1_000;
    let step = span / Range::POINTS as i64;
    let first = end.as_millis() - span;
    let mut answer = world.nodes.history.query(&container.id, range, end, now);
    let node = world.data.node(&container.node);
    let silent_since = node.and_then(|node| node.state.silent_since());

    // Why each empty point is empty.
    let mut ahead = false;
    let mut silent = false;
    let mut leading: Option<i64> = None;
    let mut gaps: Vec<(i64, i64)> = Vec::new();
    let has_data = |index: usize, answer: &Answer| {
        answer.cpu[index].is_some() || answer.memory[index].is_some()
    };
    let first_with_data = (0..Range::POINTS).find(|index| has_data(*index, &answer));
    for index in 0..Range::POINTS {
        let from = first + index as i64 * step;
        if from >= now.as_millis() {
            ahead = true;
            answer.cpu[index] = None;
            answer.memory[index] = None;
        } else if silent_since.is_some_and(|since| from >= since.as_millis()) {
            silent = true;
        } else if has_data(index, &answer) {
            continue;
        } else if first_with_data.is_none_or(|data| index < data) {
            leading = Some(from + step);
        } else {
            match gaps.last_mut() {
                Some((_, to)) if *to == from => *to = from + step,
                _ => gaps.push((from, from + step)),
            }
        }
    }

    let mut notes = Vec::new();
    if let Some(until) = leading {
        let started = container.started.as_millis();
        notes.push(match first_with_data {
            Some(_) if until <= started + step => format!(
                "Nothing before {}: this container started then.",
                clock.short(now, Timestamp::from_millis(until))
            ),
            Some(_) => format!(
                "Nothing before {}: Havn kept no figures of this container from earlier.",
                clock.short(now, Timestamp::from_millis(until))
            ),
            None if answer.first.is_some() => {
                "Havn kept no figures of this container in this stretch.".to_owned()
            }
            None => "Havn has no figures of this container yet. They are measured while it runs."
                .to_owned(),
        });
    }
    for (from, to) in gaps.iter().take(3) {
        notes.push(format!(
            "No figures from {} to {}: the container was not running, or Havn was not.",
            clock.short(now, Timestamp::from_millis(*from)),
            clock.short(now, Timestamp::from_millis(*to))
        ));
    }
    if gaps.len() > 3 {
        notes.push(format!(
            "{} more stretches without figures.",
            gaps.len() - 3
        ));
    }
    if let (true, Some(since)) = (silent, silent_since) {
        notes.push(format!(
            "Nothing since {}: {} is not reporting.",
            clock.short(now, since),
            container.node
        ));
    }
    if ahead {
        notes.push("The stretch reaches past now; the rest has not happened yet.".to_owned());
    }
    if answer.coarsest > step {
        notes.push(format!(
            "Figures this far back are kept as averages over {}, so the line is coarser here.",
            clock::span(answer.coarsest as u64 / 1_000)
        ));
    }

    Series {
        container: container.id.clone(),
        range,
        end,
        cpu: answer.cpu,
        memory: answer.memory,
        marks: marks(&world.data, container, range, end),
        notes,
    }
}

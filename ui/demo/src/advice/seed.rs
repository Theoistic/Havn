//! The advice the simulation begins with: what its figures give right
//! away, and what became of advice from the weeks before.

use havn_types::{ByteSize, Timestamp};
use havn_ui_core::data::advice::{Advice, Change, Kind, Status, Verdict};

use super::reasons::{self, Found};
use super::{raise, wanted, watch};
use crate::World;

/// Advice from the days before, already settled.
#[allow(clippy::too_many_arguments)]
fn past(
    world: &mut World,
    kind: Kind,
    app: &str,
    process: &str,
    title: &str,
    change: Change,
    status: Status,
    by_itself: bool,
    figures: (&str, &str, Verdict),
    note: &str,
    raised: Timestamp,
) {
    let (before, after, verdict) = figures;
    world.advice.next_id += 1;
    world.data.advice.advice.push(Advice {
        id: world.advice.next_id,
        kind,
        app: app.to_owned(),
        process: process.to_owned(),
        title: title.to_owned(),
        why: String::new(),
        evidence: Vec::new(),
        trend: Vec::new(),
        trend_label: String::new(),
        trend_unit: String::new(),
        trend_limit: None,
        change,
        urgent: false,
        raised,
        status,
        by_itself,
        before: before.to_owned(),
        after: after.to_owned(),
        verdict,
        note: note.to_owned(),
    });
}

pub fn seed(world: &mut World) {
    if world.data.apps.is_empty() {
        return;
    }
    let hour = 3_600;
    let day = 86_400;
    let mib = ByteSize::mib;
    let applied = |world: &World, ago: u64, by: &str| Status::Applied {
        at: world.ago(ago),
        by: by.to_owned(),
    };

    // The worker has been dying for six minutes: that is known at once.
    let now = world.now();
    let restarting: Vec<(String, u32)> = world
        .data
        .cluster
        .containers
        .iter()
        .filter(|c| c.restarts > 0)
        .map(|c| (c.id.clone(), c.restarts))
        .collect();
    for (id, count) in restarting {
        world.advice.restarts_seen.push((id, count, now));
    }
    for found in reasons::find(world) {
        let (note, raised) = match found.kind {
            Kind::MoreMemory => (
                "Marin J. dismissed this yesterday. It has been killed 3 times since.".to_owned(),
                world.ago(6 * 60),
            ),
            _ => (String::new(), world.ago(2 * day)),
        };
        let id = raise(world, found, note);
        if let Some(advice) = world.data.advice.get_mut(id) {
            advice.raised = raised;
        }
    }

    // Weeks of history say when the shop is busy; the simulation trusts them.
    if let Some(process) = world
        .data
        .app("shop")
        .and_then(|app| app.process("web"))
        .cloned()
    {
        let busy = (process.replicas + 1).min(process.max);
        let quiet = process.replicas.saturating_sub(1).max(process.min);
        let hours: Vec<f64> = (0..24)
            .map(|hour| match hour {
                8..=16 => f64::from(busy) - 0.4 + 0.3 * World::noise("shop-hours", hour),
                7 | 17 => f64::from(quiet) + 0.8,
                _ => f64::from(quiet) - 0.6 + 0.3 * World::noise("shop-hours", hour),
            })
            .collect();
        let id = raise(
            world,
            Found {
                kind: Kind::Schedule,
                app: "shop".to_owned(),
                process: "web".to_owned(),
                severity: 1.0,
                title: "Scale shop / web by the clock".to_owned(),
                why: format!(
                    "It is busy every weekday from 08:00 to 17:00 and quiet the rest of the week. {busy} replicas during those hours and {quiet} otherwise would follow that, instead of {} all the time.",
                    process.replicas
                ),
                evidence: vec![
                    (
                        "Weekdays 08:00 to 17:00".to_owned(),
                        format!("needs {busy} replicas to stay under 60% CPU"),
                    ),
                    (
                        "Nights and weekends".to_owned(),
                        format!("{quiet} are enough"),
                    ),
                    (
                        "Seen on".to_owned(),
                        "19 of the last 20 weekdays".to_owned(),
                    ),
                    (
                        "Right now".to_owned(),
                        format!(
                            "applying sets it to {} replicas at once, since the schedule starts with the current hour",
                            wanted(busy, quiet, 8, 17, now)
                        ),
                    ),
                ],
                trend: hours,
                trend_label: "Replicas needed by hour, average weekday".to_owned(),
                trend_unit: "replicas".to_owned(),
                trend_limit: None,
                change: Change::Schedule {
                    from: process.replicas,
                    busy,
                    quiet,
                    from_hour: 8,
                    to_hour: 17,
                },
                urgent: false,
                before: format!("{} replicas around the clock", process.replicas),
            },
            String::new(),
        );
        let raised = world.ago(8 * hour + 48 * 60);
        if let Some(advice) = world.data.advice.get_mut(id) {
            advice.raised = raised;
        }
    }

    // What became of earlier advice.
    past(
        world,
        Kind::ScaleOut,
        "shop",
        "web",
        "Run one more replica of shop / web",
        Change::Replicas { from: 2, to: 3 },
        applied(world, 5 * hour, "Jógvan H."),
        false,
        (
            "CPU at 91% of the limit",
            "CPU at 62% of the limit",
            Verdict::Helped,
        ),
        "",
        world.ago(5 * hour + 600),
    );
    past(
        world,
        Kind::MoreMemory,
        "booking-api",
        "worker",
        "Give booking-api / worker more memory",
        Change::Memory {
            from: mib(256),
            to: mib(512),
        },
        Status::Dismissed {
            at: world.ago(day + 2 * hour),
            by: "Marin J.".to_owned(),
        },
        false,
        (
            "1 restart, killed for memory",
            "3 more restarts, each killed for memory",
            Verdict::CameTrue,
        ),
        "The restart loop it warned of began today at 15:52.",
        world.ago(day + 3 * hour),
    );
    past(
        world,
        Kind::ScaleIn,
        "docs",
        "web",
        "Run one replica fewer of docs / web",
        Change::Replicas { from: 2, to: 1 },
        applied(world, 6 * day, "Havn"),
        true,
        (
            "CPU at 19% of the limit",
            "CPU at 41% of the limit: still plenty of room",
            Verdict::Helped,
        ),
        "",
        world.ago(6 * day + 300),
    );
    past(
        world,
        Kind::ScaleIn,
        "shop",
        "web",
        "Run one replica fewer of shop / web",
        Change::Replicas { from: 3, to: 2 },
        applied(world, 9 * day, "Havn"),
        true,
        (
            "CPU at 31% of the limit",
            "CPU at 96% of the limit: too hot, so Havn put it back",
            Verdict::Worse,
        ),
        "Undone by Havn 45 s after it was applied.",
        world.ago(9 * day + 300),
    );
    past(
        world,
        Kind::ScaleIn,
        "crm-sync",
        "worker",
        "Run one replica fewer of crm-sync / worker",
        Change::Replicas { from: 2, to: 1 },
        Status::Withdrawn {
            at: world.ago(12 * day),
            why: "Applied by Havn, then undone by Anna P. 20 minutes later; the advice was not given again.".to_owned(),
        },
        true,
        ("CPU at 22% of the limit", "", Verdict::NotMeasured),
        "Applied by itself and undone by a person before it could be judged.",
        world.ago(12 * day + 1_200),
    );
    past(
        world,
        Kind::ScaleOut,
        "reports",
        "web",
        "Run one more replica of reports / web",
        Change::Replicas { from: 1, to: 2 },
        Status::Withdrawn {
            at: world.ago(14 * day),
            why: "It could not be applied: no server had 28 GiB free. The load went back down by itself.".to_owned(),
        },
        false,
        ("CPU at 93% of the limit", "", Verdict::NotMeasured),
        "",
        world.ago(14 * day + 900),
    );
    past(
        world,
        Kind::LessCpu,
        "reports",
        "web",
        "Lower the CPU limit of reports / web",
        Change::Cpu { from: 4.0, to: 2.0 },
        applied(world, 20 * day, "Anna P."),
        false,
        (
            "Peak 24% of the limit",
            "CPU at 47% of the limit: still plenty of room",
            Verdict::Helped,
        ),
        "",
        world.ago(20 * day + 3_600),
    );
    past(
        world,
        Kind::Rebalance,
        "booking-api",
        "web",
        "Spread booking-api / web over two servers",
        Change::Move {
            container: "booking-api-web-r9-1".to_owned(),
            from: "tor-1".to_owned(),
            to: "tor-2".to_owned(),
        },
        applied(world, 30 * day, "Jógvan H."),
        false,
        (
            "All replicas on tor-1",
            "Replicas on tor-1 and tor-2",
            Verdict::Helped,
        ),
        "",
        world.ago(30 * day + 7_200),
    );
    past(
        world,
        Kind::Schedule,
        "intranet",
        "web",
        "Scale intranet / web by the clock",
        Change::Schedule {
            from: 1,
            busy: 2,
            quiet: 1,
            from_hour: 8,
            to_hour: 16,
        },
        Status::Withdrawn {
            at: world.ago(33 * day),
            why: "It was snoozed for a day, and by then the pattern was no longer there."
                .to_owned(),
        },
        false,
        ("1 replica around the clock", "", Verdict::NotMeasured),
        "",
        world.ago(34 * day),
    );
    past(
        world,
        Kind::Capacity,
        "",
        "",
        "Add a server before the memory runs out",
        Change::Nothing,
        Status::Dismissed {
            at: world.ago(40 * day),
            by: "Jógvan H.".to_owned(),
        },
        false,
        ("68 GiB free", "43 GiB free", Verdict::CameTrue),
        "Less is free now than when it was dismissed.",
        world.ago(41 * day),
    );
    watch(world);
}

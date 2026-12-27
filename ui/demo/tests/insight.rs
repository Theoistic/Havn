//! The advisor, alerts and analytics: their flows, and the things that go
//! wrong around them.

#![allow(clippy::unwrap_used)]

use std::time::Duration;

use havn_ui_core::data::advice::{Advice, Change, Kind, Status as AdviceStatus, Verdict, Waiting};
use havn_ui_core::data::alerts::{Alert, Cmd as AlertCmd, Level, RuleKind, Status as AlertStatus};
use havn_ui_core::data::analytics::{Cause, Effect};
use havn_ui_core::data::cluster::NodeState;
use havn_ui_core::data::{Backend, Command, Event, Why, work};
use havn_ui_core::kit::{Block, Button, Cell, Chart, Part, Table};
use havn_ui_core::route::{AppTab, AttentionTab};
use havn_ui_core::screens::{advisor, alerts, channels};
use havn_ui_core::{Action, Route, clock};
use havn_ui_demo::{Harness, Plan, Scenario, World};

// ---- helpers ----

/// The button on screen that stands for `action`.
const EARLIER: Route = Route::Attention(AttentionTab::Alerts);
const PAST: Route = Route::Attention(AttentionTab::Advice);
const SETTINGS: Route = Route::Attention(AttentionTab::Settings);

fn button_for(h: &Harness, action: &Action) -> Option<Button> {
    let frame = h.frame();
    let mut found = None;
    frame.walk(&mut |part| {
        if let Part::Button(button) = part
            && button.action == *action
            && found.is_none()
        {
            found = Some(button.clone());
        }
    });
    found
}

/// Presses the button that stands for `action`, which must be on screen
/// and pressable. For cards, where several buttons share a label.
fn press(h: &mut Harness, action: impl Into<Action>) {
    let action = action.into();
    let button = button_for(h, &action).unwrap_or_else(|| {
        panic!(
            "no button for {action:?} at {}:\n{}",
            h.ui.route.path(),
            h.text()
        )
    });
    assert!(
        button.is_enabled(),
        "\"{}\" cannot be pressed: {:?}",
        button.label,
        button.ready
    );
    h.act(action);
}

fn advice(h: &Harness, kind: Kind, app: &str) -> Advice {
    h.world
        .data
        .advice
        .advice
        .iter()
        .find(|advice| advice.kind == kind && advice.app == app)
        .unwrap_or_else(|| {
            panic!(
                "no {kind:?} advice for {app}: {:?}",
                h.world
                    .data
                    .advice
                    .advice
                    .iter()
                    .map(|a| (&a.title, &a.status))
                    .collect::<Vec<_>>()
            )
        })
        .clone()
}

fn advice_by_id(h: &Harness, id: u32) -> Advice {
    h.world.data.advice.get(id).unwrap().clone()
}

fn alert(h: &Harness, key: &str) -> Alert {
    h.world
        .data
        .alerts
        .alerts
        .iter()
        .find(|alert| alert.key == key)
        .unwrap_or_else(|| {
            panic!(
                "no alert {key}: {:?}",
                h.world
                    .data
                    .alerts
                    .alerts
                    .iter()
                    .map(|a| &a.key)
                    .collect::<Vec<_>>()
            )
        })
        .clone()
}

fn no_problems(h: &Harness) {
    let problems = h.problems();
    assert!(
        problems.is_empty(),
        "{}",
        problems
            .iter()
            .map(|p| p.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    );
}

fn replicas(h: &Harness, app: &str, process: &str) -> u32 {
    h.world
        .data
        .app(app)
        .unwrap()
        .process(process)
        .unwrap()
        .replicas
}

fn each_block<'a>(blocks: &'a [Block], see: &mut dyn FnMut(&'a Block)) {
    for block in blocks {
        see(block);
        match block {
            Block::Card(card) => each_block(&card.body, see),
            Block::Columns { wide, side } => {
                each_block(wide, see);
                each_block(side, see);
            }
            Block::Grid(blocks) => each_block(blocks, see),
            _ => {}
        }
    }
}

fn chart(h: &Harness, title: &str) -> Chart {
    let frame = h.frame();
    let mut found = None;
    each_block(&frame.page.body, &mut |block| {
        if let Block::Chart(chart) = block
            && chart.title == title
        {
            found = Some(chart.clone());
        }
    });
    found.unwrap_or_else(|| panic!("no chart \"{title}\""))
}

/// The table whose first two columns are these. Two columns, because
/// several tables on a page begin with "App".
fn table2(h: &Harness, first: &str, second: &str) -> Table {
    let frame = h.frame();
    let mut found = None;
    each_block(&frame.page.body, &mut |block| {
        if let Block::Table(table) = block
            && table.columns.len() > 1
            && table.columns[0].label == first
            && table.columns[1].label == second
        {
            found = Some(table.clone());
        }
    });
    found.unwrap_or_else(|| panic!("no table starting with \"{first}\", \"{second}\""))
}

fn by_app(h: &Harness) -> Table {
    table2(h, "App", "Up")
}

fn releases(h: &Harness) -> Table {
    table2(h, "App", "Release")
}

fn incidents(h: &Harness) -> Table {
    table2(h, "Began", "What happened")
}

fn history(h: &Harness) -> Table {
    table2(h, "When", "Advice")
}

fn cell_text(cell: &Cell) -> String {
    match cell {
        Cell::Text(text) => text.plain(),
        Cell::Lines(lines) => lines
            .iter()
            .map(|line| line.plain())
            .collect::<Vec<_>>()
            .join(" | "),
        Cell::Chip(chip) => chip.label.clone(),
        _ => String::new(),
    }
}

/// Sends a command straight to the server, as a stale or hand-made request
/// would arrive, and returns what it answered.
fn ask(h: &mut Harness, command: impl Into<Command>) -> Result<Option<String>, (Why, String)> {
    h.world.submit(9_999, command.into());
    for event in h.world.advance(1_000) {
        if let Event::Done { id: 9_999, outcome } = event {
            return outcome
                .map(|receipt| receipt.note)
                .map_err(|refusal| (refusal.why, refusal.message));
        }
    }
    panic!("the command was not answered");
}

fn clean(name: &str, harness: &Harness, states: usize, depth: usize) -> havn_ui_demo::Report {
    let report = harness.explore(states, depth);
    assert!(
        report.problems.is_empty(),
        "{name}: {} problems in {} screens, {} steps:\n{}",
        report.problems.len(),
        report.states,
        report.steps,
        report.list()
    );
    report
}

// ---- advisor ----

#[test]
fn the_inbox_starts_with_what_is_already_known() {
    let h = Harness::at(Route::Attention(AttentionTab::Now));
    assert_eq!(h.world.data.advice.open_count(), 3);
    for title in [
        "Give booking-api / worker more memory",
        "Scale shop / web by the clock",
        "Add a server before the memory runs out",
    ] {
        assert!(h.sees(title), "{title}: {}", h.text());
    }
    assert!(h.sees("each ending with exit code 137: out of memory"));
    assert!(h.sees("reports / web (28 GiB each) cannot get another replica"));
    assert!(h.sees("partner-portal"));
    assert!(h.sees("9 of 15 minutes"));
    // What goes wrong now comes before what could be better.
    let text = h.text();
    assert!(
        text.find("Give booking-api / worker").unwrap() < text.find("Scale shop / web").unwrap()
    );
    no_problems(&h);
}

#[test]
fn more_memory_stops_the_restart_loop_and_the_verdict_says_so() {
    let mut h = Harness::at(Route::Attention(AttentionTab::Now));
    let memory = advice(&h, Kind::MoreMemory, "booking-api");
    press(&mut h, advisor::Msg::Apply(memory.id));
    h.wait(1);
    let process = h
        .world
        .data
        .app("booking-api")
        .unwrap()
        .process("worker")
        .unwrap()
        .clone();
    assert_eq!(process.memory.bytes(), 512 << 20);
    assert!(
        h.sees("booking-api / worker now gets 512 MiB each instead of 256 MiB"),
        "{}",
        h.text()
    );
    assert!(h.sees("Applied by Tóra S."));
    assert!(h.sees("Havn is reading the figures"));
    assert_eq!(
        h.world.data.advice.open_count(),
        2,
        "the menu count goes down"
    );
    let before = h
        .world
        .data
        .cluster
        .of_process("booking-api", "worker")
        .map(|c| c.restarts)
        .max()
        .unwrap();

    h.wait(50);
    let after = advice_by_id(&h, memory.id);
    assert_eq!(after.verdict, Verdict::Helped, "{after:?}");
    assert!(after.after.contains("No restarts since"), "{}", after.after);
    h.wait(120);
    let now = h
        .world
        .data
        .cluster
        .of_process("booking-api", "worker")
        .map(|c| c.restarts)
        .max()
        .unwrap();
    assert_eq!(before, now, "it no longer restarts");
    assert!(
        h.world
            .data
            .cluster
            .of_process("booking-api", "worker")
            .all(|c| c.memory_limit.bytes() == 512 << 20)
    );
    no_problems(&h);

    // The alert about the loop closes by itself once ten quiet minutes have passed.
    h.wait(600);
    assert!(matches!(
        alert(&h, "restart-loop:booking-api/worker").status,
        AlertStatus::Resolved { .. }
    ));
}

#[test]
fn undo_puts_the_old_limit_back_and_says_what_that_means() {
    let mut h = Harness::at(Route::Attention(AttentionTab::Now));
    let memory = advice(&h, Kind::MoreMemory, "booking-api");
    press(&mut h, advisor::Msg::Apply(memory.id));
    h.wait(2);
    press(&mut h, advisor::Msg::Undo(memory.id));
    h.wait(1);
    assert_eq!(
        h.world
            .data
            .app("booking-api")
            .unwrap()
            .process("worker")
            .unwrap()
            .memory
            .bytes(),
        256 << 20
    );
    assert!(
        h.sees("If it was being killed for memory before, it will be again"),
        "{}",
        h.text()
    );
    let again = advice_by_id(&h, memory.id);
    assert_eq!(again.status, AdviceStatus::Open);
    assert!(again.note.contains("undone by Tóra S."), "{}", again.note);
    assert_eq!(again.verdict, Verdict::NotMeasured);
    // And it is killed again, as it said.
    let before = h
        .world
        .data
        .cluster
        .of_process("booking-api", "worker")
        .map(|c| c.restarts)
        .max()
        .unwrap();
    h.wait(60);
    assert!(
        h.world
            .data
            .cluster
            .of_process("booking-api", "worker")
            .map(|c| c.restarts)
            .max()
            .unwrap()
            > before
    );
}

#[test]
fn undo_is_refused_once_someone_changed_it_again() {
    let mut h = Harness::at(Route::Attention(AttentionTab::Now));
    let memory = advice(&h, Kind::MoreMemory, "booking-api");
    press(&mut h, advisor::Msg::Apply(memory.id));
    h.wait(2);
    // A colleague gives it more still.
    h.world
        .data
        .apps
        .iter_mut()
        .find(|a| a.name == "booking-api")
        .unwrap()
        .processes[1]
        .memory = havn_types::ByteSize::gib(1);
    h.wait(1);
    press(&mut h, advisor::Msg::Undo(memory.id));
    h.wait(1);
    assert!(
        h.sees("was changed again since this advice was applied (its memory is now 1 GiB)"),
        "{}",
        h.text()
    );
    assert!(h.sees("Undoing would overwrite that"));
    assert_eq!(
        h.world
            .data
            .app("booking-api")
            .unwrap()
            .process("worker")
            .unwrap()
            .memory
            .bytes(),
        1 << 30
    );
    assert!(matches!(
        advice_by_id(&h, memory.id).status,
        AdviceStatus::Applied { .. }
    ));
    // Nor is anything said about how the change did.
    h.wait(50);
    let measured = advice_by_id(&h, memory.id);
    assert_eq!(measured.verdict, Verdict::NotMeasured, "{measured:?}");
    assert_eq!(measured.after, "The change is no longer in place");
}

#[test]
fn advice_that_no_longer_fits_is_withdrawn_instead_of_applied() {
    let mut h = Harness::at(Route::Attention(AttentionTab::Now));
    let schedule = advice(&h, Kind::Schedule, "shop");
    press(&mut h, advisor::Msg::Apply(schedule.id));
    // Someone scales the shop by hand before the request arrives.
    h.world
        .data
        .apps
        .iter_mut()
        .find(|a| a.name == "shop")
        .unwrap()
        .processes[0]
        .replicas = 4;
    h.wait(1);
    assert!(
        h.sees("shop / web was changed since this advice was made (it now has 4 replicas)"),
        "{}",
        h.text()
    );
    assert!(h.sees("Nothing was changed"));
    assert_eq!(replicas(&h, "shop", "web"), 4);
    assert!(matches!(
        advice_by_id(&h, schedule.id).status,
        AdviceStatus::Withdrawn { .. }
    ));
    assert!(h.world.data.advice.schedules.is_empty());
    no_problems(&h);
}

#[test]
fn applying_the_schedule_takes_effect_at_once_and_at_each_boundary() {
    let mut h = Harness::at(Route::Attention(AttentionTab::Now));
    let schedule = advice(&h, Kind::Schedule, "shop");
    assert!(
        h.sees("applying sets it to 2 replicas at once"),
        "a Saturday afternoon is outside the busy hours"
    );
    press(&mut h, advisor::Msg::Apply(schedule.id));
    h.wait(1);
    assert_eq!(replicas(&h, "shop", "web"), 2);
    assert!(h.sees("Right now that means 2 replicas"), "{}", h.text());

    // Monday, just before eight.
    h.world.data.now = clock::utc(2026, 12, 21, 7, 59, 55);
    h.wait(10);
    assert_eq!(replicas(&h, "shop", "web"), 4, "the busy hours began");
    // A change by hand holds until the next boundary.
    h.world
        .data
        .apps
        .iter_mut()
        .find(|a| a.name == "shop")
        .unwrap()
        .processes[0]
        .replicas = 3;
    h.wait(30);
    assert_eq!(replicas(&h, "shop", "web"), 3);
    h.world.data.now = clock::utc(2026, 12, 21, 16, 59, 55);
    h.wait(10);
    assert_eq!(replicas(&h, "shop", "web"), 2, "the busy hours ended");

    // Undo removes the schedule and puts the old count back.
    press(&mut h, advisor::Msg::Undo(schedule.id));
    h.wait(1);
    assert!(h.world.data.advice.schedules.is_empty());
    assert_eq!(replicas(&h, "shop", "web"), 3);
}

#[test]
fn apply_waits_while_a_deploy_runs() {
    let mut h = Harness::at(Route::Attention(AttentionTab::Now));
    let schedule = advice(&h, Kind::Schedule, "shop");
    h.happen(Scenario::ColleaguePushes("shop".into())).wait(1);
    let apply = button_for(&h, &advisor::Msg::Apply(schedule.id).into()).unwrap();
    assert!(!apply.is_enabled());
    assert!(
        format!("{:?}", apply.ready).contains("A deploy of shop is running"),
        "{:?}",
        apply.ready
    );
    // A stale click gets the same answer from the server, and nothing changes.
    let refused = ask(
        &mut h,
        havn_ui_core::data::advice::Cmd::Apply { id: schedule.id },
    )
    .unwrap_err();
    assert_eq!(refused.0, Why::Conflict);
    assert_eq!(advice_by_id(&h, schedule.id).status, AdviceStatus::Open);
}

#[test]
fn a_load_spike_brings_scale_out_advice_and_it_goes_when_the_spike_does() {
    let mut h = Harness::at(Route::Attention(AttentionTab::Now));
    h.happen(Scenario::LoadSpike("shop".into())).wait(100);
    let out = advice(&h, Kind::ScaleOut, "shop");
    assert_eq!(out.change, Change::Replicas { from: 3, to: 4 });
    assert!(out.urgent);
    assert!(h.sees("Run one more replica of shop / web"), "{}", h.text());
    no_problems(&h);

    press(&mut h, advisor::Msg::Apply(out.id));
    h.wait(1);
    assert_eq!(replicas(&h, "shop", "web"), 4);
    h.wait(50);
    let measured = advice_by_id(&h, out.id);
    // The spike in the simulation does not thin out with more replicas.
    assert_eq!(measured.verdict, Verdict::NoChange, "{measured:?}");
    assert!(measured.after.contains("still too hot"));

    // More advice follows while it stays hot, and goes when the load does.
    h.wait(55);
    let next = advice(&h, Kind::ScaleOut, "shop");
    assert_ne!(next.id, out.id);
    assert_eq!(next.change, Change::Replicas { from: 4, to: 5 });
    h.happen(Scenario::LoadSpikeEnds).wait(100);
    match advice_by_id(&h, next.id).status {
        AdviceStatus::Withdrawn { why, .. } => {
            assert_eq!(why, "The load went back down by itself.")
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn at_the_upper_bound_the_advice_says_so_and_offers_the_bounds() {
    let mut h = Harness::at(Route::Attention(AttentionTab::Now));
    h.world
        .data
        .apps
        .iter_mut()
        .find(|a| a.name == "shop")
        .unwrap()
        .processes[0]
        .max = 3;
    h.happen(Scenario::LoadSpike("shop".into())).wait(100);
    let out = advice(&h, Kind::ScaleOut, "shop");
    assert_eq!(out.change, Change::Nothing);
    assert!(
        out.why.contains("3 is the most its bounds allow"),
        "{}",
        out.why
    );
    assert!(button_for(&h, &advisor::Msg::Apply(out.id).into()).is_none());
    assert!(h.sees("Change the bounds"));
    no_problems(&h);
}

#[test]
fn advice_that_fits_nowhere_is_refused_with_each_server_and_stays_open() {
    let mut h = Harness::at(Route::Attention(AttentionTab::Now));
    h.happen(Scenario::LoadSpike("reports".into())).wait(100);
    let out = advice(&h, Kind::ScaleOut, "reports");
    press(&mut h, advisor::Msg::Apply(out.id));
    h.wait(1);
    let text = h.text();
    assert!(
        text.contains("No server has room for another reports / web"),
        "{text}"
    );
    for server in ["tor-1", "tor-2", "win-1"] {
        assert!(text.contains(server));
    }
    assert!(text.contains("the advice stays open"));
    assert_eq!(advice_by_id(&h, out.id).status, AdviceStatus::Open);
    assert_eq!(replicas(&h, "reports", "web"), 1);
}

#[test]
fn scaling_in_that_makes_things_worse_is_undone_by_havn() {
    let mut h = Harness::at(Route::Attention(AttentionTab::Now));
    h.world.set_idle("shop", true);
    h.wait(70);
    let scale_in = advice(&h, Kind::ScaleIn, "shop");
    assert_eq!(scale_in.change, Change::Replicas { from: 3, to: 2 });
    press(&mut h, advisor::Msg::Apply(scale_in.id));
    h.wait(1);
    assert_eq!(replicas(&h, "shop", "web"), 2);
    // The load comes back the moment the replica is gone.
    h.world.set_idle("shop", false);
    h.happen(Scenario::LoadSpike("shop".into())).wait(50);
    let measured = advice_by_id(&h, scale_in.id);
    assert_eq!(measured.verdict, Verdict::Worse, "{measured:?}");
    assert_eq!(replicas(&h, "shop", "web"), 3, "Havn put the replica back");
    assert!(measured.note.contains("Undone by Havn"));
    assert!(
        h.world
            .data
            .audit
            .iter()
            .any(|entry| entry.who == "Havn" && entry.action == "undo_advice")
    );
    // There is nothing left for a person to undo.
    h.open(Route::Attention(AttentionTab::Advice));
    let undo = button_for(&h, &advisor::Msg::Undo(scale_in.id).into()).unwrap();
    assert!(!undo.is_enabled());
}

#[test]
fn an_idle_process_gets_a_lower_cpu_limit() {
    let mut h = Harness::at(Route::Attention(AttentionTab::Now));
    h.happen(Scenario::Named("reports goes idle")).wait(100);
    let less = advice(&h, Kind::LessCpu, "reports");
    assert_eq!(less.change, Change::Cpu { from: 2.0, to: 0.5 });
    press(&mut h, advisor::Msg::Apply(less.id));
    h.wait(1);
    assert!(
        (h.world
            .data
            .app("reports")
            .unwrap()
            .process("web")
            .unwrap()
            .cpu
            - 0.5)
            .abs()
            < 0.001
    );
    assert!(
        h.world
            .data
            .cluster
            .of_app("reports")
            .all(|c| (c.cpu_limit - 0.5).abs() < 0.001)
    );
    h.wait(50);
    assert_eq!(advice_by_id(&h, less.id).verdict, Verdict::Helped);
}

#[test]
fn replicas_all_on_one_server_are_spread() {
    let mut h = Harness::at(Route::Attention(AttentionTab::Now));
    h.happen(Scenario::Named(
        "Both booking-api web replicas land on tor-1",
    ))
    .wait(35);
    let spread = advice(&h, Kind::Rebalance, "booking-api");
    assert!(
        matches!(&spread.change, Change::Move { from, to, .. } if from == "tor-1" && to == "tor-2"),
        "{:?}",
        spread.change
    );
    press(&mut h, advisor::Msg::Apply(spread.id));
    h.wait(1);
    assert!(h.sees("is starting on tor-2"), "{}", h.text());
    h.wait(50);
    let mut servers: Vec<String> = h
        .world
        .data
        .cluster
        .of_process("booking-api", "web")
        .map(|c| c.node.clone())
        .collect();
    servers.sort();
    assert_eq!(
        servers,
        ["tor-1", "tor-2"],
        "one replica each, and no third"
    );
    let measured = advice_by_id(&h, spread.id);
    assert_eq!(measured.verdict, Verdict::Helped);
    let undo = button_for(&h, &advisor::Msg::Undo(spread.id).into()).unwrap();
    assert!(format!("{:?}", undo.ready).contains("A move is not undone"));
}

#[test]
fn a_crash_loop_that_memory_cannot_fix_points_at_the_logs() {
    let mut h = Harness::at(Route::Attention(AttentionTab::Now));
    h.happen(Scenario::Named("docs starts crashing")).wait(70);
    let looping = advice(&h, Kind::RestartLoop, "docs");
    assert_eq!(looping.change, Change::Nothing);
    assert!(
        button_for(&h, &advisor::Msg::Apply(looping.id).into()).is_none(),
        "there is nothing Havn can apply"
    );
    assert!(h.sees("Open its logs"));
    assert!(h.sees("More memory or more replicas will not help"));
    no_problems(&h);
    // A stale request to apply it is refused, not ignored.
    assert_eq!(
        ask(
            &mut h,
            havn_ui_core::data::advice::Cmd::Apply { id: looping.id }
        )
        .unwrap_err()
        .0,
        Why::Refused
    );

    h.happen(Scenario::Named("docs stops crashing")).wait(170);
    match advice_by_id(&h, looping.id).status {
        AdviceStatus::Withdrawn { why, .. } => assert_eq!(why, "It stopped restarting."),
        other => panic!("{other:?}"),
    }
}

#[test]
fn dismissed_advice_stays_away_unless_things_get_clearly_worse() {
    let mut h = Harness::at(Route::Attention(AttentionTab::Now));
    let memory = advice(&h, Kind::MoreMemory, "booking-api");
    press(&mut h, advisor::Msg::Dismiss(memory.id));
    h.wait(1);
    assert!(h.sees("Dismissed by Tóra S."), "{}", h.text());
    assert_eq!(h.world.data.advice.open_count(), 2);
    h.wait(45);
    assert_eq!(
        h.world
            .data
            .advice
            .advice
            .iter()
            .filter(|a| a.kind == Kind::MoreMemory && a.status == AdviceStatus::Open)
            .count(),
        0,
        "one more restart is not news"
    );

    // Three more kills later it is said again, and the dismissal is marked.
    h.wait(160);
    let again = advice(&h, Kind::MoreMemory, "booking-api");
    assert_ne!(again.id, memory.id);
    assert_eq!(again.status, AdviceStatus::Open);
    assert!(
        again.note.contains("Tóra S. dismissed this before"),
        "{}",
        again.note
    );
    assert_eq!(advice_by_id(&h, memory.id).verdict, Verdict::CameTrue);

    // The old one cannot be reopened beside the new one.
    h.open(Route::Attention(AttentionTab::Advice));
    let reopen = button_for(&h, &advisor::Msg::Undo(memory.id).into()).unwrap();
    assert!(!reopen.is_enabled());
    assert_eq!(
        ask(
            &mut h,
            havn_ui_core::data::advice::Cmd::Undo { id: memory.id }
        )
        .unwrap_err()
        .0,
        Why::Conflict
    );
}

#[test]
fn a_snooze_hides_advice_for_a_day_and_then_it_is_back() {
    let mut h = Harness::at(Route::Attention(AttentionTab::Now));
    let schedule = advice(&h, Kind::Schedule, "shop");
    press(&mut h, advisor::Msg::Snooze(schedule.id));
    h.wait(1);
    assert!(
        h.sees("Snoozed by Tóra S. until 20 Dec, 15:58"),
        "{}",
        h.text()
    );
    assert_eq!(h.world.data.advice.open_count(), 2);
    // Leaving and coming back: it is under Snoozed, not in the way.
    h.open(Route::Fleet)
        .open(Route::Attention(AttentionTab::Now));
    assert!(!h.sees("Scale shop / web by the clock"));
    h.open(PAST);
    assert!(h.sees("Scale shop / web by the clock"));

    // The day passes.
    let soon = h.world.data.now.plus(Duration::from_secs(5));
    for entry in &mut h.world.data.advice.advice {
        if let AdviceStatus::Snoozed { until, .. } = &mut entry.status {
            *until = soon;
        }
    }
    h.wait(7);
    let back = advice_by_id(&h, schedule.id);
    assert_eq!(back.status, AdviceStatus::Open);
    assert!(back.note.contains("the snooze is over"));
}

#[test]
fn a_snoozed_piece_can_be_reopened_at_once() {
    let mut h = Harness::at(Route::Attention(AttentionTab::Now));
    let capacity = advice(&h, Kind::Capacity, "");
    press(&mut h, advisor::Msg::Snooze(capacity.id));
    h.wait(1);
    press(&mut h, advisor::Msg::Undo(capacity.id));
    h.wait(1);
    assert_eq!(advice_by_id(&h, capacity.id).status, AdviceStatus::Open);
    assert!(
        h.sees("Add a server"),
        "capacity advice leads to adding a server, it applies nothing itself"
    );
}

#[test]
fn with_everything_dismissed_the_inbox_says_so() {
    let mut h = Harness::at(Route::Attention(AttentionTab::Now));
    let ids: Vec<u32> = h
        .world
        .data
        .advice
        .advice
        .iter()
        .filter(|a| a.status == AdviceStatus::Open)
        .map(|a| a.id)
        .collect();
    for id in ids {
        press(&mut h, advisor::Msg::Dismiss(id));
        h.wait(1);
    }
    h.open(Route::Fleet)
        .open(Route::Attention(AttentionTab::Now));
    assert!(
        h.sees("The advisor has nothing it would change"),
        "{}",
        h.text()
    );
    assert_eq!(h.world.data.advice.open_count(), 0);
    no_problems(&h);
}

#[test]
fn advice_about_a_deleted_app_never_links_to_nothing_and_is_withdrawn() {
    let mut h = Harness::at(Route::Attention(AttentionTab::Now));
    let schedule = advice(&h, Kind::Schedule, "shop");
    h.happen(Scenario::ColleagueDeletes("shop".into()));
    // The very moment after, before the advisor has looked again.
    no_problems(&h);
    assert!(h.sees("(no longer exists)"), "{}", h.text());
    let apply = button_for(&h, &advisor::Msg::Apply(schedule.id).into()).unwrap();
    assert!(format!("{:?}", apply.ready).contains("shop no longer exists"));
    let refused = ask(
        &mut h,
        havn_ui_core::data::advice::Cmd::Apply { id: schedule.id },
    )
    .unwrap_err();
    assert_eq!(refused.0, Why::Missing);
    h.wait(1);
    assert!(matches!(
        advice_by_id(&h, schedule.id).status,
        AdviceStatus::Withdrawn { .. }
    ));
    h.open(Route::Attention(AttentionTab::Advice));
    no_problems(&h);
}

#[test]
fn a_new_app_is_watched_until_there_are_enough_figures() {
    let mut h = Harness::at(Route::Attention(AttentionTab::Now));
    h.happen(Scenario::LoadSpike("partner-portal".into()))
        .wait(120);
    assert!(
        !h.world
            .data
            .advice
            .advice
            .iter()
            .any(|a| a.app == "partner-portal"),
        "nine minutes of figures are not enough to advise on load"
    );
    assert!(h.sees("11 of 15 minutes"), "{}", h.text());
    h.wait(4 * 60 + 40);
    assert!(h.world.data.advice.watching.is_empty());
    let out = advice(&h, Kind::ScaleOut, "partner-portal");
    assert_eq!(out.status, AdviceStatus::Open);
}

#[test]
fn a_hole_in_the_figures_stops_advice_until_they_are_whole_again() {
    let mut h = Harness::at(Route::Attention(AttentionTab::Now));
    h.happen(Scenario::LoadSpike("reports".into()));
    h.happen(Scenario::NodeStopsReporting("tor-2".into()))
        .wait(120);
    let pending_scale_out = |h: &Harness| {
        h.world
            .data
            .advice
            .advice
            .iter()
            .any(|a| a.kind == Kind::ScaleOut && a.status.is_pending())
    };
    assert!(
        !pending_scale_out(&h),
        "reports is on the silent server: its figures stopped"
    );
    let waiting = h
        .world
        .data
        .advice
        .watching
        .iter()
        .find(|w| w.app == "reports")
        .unwrap();
    assert_eq!(
        waiting.why,
        Waiting::Gap {
            node: "tor-2".into()
        }
    );
    assert!(
        h.sees("is not reporting, so its figures have a hole right now"),
        "{}",
        h.text()
    );
    no_problems(&h);

    h.happen(Scenario::NodeReturns("tor-2".into())).wait(120);
    let waiting = h
        .world
        .data
        .advice
        .watching
        .iter()
        .find(|w| w.app == "reports")
        .unwrap();
    assert_eq!(waiting.why, Waiting::AfterGap);
    assert!(h.sees("does not advise across one"), "{}", h.text());
    assert!(
        !pending_scale_out(&h),
        "fifteen unbroken minutes have not passed yet"
    );
}

#[test]
fn the_history_tells_what_became_of_advice_and_filters_it() {
    let mut h = Harness::at(Route::Attention(AttentionTab::Advice));
    assert!(h.sees("Of 10 pieces of advice: 5 applied (2 by Havn itself), 4 helped, 1 undone because it made things worse, 2 dismissed (2 of them came true)."), "{}", h.text());
    assert!(h.sees("no server had 28 GiB free"));
    assert!(h.sees("Applied by itself"));
    assert!(h.sees("Measured 45 s after applying."), "{}", h.text());
    no_problems(&h);

    h.press("Dismissed");
    let rows = history(&h).rows;
    assert_eq!(rows.len(), 2);
    assert!(
        rows.iter()
            .all(|row| cell_text(&row.cells[2]).starts_with("Dismissed by"))
    );
    h.press("Came true");
    assert_eq!(history(&h).rows.len(), 2);
    h.press("Helped");
    assert!(history(&h).rows.is_empty());
    assert!(h.sees("Nothing was settled that way"));
    h.press("Show everything");
    assert_eq!(history(&h).rows.len(), 10);
    h.type_into("Search", "REPORTS");
    assert_eq!(history(&h).rows.len(), 2);
    h.type_into("Search", "nothing like this");
    assert!(h.sees("No advice matches"));
    no_problems(&h);
}

#[test]
fn old_advice_can_still_be_undone_from_the_history_if_nothing_changed_since() {
    let mut h = Harness::at(Route::Attention(AttentionTab::Advice));
    let out = h
        .world
        .data
        .advice
        .advice
        .iter()
        .find(|a| a.kind == Kind::ScaleOut && a.app == "shop")
        .unwrap()
        .clone();
    press(&mut h, advisor::Msg::Undo(out.id));
    h.wait(1);
    assert_eq!(replicas(&h, "shop", "web"), 2);
    assert!(h.sees("shop / web is back at 2 replicas"), "{}", h.text());
}

#[test]
fn the_first_day_has_nothing_to_advise_and_says_why() {
    let mut h = Harness::with(World::first_run(), Route::Attention(AttentionTab::Now));
    h.wait(2);
    assert!(h.sees("Nothing needs you right now"), "{}", h.text());
    assert!(h.sees("The advisor starts checking each app after it has run for 15 minutes."));
    no_problems(&h);
    h.open(Route::Attention(AttentionTab::Advice));
    assert!(h.sees("No advice has been settled yet"));
    no_problems(&h);
    assert_eq!(h.world.data.advice.open_count(), 0);
}

// ---- alerts ----

#[test]
fn alerts_start_with_what_is_wrong_right_now() {
    let h = Harness::at(Route::Attention(AttentionTab::Now));
    assert_eq!(h.world.data.alerts.open_count(), 6);
    assert!(h.sees("6 alerts"), "{}", h.text());
    let earlier = Harness::at(EARLIER);
    assert!(earlier.sees("Acknowledged 1"));
    assert!(earlier.sees("Resolved 1"));
    assert!(h.sees("booking-api / worker is in a restart loop"));
    assert!(h.sees("since 15:52, 6 min"), "{}", h.text());
    assert!(
        h.sees("Tóra S., Marin J., Jógvan H., Anna P. at 15:52 through Email, Slack; Every admin at 15:52 through Webhook"),
        "{}",
        h.text()
    );
    assert!(h.sees("crm-sync: the deploy of v6 failed"));
    assert!(h.sees("v5 was not touched and still serves"));
    assert!(h.sees("win-1: the disk is full in about 23 days"));
    assert!(h.sees("booking-api: the job nightly-export failed"));
    assert!(h.sees("Its last run ended with exit code 1, at try 2."));
    assert!(h.sees("A backup of the database pg-shop could not be restored"));
    assert!(h.sees("legacy.booking.example.com: its certificate ends in 12 days"));
    assert!(
        h.sees("Let's Encrypt refused a new one: the domain's CAA record only allows"),
        "{}",
        h.text()
    );
    no_problems(&h);
    let text = h.text();
    assert!(
        text.find("restart loop").unwrap() < text.find("the deploy of v6").unwrap(),
        "critical comes first"
    );
}

#[test]
fn acknowledging_and_reopening() {
    let mut h = Harness::at(Route::Attention(AttentionTab::Now));
    let looping = alert(&h, "restart-loop:booking-api/worker");
    press(&mut h, alerts::Msg::Acknowledge(looping.id));
    h.wait(1);
    assert_eq!(h.world.data.alerts.open_count(), 5);
    assert!(!h.sees("is in a restart loop"), "it left the open list");
    h.open(EARLIER);
    assert!(h.sees("Acknowledged 2"));
    assert!(h.sees("Acknowledged by Tóra S."), "{}", h.text());
    assert!(h.sees("It stays here until its cause is gone"));
    // The agent alert was acknowledged yesterday, by the same person.
    assert!(h.sees("tor-2: its agent is behind"));
    press(&mut h, alerts::Msg::Reopen(looping.id));
    h.wait(1);
    assert_eq!(h.world.data.alerts.open_count(), 6);
    no_problems(&h);
}

#[test]
fn a_mute_lasts_a_day_and_then_the_alert_is_back_and_told_again() {
    let mut h = Harness::at(Route::Attention(AttentionTab::Now));
    let disk = alert(&h, "disk-filling:win-1");
    press(&mut h, alerts::Msg::Mute(disk.id));
    h.wait(1);
    h.open(EARLIER);
    assert!(h.sees("Acknowledged 2"));
    assert!(h.sees("Muted until 20 Dec, 15:58"), "{}", h.text());
    let soon = h.world.data.now.plus(Duration::from_secs(3));
    for entry in &mut h.world.data.alerts.alerts {
        if let AlertStatus::Acknowledged {
            until: Some(until), ..
        } = &mut entry.status
        {
            *until = soon;
        }
    }
    h.wait(5);
    let back = alert(&h, "disk-filling:win-1");
    assert_eq!(back.status, AlertStatus::Open);
    assert!(
        back.told.len() > disk.told.len(),
        "people are told again when a mute ends"
    );
}

#[test]
fn a_silent_server_raises_one_alert_and_never_calls_its_apps_down() {
    let mut h = Harness::at(Route::Attention(AttentionTab::Now));
    h.happen(Scenario::NodeStopsReporting("tor-2".into()))
        .wait(30);
    assert!(
        !h.world
            .data
            .alerts
            .alerts
            .iter()
            .any(|a| a.key == "server-silent:tor-2"),
        "not before a minute has passed"
    );
    h.wait(35);
    let silent = alert(&h, "server-silent:tor-2");
    assert!(
        silent.text.contains(
            "crm-sync, reports, shop-pr-212 run only there, so nothing is known about them"
        ),
        "{}",
        silent.text
    );
    let stays = "the volume reports-var-cache-reports of reports";
    assert!(
        silent.text.contains("Out of reach with it: the database ") && silent.text.contains(stays),
        "{}",
        silent.text
    );
    assert_eq!(
        h.world
            .data
            .alerts
            .alerts
            .iter()
            .filter(|a| a.rule == RuleKind::AppDown)
            .count(),
        0,
        "unknown is not down"
    );
    assert!(h.sees("Open tor-2"));
    no_problems(&h);

    // It comes back, then goes again within ten minutes: still one alert, told once.
    h.happen(Scenario::NodeReturns("tor-2".into())).wait(2);
    match alert(&h, "server-silent:tor-2").status {
        AlertStatus::Resolved { how, .. } => assert_eq!(how, "It is reporting again."),
        other => panic!("{other:?}"),
    }
    h.happen(Scenario::NodeStopsReporting("tor-2".into()))
        .wait(65);
    let again = alert(&h, "server-silent:tor-2");
    assert_eq!(again.id, silent.id);
    assert_eq!(again.status, AlertStatus::Open);
    assert_eq!(again.flapped, 1);
    assert_eq!(again.told.len(), silent.told.len());
    assert!(
        h.sees("went away and came back once within ten minutes"),
        "{}",
        h.text()
    );
    assert_eq!(
        h.world
            .data
            .alerts
            .alerts
            .iter()
            .filter(|a| a.key == "server-silent:tor-2")
            .count(),
        1
    );
}

#[test]
fn a_critical_alert_nobody_acknowledges_is_phoned_through() {
    let mut h = Harness::at(Route::Attention(AttentionTab::Now));
    let disk = alert(&h, "disk-filling:win-1");
    // The loop began six minutes ago; nine more make fifteen.
    h.wait(8 * 60);
    assert!(!alert(&h, "restart-loop:booking-api/worker").escalated);
    h.wait(65);
    let looping = alert(&h, "restart-loop:booking-api/worker");
    assert!(looping.escalated);
    assert_eq!(
        looping
            .told
            .last()
            .map(|told| (told.who.as_str(), told.how.as_str())),
        Some(("Jógvan H.", "Phone call"))
    );
    assert!(h.sees("so the person on call was phoned"), "{}", h.text());
    assert!(!alert(&h, &disk.key).escalated, "a warning is not");
    h.wait(120);
    assert_eq!(
        alert(&h, "restart-loop:booking-api/worker").told.len(),
        looping.told.len(),
        "and it is phoned through once"
    );
}

#[test]
fn an_acknowledged_alert_is_not_escalated() {
    let mut h = Harness::at(Route::Attention(AttentionTab::Now));
    let looping = alert(&h, "restart-loop:booking-api/worker");
    press(&mut h, alerts::Msg::Acknowledge(looping.id));
    h.wait(10 * 60);
    assert!(!alert(&h, &looping.key).escalated);
}

#[test]
fn alerts_during_planned_work_are_recorded_and_tell_nobody() {
    let mut h = Harness::at(Route::Attention(AttentionTab::Now));
    h.happen(Scenario::Named("Planned work on tor-2 for an hour"));
    h.happen(Scenario::NodeStopsReporting("tor-2".into()))
        .wait(65);
    let silent = alert(&h, "server-silent:tor-2");
    assert!(silent.planned);
    assert!(silent.told.is_empty());
    assert!(
        h.sees("It began during planned work, so it is recorded here and nobody was told."),
        "{}",
        h.text()
    );
    h.wait(16 * 60);
    assert!(
        !alert(&h, "server-silent:tor-2").escalated,
        "nobody is phoned for planned work either"
    );
}

#[test]
fn a_failed_deploy_raises_an_alert_and_a_good_one_closes_it() {
    let mut h = Harness::at(Route::Attention(AttentionTab::Now));
    h.happen(Scenario::NextDeploy(Plan::HealthCheckFails));
    h.happen(Scenario::ColleaguePushes("shop".into())).wait(40);
    let failed = alert(&h, "deploy-failed:shop:42");
    assert_eq!(failed.title, "shop: the deploy of v32 failed");
    assert!(
        failed.text.contains("v31 was not touched and still serves"),
        "{}",
        failed.text
    );
    assert_eq!(failed.told[0].who, "Marin J.", "whoever deployed is told");
    assert!(button_for(&h, &Action::Go(Route::Deploy("shop".into(), 42))).is_some());
    no_problems(&h);
    h.happen(Scenario::ColleaguePushes("shop".into())).wait(45);
    match alert(&h, "deploy-failed:shop:42").status {
        AlertStatus::Resolved { how, .. } => assert_eq!(how, "A later deploy of it went through."),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_second_failed_deploy_is_an_alert_of_its_own_and_told() {
    let mut h = Harness::at(Route::Attention(AttentionTab::Now));
    h.happen(Scenario::NextDeploy(Plan::HealthCheckFails));
    h.happen(Scenario::ColleaguePushes("shop".into())).wait(40);
    h.happen(Scenario::NextDeploy(Plan::HealthCheckFails));
    h.happen(Scenario::ColleaguePushes("shop".into())).wait(2);
    assert_eq!(
        alert(&h, "deploy-failed:shop:42").status,
        AlertStatus::Open,
        "the retry has not gone through"
    );
    h.wait(40);
    match alert(&h, "deploy-failed:shop:42").status {
        AlertStatus::Resolved { how, .. } => assert_eq!(how, "A later deploy of it failed too."),
        other => panic!("{other:?}"),
    }
    let second = alert(&h, "deploy-failed:shop:43");
    assert_eq!(second.status, AlertStatus::Open);
    assert_eq!(second.told[0].who, "Marin J.");
    no_problems(&h);
}

#[test]
fn an_alert_about_something_deleted_closes_and_never_links_to_nothing() {
    let mut h = Harness::at(Route::Attention(AttentionTab::Now));
    h.happen(Scenario::ColleagueDeletes("crm-sync".into()));
    // Before the rules have looked again, the alert is still open.
    assert_eq!(
        alert(&h, "deploy-failed:crm-sync:40").status,
        AlertStatus::Open
    );
    no_problems(&h);
    assert!(button_for(&h, &Action::Go(Route::Deploy("crm-sync".into(), 40))).is_none());
    h.wait(1);
    match alert(&h, "deploy-failed:crm-sync:40").status {
        AlertStatus::Resolved { how, .. } => assert_eq!(how, "crm-sync was deleted."),
        other => panic!("{other:?}"),
    }
    h.open(EARLIER).press("Resolved 2");
    assert!(
        h.sees("Resolved by itself: crm-sync was deleted."),
        "{}",
        h.text()
    );
    no_problems(&h);
}

#[test]
fn acknowledging_an_alert_that_just_resolved_is_not_an_error() {
    let mut h = Harness::at(Route::Attention(AttentionTab::Now));
    h.happen(Scenario::NodeStopsReporting("tor-2".into()))
        .wait(65);
    let silent = alert(&h, "server-silent:tor-2");
    // The server comes back, but this screen has not heard yet.
    h.world.apply(Scenario::NodeReturns("tor-2".into()));
    h.world.apply(Scenario::ConnectionLost);
    h.world.advance(2_000);
    h.world.apply(Scenario::ConnectionBack);
    assert!(
        button_for(&h, &alerts::Msg::Acknowledge(silent.id).into()).is_some(),
        "the stale screen still offers it"
    );
    h.act(alerts::Msg::Acknowledge(silent.id).into());
    h.wait(1);
    assert!(
        h.sees("It resolved by itself just before you got to it"),
        "{}",
        h.text()
    );
    assert!(matches!(
        alert(&h, "server-silent:tor-2").status,
        AlertStatus::Resolved { .. }
    ));
    assert!(
        !h.ui
            .said
            .iter()
            .any(|said| said.tone == havn_ui_core::kit::Tone::Bad),
        "{:?}",
        h.ui.said
    );
    // Reopening what has resolved is refused, with the reason.
    let refused = ask(&mut h, AlertCmd::Reopen { id: silent.id }).unwrap_err();
    assert_eq!(refused.0, Why::Conflict);
    assert!(
        refused
            .1
            .contains("opens by itself if the cause comes back")
    );
}

#[test]
fn an_app_with_nothing_running_is_down_and_says_so() {
    let mut h = Harness::at(Route::Attention(AttentionTab::Now));
    // The Windows server takes nothing new, and the intranet's only container is gone.
    h.world
        .data
        .cluster
        .nodes
        .iter_mut()
        .find(|n| n.name == "win-1")
        .unwrap()
        .state = NodeState::Cordoned;
    h.world
        .data
        .cluster
        .containers
        .retain(|c| c.app != "intranet");
    h.wait(30);
    assert!(
        !h.world
            .data
            .alerts
            .alerts
            .iter()
            .any(|a| a.key == "app-down:intranet")
    );
    h.wait(35);
    let down = alert(&h, "app-down:intranet");
    assert_eq!(down.title, "intranet has nothing running");
    assert!(down.reached().contains(&("Email", "Anna P.")));
    assert!(down.reached().contains(&("Webhook", "Every admin")));
    h.world
        .data
        .cluster
        .nodes
        .iter_mut()
        .find(|n| n.name == "win-1")
        .unwrap()
        .state = NodeState::Ready;
    h.wait(6);
    match alert(&h, "app-down:intranet").status {
        AlertStatus::Resolved { how, .. } => assert_eq!(how, "It has containers running again."),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_number_that_makes_no_sense_is_refused_at_the_field_and_by_the_server() {
    let mut h = Harness::at(SETTINGS);
    h.press_in("Restart loop", "Change");
    assert!(!h.sees("is too low"));
    for (typed, complaint) in [
        ("1", "1 is too low"),
        ("900", "900 is too high"),
        ("three", "\"three\" is not a whole number"),
        ("", "A whole number from 2 to 50"),
    ] {
        h.type_into("Restarts within 10 minutes", typed)
            .press("Save");
        assert!(h.sent().is_empty(), "{typed:?} must not be sent");
        assert!(h.sees(complaint), "{typed:?}: {}", h.text());
    }
    h.type_into("Restarts within 10 minutes", " 5 ")
        .press("Save")
        .wait(1);
    assert_eq!(
        h.world
            .data
            .alerts
            .rule(RuleKind::RestartLoop)
            .unwrap()
            .threshold,
        5
    );
    assert!(
        h.sees("a container restarts 5 times within 10 minutes"),
        "{}",
        h.text()
    );
    assert!(
        h.ui.screens.alerts.editing.is_none(),
        "the form closes once it is saved"
    );
    // With five needed, three restarts are no longer a loop.
    assert!(matches!(
        alert(&h, "restart-loop:booking-api/worker").status,
        AlertStatus::Resolved { .. }
    ));

    // The server checks too: a hand-made request does not get through.
    let refused = ask(
        &mut h,
        AlertCmd::SetThreshold {
            rule: RuleKind::ServerSilent,
            value: 0,
        },
    )
    .unwrap_err();
    assert_eq!(refused.0, Why::Invalid);
    let refused = ask(
        &mut h,
        AlertCmd::SetThreshold {
            rule: RuleKind::DeployFailed,
            value: 3,
        },
    )
    .unwrap_err();
    assert_eq!(refused.0, Why::Invalid);
    no_problems(&h);
}

#[test]
fn a_rule_that_is_off_closes_its_alerts_and_the_page_says_what_is_off() {
    let mut h = Harness::at(SETTINGS);
    h.press_in("Disk filling", "Switch off").wait(1);
    match alert(&h, "disk-filling:win-1").status {
        AlertStatus::Resolved { how, .. } => assert_eq!(how, "Its rule was switched off."),
        other => panic!("{other:?}"),
    }
    assert!(
        h.sees("Switched off, so nothing is raised for: Disk filling."),
        "{}",
        h.text()
    );
    let change = button_for(&h, &alerts::Msg::Edit(RuleKind::DiskFilling).into()).unwrap();
    assert!(!change.is_enabled());
    for rule in [
        "Server not reporting",
        "App down",
        "Restart loop",
        "Deploy failed",
        "Agent behind",
        "Job failed",
        "Backups failing",
        "Certificate ending",
    ] {
        h.press_in(rule, "Switch off").wait(1);
    }
    assert!(
        h.sees("Every rule is off. Nothing will raise an alert until one is switched on again.")
    );
    assert_eq!(h.world.data.alerts.open_count(), 0);
    h.happen(Scenario::NodeStopsReporting("tor-2".into()))
        .wait(70);
    assert_eq!(h.world.data.alerts.open_count(), 0);
    h.press_in("Server not reporting", "Switch on").wait(1);
    assert_eq!(alert(&h, "server-silent:tor-2").status, AlertStatus::Open);
    no_problems(&h);
}

#[test]
fn a_rule_that_cannot_fire_on_a_server_is_not_said_to_be_off_there() {
    let mut h = Harness::at(SETTINGS);
    h.press_in("Agent behind", "Switch off").wait(1);
    let off = "Switched off, so nothing is raised for: Agent behind.";
    assert!(h.sees(off), "{}", h.text());
    h.world.data.capabilities.server = true;
    h.wait(1);
    assert!(h.sees(off), "the agents of other servers can be behind");
    let nodes = &mut h.world.data.cluster.nodes;
    nodes.retain(|node| node.control_plane);
    h.wait(1);
    assert!(!h.sees("Switched off, so"), "{}", h.text());

    for rule in &mut h.world.data.alerts.rules {
        rule.on = rule.kind == RuleKind::AgentBehind;
    }
    h.wait(1);
    assert!(h.sees("Every rule is off."), "{}", h.text());
}

#[test]
fn with_every_channel_off_alerts_are_listed_and_nobody_is_told() {
    let mut h = Harness::at(SETTINGS);
    let on = channels::Msg::Switch("Mattermost".into(), true).into();
    assert!(button_for(&h, &on).is_none(), "it is not set up");
    for channel in ["Email", "Slack", "Webhook"] {
        h.press_in(channel, "Switch off").wait(1);
    }
    assert!(h.sees("Alerts reach nobody right now."), "{}", h.text());
    assert!(h.sees("No channel is on now"));
    h.happen(Scenario::NodeStopsReporting("tor-2".into()))
        .wait(65);
    let silent = alert(&h, "server-silent:tor-2");
    assert!(silent.told.is_empty());
    h.open(Route::Attention(AttentionTab::Now));
    assert!(
        h.sees("Nobody was told: no channel was on when it was raised."),
        "{}",
        h.text()
    );
    h.open(SETTINGS)
        .press_in("Slack", "Switch on")
        .wait(1)
        .open(Route::Attention(AttentionTab::Now));
    assert!(h.sees("Nobody has been told yet."), "{}", h.text());
    no_problems(&h);
}

#[test]
fn a_channel_that_fails_is_named_and_what_it_missed_is_marked() {
    let mut h = Harness::at(SETTINGS);
    h.press_in("Email", "Send a test").wait(1);
    assert!(
        h.sees("A test message was sent to tora@example.com through Email."),
        "{}",
        h.text()
    );
    assert!(h.sees("arrived at 15:58"));

    h.happen(Scenario::Named("The Slack channel starts failing"))
        .wait(1);
    assert!(
        h.sees(
            "Slack is not delivering: Slack answered 404 Not Found. The other channels still work."
        ),
        "{}",
        h.text()
    );
    h.press_in("Slack", "Send a test").wait(1);
    assert!(
        h.sees("The test did not arrive through Slack"),
        "{}",
        h.text()
    );
    h.happen(Scenario::NodeStopsReporting("tor-2".into()))
        .wait(65);
    let silent = alert(&h, "server-silent:tor-2");
    assert_eq!(
        silent
            .told
            .iter()
            .filter(|told| !told.failure.is_empty())
            .count(),
        4,
        "nobody was reached there"
    );
    h.open(Route::Attention(AttentionTab::Now));
    assert!(
        h.sees("Not delivered: Slack (Slack answered 404 Not Found)."),
        "{}",
        h.text()
    );
    no_problems(&h);
    h.happen(Scenario::Named("The Slack channel works again"))
        .wait(1);
    assert!(!h.sees("is not delivering"));
}

#[test]
fn a_disk_that_fills_faster_updates_its_alert_instead_of_raising_another() {
    let mut h = Harness::at(Route::Attention(AttentionTab::Now));
    let before = alert(&h, "disk-filling:win-1");
    h.happen(Scenario::Named("win-1's disk fills fast")).wait(2);
    let after = alert(&h, "disk-filling:win-1");
    assert_eq!(after.id, before.id);
    assert_eq!(after.title, "win-1: the disk is full in about 3 days");
    assert_eq!(
        h.world
            .data
            .alerts
            .alerts
            .iter()
            .filter(|a| a.key == "disk-filling:win-1")
            .count(),
        1
    );
}

fn resolved_how(h: &Harness, key: &str) -> String {
    match alert(h, key).status {
        AlertStatus::Resolved { how, .. } => how,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_backup_that_fails_is_an_alert_until_one_goes_through() {
    let mut h = Harness::at(Route::Attention(AttentionTab::Now));
    h.happen(Scenario::Named("The backup target cannot be reached"))
        .wait(1);
    let failing = alert(&h, "havn-backup");
    assert_eq!(failing.status, AlertStatus::Open);
    assert_eq!(failing.level, Level::Critical);
    assert!(
        h.sees("Havn tries again every hour; until one works, what changed since the last good backup is on this server only."),
        "{}",
        h.text()
    );
    assert!(h.sees("Open Havn itself"));
    no_problems(&h);
    h.happen(Scenario::Named("The backup target can be reached again"))
        .wait(5);
    assert_eq!(resolved_how(&h, "havn-backup"), "A backup went through.");
}

#[test]
fn a_renewed_certificate_ends_its_alert_and_the_domains_page_tells_when_one_is_raised() {
    const KEY: &str = "certificate:legacy.booking.example.com";
    let domains = Route::App("booking-api".into(), AppTab::Domains);
    let mut h = Harness::at(domains.clone());
    let promise = "An alert is raised when the certificate of a domain ends within 14 days.";
    assert!(h.sees(promise), "{}", h.text());
    assert_eq!(alert(&h, KEY).status, AlertStatus::Open);
    h.happen(Scenario::Named(
        "The CAA record of legacy.booking is corrected",
    ))
    .press("Try now")
    .wait(2);
    assert_eq!(
        resolved_how(&h, KEY),
        "Its certificate no longer ends that soon."
    );
    h.open(SETTINGS)
        .press_in("Certificate ending", "Switch off")
        .wait(1);
    h.open(domains);
    assert!(!h.sees("An alert is raised when"), "{}", h.text());
}

#[test]
fn a_job_that_asks_for_no_alert_any_more_ends_the_one_it_had() {
    const KEY: &str = "job-failed:booking-api/nightly-export";
    let mut h = Harness::at(Route::Attention(AttentionTab::Now));
    let job = h.world.data.work.job("booking-api", "nightly-export");
    let mut spec = job.unwrap().spec.clone();
    assert_eq!(alert(&h, KEY).status, AlertStatus::Open);
    spec.alert = false;
    ask(
        &mut h,
        work::Cmd::SaveJob {
            app: "booking-api".into(),
            original: Some(spec.name.clone()),
            spec,
        },
    )
    .unwrap();
    h.wait(1);
    assert_eq!(
        resolved_how(&h, KEY),
        "The job no longer asks for an alert."
    );
}

#[test]
fn what_waits_to_be_allowed_is_among_what_needs_a_person() {
    let menu = |h: &Harness| -> usize {
        let frame = h.frame();
        let mut entries = frame.menu.iter();
        let entry = entries.find(|entry| entry.label == "Attention").unwrap();
        let badge = entry.badge.as_ref();
        badge.map_or(0, |badge| badge.label.parse().unwrap())
    };
    let mut h = Harness::at(Route::Attention(AttentionTab::Now));
    let before = menu(&h);
    assert!(
        h.sees("1 request waits for a person. Asked for by ops-agent."),
        "{}",
        h.text()
    );
    h.happen(Scenario::NextDeploy(Plan::NeedsApproval));
    h.happen(Scenario::ColleaguePushes("shop".into())).wait(10);
    assert!(h.sees("A deploy of shop waits."), "{}", h.text());
    assert_eq!(menu(&h), before + 1);
    no_problems(&h);
    h.press("Review the deploy of shop")
        .press("Approve")
        .wait(1);
    h.open(Route::Attention(AttentionTab::Now))
        .press("Review the requests");
    h.press_in("request 1", "Deny").wait(1);
    h.open(Route::Attention(AttentionTab::Now));
    assert!(!h.sees("waits for a person") && !h.sees("A deploy of shop waits."));
    assert_eq!(menu(&h), before - 1);

    let mut world = World::first_run();
    let usual = Harness::at(Route::Fleet).world.data;
    world.data.admin.requests = usual.admin.requests.clone();
    let h = Harness::with(world, Route::Attention(AttentionTab::Now));
    assert!(h.sees("Nothing else needs you right now"), "{}", h.text());
}

#[test]
fn a_fresh_installation_has_rules_but_reaches_nobody_and_says_so() {
    let mut h = Harness::with(World::first_run(), Route::Attention(AttentionTab::Now));
    no_problems(&h);
    h.wait(2);
    assert_eq!(h.world.data.alerts.rules.len(), RuleKind::ALL.len());
    assert!(h.sees("Nothing needs you right now"), "{}", h.text());
    assert!(h.sees("No channel is set up yet"));
    h.open(SETTINGS);
    assert!(h.sees("Nobody is on call"));
    assert_eq!(h.world.data.alerts.open_count(), 0);
    no_problems(&h);
}

// ---- analytics ----

#[test]
fn the_week_shows_what_went_wrong_and_what_is_still_going_on() {
    let h = Harness::at(Route::Analytics);
    let text = h.text();
    for expected in [
        "booking-api / worker kept restarting",
        "still going on",
        "The deploy of crm-sync v6 failed; v5 stayed live.",
        "booking-api answered slowly: a report query held its database for 19 minutes",
        "1 incident is still going on",
        "Known to be up",
    ] {
        assert!(text.contains(expected), "{expected}: {text}");
    }
    assert!(
        !text.contains("win-1 stopped reporting"),
        "that was ten days ago"
    );
    no_problems(&h);
    let booking = by_app(&h)
        .rows
        .into_iter()
        .find(|row| row.key == "booking-api")
        .unwrap();
    assert_eq!(cell_text(&booking.cells[1]), "100%", "slow is not down");
    assert_eq!(cell_text(&booking.cells[4]), "19 min");
    assert_eq!(cell_text(&booking.cells[6]), "3");
}

#[test]
fn every_figure_comes_from_the_one_incident_list() {
    let mut h = Harness::at(Route::Analytics);
    for period in ["7 days", "30 days", "90 days", "13 months"] {
        h.press(period);
        let by_app: f64 = by_app(&h)
            .rows
            .iter()
            .map(|row| cell_text(&row.cells[6]).parse::<f64>().unwrap())
            .sum();
        let charted: f64 = chart(&h, "Container restarts").series[0]
            .points
            .iter()
            .flatten()
            .sum();
        assert_eq!(
            by_app, charted,
            "{period}: restarts per app and in the chart"
        );
        let listed = incidents(&h).rows.len();
        let tile = h.frame();
        let mut counted = None;
        each_block(&tile.page.body, &mut |block| {
            if let Block::Tiles(tiles) = block {
                counted = tiles
                    .iter()
                    .find(|tile| tile.label == "Incidents")
                    .map(|tile| tile.value.clone());
            }
        });
        assert_eq!(
            counted.unwrap(),
            listed.to_string(),
            "{period}: the tile and the list"
        );
        no_problems(&h);
    }
}

#[test]
fn a_longer_period_reaches_older_incidents_and_unknown_is_not_down() {
    let mut h = Harness::at(Route::Analytics);
    h.press("30 days");
    assert!(
        h.sees("win-1 stopped reporting: the host rebooted for updates outside its planned window"),
        "{}",
        h.text()
    );
    let rows = by_app(&h).rows;
    let intranet = rows.iter().find(|row| row.key == "intranet").unwrap();
    assert_eq!(
        cell_text(&intranet.cells[2]),
        "none",
        "nothing says it was down"
    );
    assert_eq!(
        cell_text(&intranet.cells[3]),
        "14 min",
        "but for fourteen minutes nothing was known"
    );
    assert_ne!(
        cell_text(&intranet.cells[1]),
        "100%",
        "and that is not hidden"
    );
    let docs = rows.iter().find(|row| row.key == "docs").unwrap();
    assert_eq!(
        cell_text(&docs.cells[2]),
        "none",
        "its four minutes down were in November"
    );
    h.press("90 days");
    let docs = by_app(&h)
        .rows
        .into_iter()
        .find(|row| row.key == "docs")
        .unwrap();
    assert_eq!(cell_text(&docs.cells[2]), "4 min");
}

#[test]
fn a_period_longer_than_the_installation_says_where_the_figures_begin() {
    let mut h = Harness::at(Route::Analytics);
    assert!(!h.sees("Havn has kept figures here since"));
    h.press("13 months");
    assert!(
        h.sees(
            "Havn has kept figures here since 2 Jun. The first 195 days of this period have none"
        ),
        "{}",
        h.text()
    );
    let points = chart(&h, "Response time, p95").series[0].points.clone();
    assert!(
        points[0].is_none() && points[10].is_none(),
        "no line where there were no figures"
    );
    assert!(points[59].is_some());
    // An app that was deleted long ago is still in the old incident, without a link.
    assert!(h.sees("old-wiki had nothing running"));
    assert!(h.sees("(deleted since)"));
    no_problems(&h);
}

#[test]
fn a_silent_server_opens_an_incident_while_it_lasts() {
    let mut h = Harness::at(Route::Analytics);
    h.happen(Scenario::NodeStopsReporting("tor-2".into()))
        .wait(120);
    let open = h
        .world
        .data
        .analytics
        .incidents
        .iter()
        .find(|i| i.key == "server:tor-2")
        .unwrap()
        .clone();
    assert!(open.to.is_none());
    assert!(
        open.affected
            .contains(&("reports".to_owned(), Effect::NoData))
    );
    assert!(
        !open.affected.iter().any(|(app, _)| app == "shop"),
        "shop also runs on tor-1"
    );
    let reports = by_app(&h)
        .rows
        .into_iter()
        .find(|row| row.key == "reports")
        .unwrap();
    assert_eq!(cell_text(&reports.cells[2]), "none");
    assert_eq!(cell_text(&reports.cells[3]), "2 min");
    assert!(h.sees("2 incidents are still going on"), "{}", h.text());
    no_problems(&h);
    h.happen(Scenario::NodeReturns("tor-2".into())).wait(2);
    assert!(
        h.world
            .data
            .analytics
            .incidents
            .iter()
            .find(|i| i.key == "server:tor-2")
            .unwrap()
            .to
            .is_some()
    );
}

#[test]
fn deploys_show_up_as_they_end_failed_ones_as_incidents_good_ones_by_what_they_did() {
    let mut h = Harness::at(Route::Analytics);
    h.happen(Scenario::NextDeploy(Plan::HealthCheckFails));
    h.happen(Scenario::ColleaguePushes("shop".into())).wait(40);
    assert!(
        h.sees("The deploy of shop v32 failed; v31 stayed live."),
        "{}",
        h.text()
    );
    let shop = by_app(&h)
        .rows
        .into_iter()
        .find(|row| row.key == "shop")
        .unwrap();
    assert_eq!(
        cell_text(&shop.cells[1]),
        "100%",
        "a failed deploy takes nothing down"
    );

    h.happen(Scenario::ColleaguePushes("docs".into())).wait(40);
    assert!(h.sees("still measuring"), "{}", h.text());
    assert!(releases(&h).rows.iter().any(|row| row.key == "docs-23"));
    h.wait(70);
    let impact = h
        .world
        .data
        .analytics
        .impacts
        .iter()
        .find(|i| i.app == "docs" && i.version == 23)
        .unwrap();
    assert!(impact.after_ms.is_some());
    no_problems(&h);
}

#[test]
fn a_load_spike_is_a_slow_incident_for_as_long_as_it_lasts() {
    let mut h = Harness::at(Route::Analytics);
    h.happen(Scenario::LoadSpike("shop".into())).wait(45);
    let slow = h
        .world
        .data
        .analytics
        .incidents
        .iter()
        .find(|i| i.key == "slow:shop")
        .unwrap()
        .clone();
    assert_eq!(slow.cause, Cause::Slow);
    assert!(slow.to.is_none());
    h.happen(Scenario::LoadSpikeEnds).wait(20);
    assert!(
        h.world
            .data
            .analytics
            .incidents
            .iter()
            .find(|i| i.key == "slow:shop")
            .unwrap()
            .to
            .is_some()
    );
    h.press("Slow");
    assert!(
        incidents(&h)
            .rows
            .iter()
            .all(|row| cell_text(&row.cells[3]) == "Slow")
    );
    h.press("Server not reporting");
    assert!(
        h.sees("None with this cause in this period."),
        "{}",
        h.text()
    );
    h.press("Show every cause");
    assert!(incidents(&h).rows.len() >= 4);
}

#[test]
fn an_app_younger_than_the_period_is_judged_from_its_first_day() {
    let mut h = Harness::at(Route::Apps);
    h.press("New app")
        .type_into("Name", "billing")
        .press("Create app")
        .wait(1);
    h.happen(Scenario::ColleaguePushes("billing".into()))
        .wait(40);
    h.open(Route::Analytics);
    let frame = h.frame();
    let mut strip = None;
    each_block(&frame.page.body, &mut |block| {
        if let Block::Strips(strips) = block {
            strip = strip.take().or_else(|| {
                strips
                    .iter()
                    .find(|strip| strip.label.plain() == "billing")
                    .cloned()
            });
        }
    });
    let strip = strip.unwrap();
    assert_eq!(strip.note, "100% up, since 19 Dec");
    assert_eq!(
        strip.cells[0],
        havn_ui_core::kit::Tone::Plain,
        "blank before it existed"
    );
    assert_eq!(strip.cells[59], havn_ui_core::kit::Tone::Good);
    no_problems(&h);
}

#[test]
fn a_deleted_app_stays_in_old_incidents_without_a_link() {
    let mut h = Harness::at(Route::Analytics);
    h.happen(Scenario::ColleagueDeletes("docs".into()));
    h.press("90 days");
    no_problems(&h);
    assert!(h.sees("docs had nothing running after a release with a broken start command"));
    assert!(h.sees("(deleted since)"), "{}", h.text());
    assert!(!by_app(&h).rows.iter().any(|row| row.key == "docs"));
}

#[test]
fn the_first_day_has_no_figures_and_says_what_will_come() {
    let mut h = Harness::with(World::first_run(), Route::Analytics);
    assert!(h.sees("No figures yet"), "{}", h.text());
    no_problems(&h);
    h.wait(2);
    assert!(h.sees("Nothing to show yet"), "{}", h.text());
    no_problems(&h);
}

// ---- pressing everything ----

#[test]
fn the_advisor_survives_everything_being_pressed() {
    let report = clean(
        "advisor",
        &Harness::at(Route::Attention(AttentionTab::Now)),
        250,
        4,
    );
    for command in [
        "apply_advice",
        "snooze_advice",
        "dismiss_advice",
        "undo_advice",
    ] {
        assert!(
            report.commands.contains(command),
            "{command} was never sent: {:?}",
            report.commands
        );
    }
    clean(
        "advisor history",
        &Harness::at(Route::Attention(AttentionTab::Advice)),
        200,
        3,
    );
}

#[test]
fn alerts_survive_everything_being_pressed() {
    let mut commands = std::collections::BTreeSet::new();
    for (name, route) in [
        ("what needs you now", Route::Attention(AttentionTab::Now)),
        ("earlier alerts", EARLIER),
        ("alert settings", SETTINGS),
    ] {
        commands.extend(clean(name, &Harness::at(route), 200, 3).commands);
    }
    for command in [
        "acknowledge_alert",
        "mute_alert",
        "reopen_alert",
        "set_alert_threshold",
        "alert_rule_off",
        "alert_rule_on",
        "alert_channel_off",
        "alert_channel_on",
        "test_alert_channel",
        "set_up_email",
        "remove_alert_channel",
    ] {
        assert!(
            commands.contains(command),
            "{command} was never sent: {commands:?}"
        );
    }
}

#[test]
fn analytics_survive_everything_being_pressed() {
    let h = Harness::at(Route::Analytics);
    // Analytics only reads: nothing on the page itself asks the server for anything.
    let frame = h.frame();
    each_block(&frame.page.body, &mut |block| {
        havn_ui_core::kit::walk_blocks(std::slice::from_ref(block), &mut |part| {
            if let Part::Button(button) = part {
                assert_eq!(
                    button.effect,
                    havn_ui_core::kit::Effect::Local,
                    "\"{}\" sends something",
                    button.label
                );
            }
        });
    });
    clean("analytics", &h, 150, 3);
}

#[test]
fn all_three_hold_up_on_a_bad_day() {
    let silent = Scenario::NodeStopsReporting("tor-2".into());
    for (name, scenarios, wait) in [
        ("a silent server", vec![silent.clone()], 70),
        ("no connection", vec![Scenario::ConnectionLost], 2),
        ("an ended session", vec![Scenario::SessionEnds], 2),
        (
            "a load spike",
            vec![Scenario::LoadSpike("shop".into())],
            100,
        ),
        // A few seconds on, so the deleted apps' containers are gone too.
        // The instant after a deletion is checked page by page above.
        (
            "an app deleted",
            vec![
                Scenario::ColleagueDeletes("shop".into()),
                Scenario::ColleagueDeletes("booking-api".into()),
            ],
            6,
        ),
        (
            "a failing channel",
            vec![
                Scenario::Named("The Slack channel starts failing"),
                silent.clone(),
            ],
            70,
        ),
        (
            "a deploy under way",
            vec![Scenario::ColleaguePushes("shop".into())],
            3,
        ),
    ] {
        for route in [
            Route::Attention(AttentionTab::Now),
            Route::Attention(AttentionTab::Advice),
            Route::Attention(AttentionTab::Now),
            Route::Analytics,
        ] {
            let mut harness = Harness::at(route.clone());
            for scenario in &scenarios {
                harness.happen(scenario.clone());
            }
            harness.wait(wait);
            clean(&format!("{name} at {}", route.path()), &harness, 60, 2);
        }
    }
}

#[test]
fn all_three_hold_up_on_the_first_day() {
    for route in [
        Route::Attention(AttentionTab::Now),
        Route::Attention(AttentionTab::Advice),
        Route::Attention(AttentionTab::Now),
        Route::Analytics,
    ] {
        let mut harness = Harness::with(World::first_run(), route.clone());
        clean(
            &format!("first second at {}", route.path()),
            &harness,
            80,
            3,
        );
        harness.wait(3);
        clean(&format!("first day at {}", route.path()), &harness, 80, 3);
    }
}

//! Logs, scheduled jobs and one-off commands.

#![allow(clippy::unwrap_used)]

use std::time::Duration;

use havn_ui_core::Route;
use havn_ui_core::clock::Zone;
use havn_ui_core::data::Command;
use havn_ui_core::data::work::{Cmd, JobSpec, Levels, LogRange, Overlap, RunState, Trigger};
use havn_ui_core::kit::{Block, Part};
use havn_ui_core::route::AppTab;
use havn_ui_demo::{Harness, Scenario};

fn logs_of(app: &str) -> Route {
    Route::App(app.into(), AppTab::Logs)
}

fn jobs_of(app: &str) -> Route {
    Route::App(app.into(), AppTab::Jobs)
}

fn problems(h: &Harness) -> String {
    h.problems()
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

/// The log lines on screen: `(source, text)`.
fn lines(h: &Harness) -> Vec<(String, String)> {
    fn collect(blocks: &[Block], into: &mut Vec<(String, String)>) {
        for block in blocks {
            match block {
                Block::Card(card) => collect(&card.body, into),
                Block::Columns { wide, side } => {
                    collect(wide, into);
                    collect(side, into);
                }
                Block::Log(lines) => into.extend(
                    lines
                        .iter()
                        .map(|line| (line.source.clone(), line.text.clone())),
                ),
                _ => {}
            }
        }
    }
    let mut found = Vec::new();
    collect(&h.frame().page.body, &mut found);
    found
}

/// The label of the one button that starts with `start`.
fn button_starting(h: &Harness, start: &str) -> String {
    let frame = h.frame();
    let mut found = None;
    frame.walk(&mut |part| {
        if let Part::Button(button) = part
            && button.label.starts_with(start)
        {
            found = Some(button.label.clone());
        }
    });
    found.unwrap_or_else(|| panic!("no button starts with {start:?}: {}", h.text()))
}

/// The explanation under the field with this label.
fn help_of(h: &Harness, label: &str) -> String {
    let frame = h.frame();
    let mut found = None;
    frame.walk(&mut |part| {
        if let Part::Field(field) = part
            && field.label == label
        {
            found = field.help.clone();
        }
    });
    found.unwrap_or_else(|| panic!("no field {label:?} with an explanation: {}", h.text()))
}

// ---- logs ----

#[test]
fn live_lines_arrive_as_they_are_written() {
    let mut h = Harness::at(logs_of("booking-api"));
    let before = lines(&h).len();
    assert!(
        before > 5,
        "there is a little history at once: {}",
        h.text()
    );
    assert!(
        lines(&h)
            .iter()
            .any(|(source, _)| source.starts_with("web-r14-")),
        "{:?}",
        lines(&h)
    );
    assert!(
        lines(&h)
            .iter()
            .any(|(source, _)| source.starts_with("worker-r14-"))
    );
    assert!(problems(&h).is_empty(), "{}", problems(&h));
    h.wait(10);
    assert!(lines(&h).len() > before, "more came");
    assert!(
        lines(&h).iter().all(|(source, _)| !source.contains("shop")),
        "only this app's lines"
    );
}

#[test]
fn filters_narrow_the_lines_and_say_when_nothing_is_left() {
    let mut h = Harness::at(logs_of("booking-api"));
    h.wait(20);
    h.press("worker");
    assert!(
        !lines(&h).is_empty()
            && lines(&h)
                .iter()
                .all(|(source, _)| source.starts_with("worker-")),
        "{:?}",
        lines(&h)
    );

    h.press("All").type_into("Replica", "booking-api-web-r14-1");
    assert!(
        !lines(&h).is_empty() && lines(&h).iter().all(|(source, _)| source == "web-r14-1"),
        "{:?}",
        lines(&h)
    );
    // Choosing a process drops a replica that is not of it.
    h.press("worker");
    assert!(
        lines(&h)
            .iter()
            .all(|(source, _)| source.starts_with("worker-"))
    );
    assert!(problems(&h).is_empty(), "{}", problems(&h));

    h.press("All").type_into("Search", "healthz");
    assert!(
        !lines(&h).is_empty() && lines(&h).iter().all(|(_, text)| text.contains("healthz")),
        "{:?}",
        lines(&h)
    );

    h.type_into("Search", "no such words anywhere");
    assert!(lines(&h).is_empty());
    assert!(
        h.sees("No line matches") && h.sees("Nothing from right now passes these filters"),
        "{}",
        h.text()
    );
    h.press("Clear the filters");
    assert!(!lines(&h).is_empty());
    assert!(
        h.button("Clear the filters").is_none(),
        "there is nothing to clear"
    );
}

#[test]
fn the_level_filter_keeps_warnings_and_errors() {
    let mut h = Harness::at(logs_of("booking-api"));
    h.happen(Scenario::Named("booking-api logs a burst of errors"))
        .wait(1);
    h.press("Errors");
    let shown = lines(&h);
    assert!(shown.len() >= 30, "{}", shown.len());
    assert!(
        shown.iter().all(|(_, text)| !text.contains(" 200 ")),
        "{shown:?}"
    );
    assert!(h.sees("the database did not answer"));
}

#[test]
fn holding_still_keeps_new_lines_back_until_following_again() {
    let mut h = Harness::at(logs_of("shop"));
    h.wait(3).press("Follow new lines");
    let held = lines(&h);
    h.wait(15);
    assert_eq!(lines(&h), held, "the list does not move while it is held");
    assert!(h.sees("Holding still at 15:58:03"), "{}", h.text());
    assert!(h.sees("lines have been written since and are kept back"));
    h.press("Follow new lines");
    assert!(lines(&h).len() > held.len());
    assert!(h.sees("On: new lines appear as they are written"));
}

#[test]
fn a_restart_leaves_a_line_that_says_why() {
    let mut h = Harness::at(logs_of("booking-api"));
    h.wait(45);
    let shown = lines(&h);
    assert!(
        shown
            .iter()
            .any(|(source, text)| source.starts_with("worker-")
                && text == "restarted: it was killed for running out of memory (exit 137)"),
        "{shown:?}"
    );
    assert!(
        shown
            .iter()
            .any(|(_, text)| text.starts_with("Memory at 9")),
        "it said it was close first: {shown:?}"
    );
    // The line stays when only errors are shown.
    h.press("Errors");
    assert!(
        lines(&h)
            .iter()
            .any(|(_, text)| text.starts_with("restarted"))
    );
}

#[test]
fn lines_of_containers_that_are_gone_stay_and_are_marked() {
    let mut h = Harness::at(logs_of("booking-api"));
    h.happen(Scenario::ColleaguePushes("booking-api".into()))
        .wait(40);
    let shown = lines(&h);
    assert!(
        shown.iter().any(|(source, _)| source == "web-r14-0 (gone)"),
        "{shown:?}"
    );
    assert!(
        shown
            .iter()
            .any(|(source, _)| source.starts_with("web-r15-")),
        "{shown:?}"
    );
    // A replica that is gone can still be picked while its lines are here.
    h.type_into("Replica", "booking-api-web-r14-0");
    assert!(
        !lines(&h).is_empty()
            && lines(&h)
                .iter()
                .all(|(source, _)| source == "web-r14-0 (gone)")
    );
    assert!(problems(&h).is_empty(), "{}", problems(&h));
}

#[test]
fn a_stack_trace_stays_one_entry() {
    let mut h = Harness::at(logs_of("shop"));
    h.press("Last hour").wait(1);
    h.type_into("Search", "Unhandled error")
        .press("Search the whole range")
        .wait(1);
    let shown = lines(&h);
    assert!(!shown.is_empty(), "{}", h.text());
    assert!(
        shown
            .iter()
            .all(|(_, text)| text.contains("Unhandled error")
                && text.contains("\n    at Pool.acquire")),
        "{shown:?}"
    );
}

#[test]
fn a_longer_range_is_fetched_and_says_how_much_there_is() {
    let mut h = Harness::at(logs_of("shop"));
    h.press("Last hour");
    assert_eq!(
        h.sent(),
        vec![Command::Work(Cmd::LoadLogs {
            app: "shop".into(),
            range: LogRange::Hour,
            search: String::new(),
            before: None,
        })]
    );
    assert!(
        h.sees("Fetching the lines of the last hour from the server"),
        "{}",
        h.text()
    );
    assert!(lines(&h).is_empty());
    h.wait(1);
    let text = h.text();
    let older = |h: &Harness| h.world.data.work.older.clone().unwrap();
    let newest = older(&h);
    assert!(
        text.contains(&format!(
            "the server holds {} lines from the last hour. These are {} to {}, counted from the oldest.",
            newest.total,
            newest.total - 119,
            newest.total
        )),
        "{text}"
    );
    assert_eq!(lines(&h).len(), 120);
    assert!(
        h.button("Follow new lines").is_none(),
        "an answer does not move; it is fetched again"
    );
    assert!(problems(&h).is_empty(), "{}", problems(&h));

    // The answer is as of when it was made, and so are the lines before it.
    let as_of = newest.as_of;
    h.wait(30);
    assert_eq!(older(&h).as_of, as_of);
    assert!(h.button("Newer lines").is_none(), "these are the newest");
    h.press("Older lines").wait(1);
    let earlier = older(&h);
    assert_eq!((earlier.as_of, earlier.total), (as_of, newest.total));
    assert_eq!(earlier.earlier + 120, newest.earlier);
    assert!(earlier.lines.last().unwrap().at <= newest.lines[0].at);
    h.press("Newer lines").wait(1);
    assert_eq!(older(&h).lines[0].text, newest.lines[0].text);
    h.press("Fetch again").wait(1);
    assert!(older(&h).as_of > as_of);

    // The oldest page is the last, though the total of a day is estimated.
    h.press("Last 24 hours")
        .type_into("Search", "slow request")
        .press("Search the whole range")
        .wait(1);
    while h.button("Older lines").is_some() {
        h.press("Older lines").wait(1);
        assert!(!lines(&h).is_empty(), "{}", h.text());
    }
    // Nor is one out of reach where the estimate is too low.
    let mut low = Harness::at(logs_of("docs"));
    low.press("Last 24 hours")
        .type_into("Search", "500 the database")
        .press("Search the whole range")
        .wait(1);
    let guessed = older(&low).total;
    let mut met = older(&low).lines.len() as u64;
    while low.button("Older lines").is_some() {
        low.press("Older lines").wait(1);
        met += older(&low).lines.len() as u64;
    }
    let last = older(&low);
    assert_eq!((last.earlier, last.total), (0, met));
    assert!(met > guessed, "{met} lines, and {guessed} were guessed");
    h.press("Last hour").wait(1);

    // Searching the whole range asks the server, and says what was searched.
    h.type_into("Search", "slow request")
        .press("Search the whole range")
        .wait(1);
    assert!(
        h.sees("lines that mention \"slow request\" from the last hour"),
        "{}",
        h.text()
    );
    assert!(
        lines(&h)
            .iter()
            .all(|(_, text)| text.contains("slow request"))
    );

    h.press("Live");
    assert!(h.button("Follow new lines").is_some());
}

#[test]
fn a_range_that_reaches_further_back_than_the_logs_says_where_they_end() {
    let mut h = Harness::at(logs_of("shop"));
    h.press("Last 14 days").wait(1);
    let gone = "What was written before that is gone";
    assert!(!h.sees(gone), "{}", h.text());
    // On a server whose logs took up too much room.
    let older = h.world.data.work.older.as_mut().unwrap();
    older.kept_from = older.as_of.minus(Duration::from_secs(4 * 86_400));
    h.wait(1);
    assert!(
        h.sees("so this only reaches back to 15 Dec") && h.sees(gone),
        "{}",
        h.text()
    );
}

#[test]
fn an_answer_that_never_arrived_can_be_asked_for_again() {
    let mut h = Harness::at(logs_of("shop"));
    h.press("Last 24 hours").wait(1);
    // Someone else's request replaced the answer the server keeps.
    h.world.data.work.older = None;
    h.wait(1);
    assert!(
        h.sees("The lines of the last 24 hours are not here"),
        "{}",
        h.text()
    );
    assert!(problems(&h).is_empty(), "{}", problems(&h));
    h.press("Fetch them").wait(1);
    assert!(!lines(&h).is_empty());
}

#[test]
fn downloading_names_the_file_and_the_lines() {
    let mut h = Harness::at(logs_of("shop"));
    h.press("Errors");
    let label = button_starting(&h, "Download these");
    h.press(&label);
    let Some(Command::Work(Cmd::ExportLogs {
        app,
        lines: count,
        filter,
        ..
    })) = h.sent().pop()
    else {
        panic!("nothing was asked for");
    };
    assert_eq!(app, "shop");
    assert_eq!(filter.levels, Levels::Errors);
    assert_eq!(count.unwrap() as usize, lines(&h).len());
    h.wait(1);
    assert!(h.sees("shop-19-dec.log is ready"), "{}", h.text());
}

#[test]
fn apps_that_write_nothing_say_why() {
    let h = Harness::at(logs_of("status-page"));
    assert!(
        h.sees("Nothing has run yet") && h.sees("has never been deployed"),
        "{}",
        h.text()
    );
    assert!(problems(&h).is_empty(), "{}", problems(&h));
    let h = Harness::at(logs_of("legacy-export"));
    assert!(
        h.sees("legacy-export is stopped and wrote nothing"),
        "{}",
        h.text()
    );
    assert!(problems(&h).is_empty(), "{}", problems(&h));
    assert!(Harness::at(logs_of("ghost")).frame().page.missing);
}

#[test]
fn a_silent_server_is_a_gap_not_silence() {
    let mut h = Harness::at(logs_of("shop"));
    h.happen(Scenario::NodeStopsReporting("tor-2".into()))
        .wait(20);
    assert!(
        h.sees("tor-2 is not reporting") && h.sees("That is a gap in what Havn has heard"),
        "{}",
        h.text()
    );
    let recent: Vec<String> = h
        .world
        .data
        .work
        .logs
        .iter()
        .rev()
        .take(10)
        .filter(|line| line.app == "shop")
        .map(|line| line.container.clone())
        .collect();
    assert!(
        recent.iter().all(|id| id == "shop-web-r31-0"),
        "only the replica on tor-1 is heard: {recent:?}"
    );
}

#[test]
fn without_a_connection_older_lines_cannot_be_fetched_and_say_so() {
    let mut h = Harness::at(logs_of("shop"));
    h.happen(Scenario::ConnectionLost);
    let hour = h.button("Last hour").unwrap();
    assert!(!hour.is_enabled());
    assert!(h.button("Live").unwrap().is_enabled());
    assert!(problems(&h).is_empty(), "{}", problems(&h));
}

#[test]
fn a_very_large_app_does_not_push_the_others_out() {
    let mut h = Harness::at(logs_of("docs"));
    h.happen(Scenario::ManyContainers).wait(30);
    assert!(
        !lines(&h).is_empty(),
        "docs still has its lines: {}",
        h.text()
    );
    let big = h
        .world
        .data
        .work
        .logs
        .iter()
        .filter(|line| line.app == "load-test")
        .count();
    assert!(big <= 120, "{big}");
    assert!(h.world.data.work.logs.len() <= 600);
}

// ---- scheduled jobs ----

#[test]
fn the_jobs_of_an_app_show_when_they_run_and_how_the_last_run_went() {
    let h = Harness::at(jobs_of("booking-api"));
    let text = h.text();
    assert!(
        text.contains("Every 15 minutes, Atlantic/Faroe time"),
        "{text}"
    );
    assert!(text.contains("16:00, in 2 min"), "{text}");
    assert!(text.contains("Every day at 03:00, Atlantic/Faroe time"));
    assert!(
        text.contains("failed, exit 1"),
        "last night's export failed: {text}"
    );
    assert!(text.contains("try 2"));
    assert!(problems(&h).is_empty(), "{}", problems(&h));

    let h = Harness::at(jobs_of("reports"));
    assert!(h.sees("Paused by Anna P."), "{}", h.text());
    assert!(h.button("Resume").is_some());
}

#[test]
fn a_job_that_is_due_while_its_last_run_is_going_is_skipped_and_says_so() {
    let mut h = Harness::at(jobs_of("shop"));
    assert!(
        h.sees("running"),
        "the 15:55 run is still going: {}",
        h.text()
    );
    let run_now = h.button("Run now").unwrap();
    assert!(!run_now.is_enabled());
    assert!(format!("{:?}", run_now.ready).contains("does not run twice at once"));

    h.wait(125);
    let text = h.text();
    assert!(
        text.contains("skipped") && text.contains("the run before was still going"),
        "{text}"
    );
    h.wait(120);
    assert!(
        h.sees("succeeded"),
        "the long run ended at 16:02: {}",
        h.text()
    );
    // At 16:05 it runs again; at 16:10 that run is still going and it is skipped again.
    h.wait(8 * 60);
    let skipped = h
        .world
        .data
        .work
        .runs_of("shop", "rebuild-search")
        .filter(|run| matches!(run.state, RunState::Skipped { .. }))
        .count();
    assert!(skipped >= 2, "{skipped}");
}

#[test]
fn making_a_job_checks_each_part_and_says_when_it_will_run() {
    let mut h = Harness::at(jobs_of("docs"));
    assert!(h.sees("No scheduled jobs"));
    h.press("New job");
    assert!(
        !h.sees("Give the job a name"),
        "nothing is called out before anything is typed or tried"
    );
    h.press("Create job");
    assert!(h.sent().is_empty());
    let text = h.text();
    for said in ["Give the job a name", "Say what to run", "Say when it runs"] {
        assert!(text.contains(said), "{said}: {text}");
    }

    h.type_into("Name", "Clean Up")
        .type_into("Command", "bin/cleanup");
    h.type_into("Schedule", "every night");
    assert!(
        h.sees(
            "A schedule has five parts: minute, hour, day of month, month, day of week. This has 2."
        ),
        "{}",
        h.text()
    );
    h.type_into("Schedule", "0 0 3 * * *");
    assert!(h.sees("Six parts would mean seconds, and Havn schedules by the minute"));
    h.type_into("Schedule", "0 25 * * *");
    assert!(h.sees("The hour goes from 0 to 23; 25 is outside that."));
    h.type_into("Schedule", "0 0 31 2 *");
    assert!(h.sees("That day never comes"));
    h.type_into("Schedule", "30 2 * * *");
    assert_eq!(
        help_of(&h, "Schedule"),
        "Every day at 02:30. Next: Sun 20 Dec, 02:30; Mon 21 Dec, 02:30; Tue 22 Dec, 02:30."
    );

    h.type_into("Stop a run after (minutes)", "soon");
    assert!(h.sees("Give the minutes as a whole number"));
    h.type_into("Stop a run after (minutes)", "0");
    assert!(h.sees("A run may take from 1 minute to 1440"));
    h.type_into("Stop a run after (minutes)", "20")
        .type_into("Try again after a failure (times)", "9");
    assert!(h.sees("5 tries again at most"));
    h.type_into("Try again after a failure (times)", "2");
    h.type_into("If the last run is still going", "wait")
        .type_into("Time zone", "utc");
    h.press("Make up for a missed run").press("Create job");
    assert_eq!(
        h.sent(),
        vec![Command::Work(Cmd::SaveJob {
            app: "docs".into(),
            original: None,
            spec: JobSpec {
                name: "clean-up".into(),
                command: "bin/cleanup".into(),
                cron: "30 2 * * *".into(),
                zone: Zone::Utc,
                overlap: Overlap::Wait,
                timeout_minutes: 20,
                retries: 2,
                alert: true,
                catch_up: true,
            },
        })]
    );
    h.wait(1);
    assert!(h.button("Create job").is_none(), "the form closed");
    let text = h.text();
    assert!(
        text.contains("clean-up") && text.contains("Every day at 02:30, UTC time"),
        "{text}"
    );
    assert!(text.contains("20 Dec, 02:30, in 10 h 31 min"), "{text}");
    assert!(text.contains("has not run yet"));
    assert!(problems(&h).is_empty(), "{}", problems(&h));
}

#[test]
fn a_job_due_more_often_than_it_may_take_is_warned_about_but_can_be_saved() {
    let mut h = Harness::at(jobs_of("docs"));
    h.press("New job")
        .type_into("Name", "poll")
        .type_into("Command", "bin/poll")
        .type_into("Schedule", "* * * * *");
    assert!(
        h.sees("It is due every 1 min at its closest, and one run may take up to 30 min"),
        "{}",
        h.text()
    );
    assert!(h.sees("is skipped"));
    h.type_into("If the last run is still going", "alongside");
    assert!(h.sees("Runs pile up beside each other"));
    h.press("Create job").wait(1);
    assert!(h.world.data.work.job("docs", "poll").is_some());
}

#[test]
fn a_name_that_is_taken_is_refused_at_the_form() {
    let mut h = Harness::at(jobs_of("booking-api"));
    h.press("New job")
        .type_into("Name", "nightly-export")
        .type_into("Command", "bin/other")
        .type_into("Schedule", "0 4 * * *")
        .press("Create job")
        .wait(1);
    assert!(
        h.sees("booking-api already has a job called nightly-export"),
        "{}",
        h.text()
    );
    assert!(
        h.button("Create job").is_some(),
        "the form stays open with what was typed"
    );
    assert_eq!(h.world.data.work.jobs_of("booking-api").count(), 2);
    // Typing again takes what the server said off the form.
    assert!(h.ui.screens.jobs.draft.as_ref().unwrap().refused.is_some());
    h.type_into("Name", "nightly-export-2");
    assert!(h.ui.screens.jobs.draft.as_ref().unwrap().refused.is_none());
}

#[test]
fn changing_a_job_keeps_its_history_and_a_job_deleted_meanwhile_says_so() {
    let mut h = Harness::at(jobs_of("booking-api"));
    h.press_in("nightly-export", "Change");
    assert!(h.sees("Change nightly-export"));
    h.type_into("Name", "export")
        .type_into("Schedule", "0 4 * * *")
        .press("Save job")
        .wait(1);
    assert!(
        h.world
            .data
            .work
            .job("booking-api", "nightly-export")
            .is_none()
    );
    assert_eq!(
        h.world.data.work.runs_of("booking-api", "export").count(),
        2,
        "its runs came along"
    );
    assert!(h.sees("Every day at 04:00"));

    h.press_in("export", "Change")
        .type_into("Command", "bin/export --all");
    h.world
        .data
        .work
        .jobs
        .retain(|job| job.spec.name != "export");
    h.press("Save job").wait(1);
    assert!(h.sees("The job export is gone: someone deleted it while you were changing it. Nothing was saved."), "{}", h.text());
    assert!(problems(&h).is_empty(), "{}", problems(&h));
}

#[test]
fn jobs_really_run_fail_are_tried_again_and_time_out() {
    let mut h = Harness::at(jobs_of("docs"));
    let mut make = |name: &str, command: &str, timeout: &str, retries: &str| {
        h.press("New job")
            .type_into("Name", name)
            .type_into("Command", command)
            .type_into("Schedule", "* * * * *")
            .type_into("Stop a run after (minutes)", timeout)
            .type_into("Try again after a failure (times)", retries)
            .press("Create job")
            .wait(1);
    };
    make("quick", "sleep 5", "10", "0");
    make("broken", "exit 3", "10", "1");
    make("endless", "sleep 600", "1", "0");

    h.wait(125);
    let runs = |h: &Harness, job: &str| {
        h.world
            .data
            .work
            .runs_of("docs", job)
            .map(|run| (run.state.clone(), run.attempt, run.trigger))
            .collect::<Vec<_>>()
    };
    let quick = runs(&h, "quick");
    assert!(
        quick
            .iter()
            .filter(|(state, ..)| *state == RunState::Succeeded)
            .count()
            >= 2,
        "{quick:?}"
    );
    let broken = runs(&h, "broken");
    assert!(
        broken.contains(&(RunState::Failed { exit: 3 }, 1, Trigger::Schedule)),
        "{broken:?}"
    );
    assert!(
        broken.contains(&(RunState::Failed { exit: 3 }, 2, Trigger::Retry)),
        "tried once more: {broken:?}"
    );
    assert!(
        !broken.iter().any(|(_, attempt, _)| *attempt > 2),
        "and no more than that: {broken:?}"
    );
    let endless = runs(&h, "endless");
    assert!(
        endless
            .iter()
            .any(|(state, ..)| *state == RunState::TimedOut),
        "{endless:?}"
    );
    let text = h.text();
    assert!(
        text.contains("timed out") && text.contains("failed, exit 3") && text.contains("succeeded"),
        "{text}"
    );
    assert!(problems(&h).is_empty(), "{}", problems(&h));
}

#[test]
fn the_nightly_export_fails_is_tried_again_and_fails_for_good() {
    let mut h = Harness::at(jobs_of("booking-api"));
    h.happen(Scenario::Named("The nightly export is due now"))
        .wait(2);
    assert!(h.sees("running"), "{}", h.text());
    h.wait(30);
    let runs: Vec<_> = h
        .world
        .data
        .work
        .runs_of("booking-api", "nightly-export")
        .take(2)
        .map(|run| (run.state.clone(), run.attempt))
        .collect();
    assert_eq!(
        runs,
        vec![
            (RunState::Failed { exit: 1 }, 2),
            (RunState::Failed { exit: 1 }, 1)
        ]
    );
    // Its next time is tomorrow night, as if nothing had happened.
    assert!(h.sees("20 Dec, 03:00"), "{}", h.text());
}

#[test]
fn running_pausing_and_deleting_a_job() {
    let mut h = Harness::at(jobs_of("booking-api"));
    h.press_in("send-reminders", "Run now");
    assert_eq!(
        h.sent(),
        vec![Command::Work(Cmd::RunJob {
            app: "booking-api".into(),
            job: "send-reminders".into()
        })]
    );
    h.wait(1);
    let newest = h
        .world
        .data
        .work
        .runs_of("booking-api", "send-reminders")
        .next()
        .unwrap()
        .clone();
    assert_eq!(
        (newest.trigger, newest.by.as_str(), newest.state.clone()),
        (Trigger::Manual, "Tóra S.", RunState::Running)
    );
    assert!(h.sees("run by hand, by Tóra S."), "{}", h.text());

    h.press_in("send-reminders", "Pause").wait(1);
    assert!(h.sees("Paused by Tóra S."));
    assert!(h.sees("A run that is going now is not stopped"));
    h.wait(5 * 60);
    let on_schedule = h
        .world
        .data
        .work
        .runs_of("booking-api", "send-reminders")
        .filter(|run| run.started > newest.started)
        .count();
    assert_eq!(on_schedule, 0, "16:00 came and went without it");
    h.press_in("send-reminders", "Resume").wait(1);
    assert!(h.sees("16:15"), "{}", h.text());

    h.sent();
    h.press_in("send-reminders", "Delete");
    assert!(h.sent().is_empty(), "deleting asks first");
    assert!(
        h.sees("Delete the job send-reminders?") && h.sees("The record of its past runs"),
        "{}",
        h.text()
    );
    h.press("Keep it");
    assert!(
        h.world
            .data
            .work
            .job("booking-api", "send-reminders")
            .is_some()
    );
    h.press_in("send-reminders", "Delete")
        .press("Delete the job")
        .wait(1);
    assert!(
        h.world
            .data
            .work
            .job("booking-api", "send-reminders")
            .is_none()
    );
    assert!(
        h.world
            .data
            .work
            .runs_of("booking-api", "send-reminders")
            .count()
            >= 3,
        "its runs stay listed"
    );
    assert!(problems(&h).is_empty(), "{}", problems(&h));
}

#[test]
fn a_run_can_be_stopped_and_the_question_goes_away_if_it_ends_first() {
    let mut h = Harness::at(jobs_of("shop"));
    let id = h
        .world
        .data
        .work
        .runs_of("shop", "rebuild-search")
        .next()
        .unwrap()
        .id
        .to_string();
    h.press_in(&id, "Stop");
    assert!(h.sent().is_empty());
    assert!(
        h.sees("Stop this run of rebuild-search?")
            && h.sees("Whatever it has done so far stays done"),
        "{}",
        h.text()
    );
    h.press("Stop the run").wait(1);
    assert!(h.sees("stopped by Tóra S."));
    assert!(
        h.button("Run now").unwrap().is_enabled(),
        "nothing is running now"
    );

    // The other way round: the run ends while the question is open.
    let mut h = Harness::at(jobs_of("shop"));
    h.press_in(&id, "Stop");
    h.wait(250);
    assert!(
        h.frame().page.dialog.is_none(),
        "it ended by itself at 16:02"
    );
}

#[test]
fn a_stopped_app_does_not_run_its_jobs_and_says_so() {
    let h = Harness::at(jobs_of("legacy-export"));
    assert!(
        h.sees("The app is stopped, so its jobs do not run"),
        "{}",
        h.text()
    );
    assert!(h.sees("not while the app is stopped"));
    assert!(!h.button("Run now").unwrap().is_enabled());
    assert!(problems(&h).is_empty(), "{}", problems(&h));

    let mut h = Harness::at(Route::app("booking-api"));
    h.press("Stop the app")
        .press_in_dialog("Stop the app")
        .wait(1);
    h.open(jobs_of("booking-api")).wait(130);
    let last = h
        .world
        .data
        .work
        .runs_of("booking-api", "send-reminders")
        .next()
        .unwrap();
    assert_eq!(
        last.state,
        RunState::Skipped {
            why: "the app is stopped".into()
        }
    );
    h.wait(15 * 60);
    let last = h
        .world
        .data
        .work
        .runs_of("booking-api", "send-reminders")
        .next()
        .unwrap();
    assert_eq!(
        last.times, 2,
        "the same thing twice is one entry that counts"
    );
    assert!(h.sees("2 times, last at 16:15"), "{}", h.text());
}

#[test]
fn an_app_with_nothing_deployed_can_have_jobs_but_runs_nothing() {
    let mut h = Harness::at(jobs_of("status-page"));
    assert!(
        h.sees("Nothing is deployed yet, so there is no release to run anything in"),
        "{}",
        h.text()
    );
    let run = h.button("Run").unwrap();
    assert!(!run.is_enabled() && format!("{:?}", run.ready).contains("Nothing is deployed"));
    h.press("New job")
        .type_into("Name", "ping")
        .type_into("Command", "bin/ping")
        .type_into("Schedule", "* * * * *")
        .press("Create job")
        .wait(1);
    assert!(h.sees("once something is deployed"), "{}", h.text());
    assert!(!h.button("Run now").unwrap().is_enabled());
    h.wait(70);
    let last = h
        .world
        .data
        .work
        .runs_of("status-page", "ping")
        .next()
        .unwrap();
    assert_eq!(
        last.state,
        RunState::Skipped {
            why: "nothing is deployed yet".into()
        }
    );
    assert!(problems(&h).is_empty(), "{}", problems(&h));
}

#[test]
fn a_run_missed_while_its_server_was_silent_is_made_up_for_when_it_is_back() {
    let mut h = Harness::at(jobs_of("intranet"));
    h.happen(Scenario::NodeStopsReporting("win-1".into()))
        .wait(130);
    let last = h
        .world
        .data
        .work
        .runs_of("intranet", "sync-directory")
        .next()
        .unwrap()
        .clone();
    assert!(
        matches!(&last.state, RunState::Missed { why } if why.contains("win-1 is not reporting")),
        "{last:?}"
    );
    let text = h.text();
    assert!(
        text.contains("missed") && text.contains("no server could take it"),
        "{text}"
    );
    assert!(
        text.contains("as soon as a server can take it"),
        "it is owed: {text}"
    );

    h.happen(Scenario::NodeReturns("win-1".into())).wait(3);
    let newest = h
        .world
        .data
        .work
        .runs_of("intranet", "sync-directory")
        .next()
        .unwrap();
    assert_eq!(
        (newest.trigger, newest.state.clone()),
        (Trigger::CatchUp, RunState::Running)
    );
    assert!(h.sees("catching up"), "{}", h.text());
    assert!(problems(&h).is_empty(), "{}", problems(&h));
    // Made up for once, not again and again.
    h.wait(200);
    let made_up = h
        .world
        .data
        .work
        .runs_of("intranet", "sync-directory")
        .filter(|run| run.trigger == Trigger::CatchUp)
        .count();
    assert_eq!(made_up, 1);
}

#[test]
fn a_missed_run_that_is_not_to_be_made_up_for_is_left_out() {
    // send-reminders does not catch up. With every server silent, 16:00 is missed.
    let mut h = Harness::at(jobs_of("booking-api"));
    for node in ["tor-1", "tor-2", "win-1"] {
        h.happen(Scenario::NodeStopsReporting(node.into()));
    }
    h.wait(130);
    let last = h
        .world
        .data
        .work
        .runs_of("booking-api", "send-reminders")
        .next()
        .unwrap()
        .clone();
    assert!(matches!(last.state, RunState::Missed { .. }), "{last:?}");
    for node in ["tor-1", "tor-2", "win-1"] {
        h.happen(Scenario::NodeReturns(node.into()));
    }
    h.wait(30);
    let runs = h
        .world
        .data
        .work
        .runs_of("booking-api", "send-reminders")
        .filter(|run| run.trigger == Trigger::CatchUp)
        .count();
    assert_eq!(runs, 0, "it waits for 16:15");
    assert!(h.sees("16:15"), "{}", h.text());
}

// ---- one-off commands ----

#[test]
fn a_command_runs_once_and_prints_as_it_goes() {
    let mut h = Harness::at(jobs_of("booking-api"));
    assert!(
        h.sees("bin/rails db:migrate:status") && h.sees("Add waitlist"),
        "what Marin ran earlier: {}",
        h.text()
    );
    h.press("Run");
    assert!(h.sent().is_empty());
    assert!(h.sees("Say what to run."));

    h.type_into("Command", "  bin/rake stats  ").press("Run");
    assert_eq!(
        h.sent(),
        vec![Command::Work(Cmd::RunCommand {
            app: "booking-api".into(),
            command: "bin/rake stats".into()
        })]
    );
    h.wait(2);
    let shown = lines(&h);
    assert!(
        shown
            .iter()
            .any(|(_, text)| text == "Started a fresh container of v14 on tor-1."),
        "{shown:?}"
    );
    assert!(
        shown.iter().any(|(_, text)| text == "$ bin/rake stats"),
        "{shown:?}"
    );
    assert!(h.sees("running"));
    h.wait(10);
    assert!(lines(&h).iter().any(|(_, text)| text == "Done."));
    assert!(h.sees("succeeded"));
    // It is on record, with who ran it.
    let entry = &h.world.data.audit[0];
    assert_eq!(
        (entry.action.as_str(), entry.who.as_str()),
        ("run_command", "Tóra S.")
    );
    assert!(problems(&h).is_empty(), "{}", problems(&h));

    h.press("Show output");
    assert!(
        lines(&h)
            .iter()
            .any(|(_, text)| text.contains("Add waitlist")),
        "the earlier command's output: {:?}",
        lines(&h)
    );
}

#[test]
fn a_command_that_fails_says_how_and_one_that_hangs_can_be_stopped() {
    let mut h = Harness::at(jobs_of("shop"));
    h.type_into("Command", "bin/check && exit 2")
        .press("Run")
        .wait(10);
    assert!(
        h.sees("failed, exit 2") && h.sees("The command exited with code 2."),
        "{}",
        h.text()
    );

    h.type_into("Command", "sleep 900").press("Run").wait(25);
    assert!(
        lines(&h)
            .iter()
            .any(|(_, text)| text == "still running, 20 s in"),
        "{:?}",
        lines(&h)
    );
    let id = h.world.data.work.commands[0].id.to_string();
    h.sent();
    h.press_in(&id, "Stop");
    assert!(h.sent().is_empty());
    assert!(
        h.sees("Stop this command?") && h.sees("a migration stopped half way is half done"),
        "{}",
        h.text()
    );
    h.press("Stop the command").wait(1);
    assert!(
        h.sees("stopped by Tóra S.") && h.sees("Stopped by Tóra S."),
        "{}",
        h.text()
    );
    assert!(problems(&h).is_empty(), "{}", problems(&h));
}

#[test]
fn only_so_many_commands_run_at_once_and_one_left_running_is_stopped_after_an_hour() {
    let mut h = Harness::at(jobs_of("shop"));
    for _ in 0..3 {
        h.type_into("Command", "sleep 5000").press("Run").wait(1);
    }
    let run = h.button("Run").unwrap();
    assert!(!run.is_enabled());
    assert!(
        format!("{:?}", run.ready).contains("3 commands are running, which is the most at once")
    );
    // The server says the same to anyone who asks another way.
    h.act(havn_ui_core::screens::jobs::Msg::Command("true".into()).into());
    assert!(!h.button("Run").unwrap().is_enabled());

    h.wait(3_700);
    let mine: Vec<_> = h
        .world
        .data
        .work
        .commands
        .iter()
        .filter(|command| command.app == "shop")
        .collect();
    assert_eq!(mine.len(), 3);
    assert!(
        mine.iter()
            .all(|command| command.state == RunState::TimedOut),
        "{mine:?}"
    );
    assert!(h.sees("timed out"), "{}", h.text());
    assert!(
        lines(&h)
            .iter()
            .any(|(_, text)| text.contains("may run for an hour at most"))
    );
    assert!(h.button("Run").unwrap().is_enabled());
}

#[test]
fn what_belongs_to_a_deleted_app_goes_with_it() {
    let mut h = Harness::at(jobs_of("shop"));
    h.happen(Scenario::ColleagueDeletes("shop".into())).wait(2);
    assert!(h.frame().page.missing);
    let work = &h.world.data.work;
    assert_eq!(work.jobs_of("shop").count(), 0);
    assert!(work.runs.iter().all(|run| run.app != "shop"));
    assert!(
        work.logs.iter().all(|line| line.app != "shop"),
        "its lines went too"
    );
    assert!(work.deploy_setups.iter().all(|setup| setup.app != "shop"));
}

// ---- pressing everything ----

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

#[test]
fn exploring_the_log_pages() {
    let mut sent = std::collections::BTreeSet::new();
    sent.extend(clean("booking-api", &Harness::at(logs_of("booking-api")), 120, 3).commands);
    sent.extend(clean("status-page", &Harness::at(logs_of("status-page")), 40, 3).commands);
    for command in ["read_logs", "export_logs"] {
        assert!(sent.contains(command), "{command} was never sent: {sent:?}");
    }
    for (name, scenario) in [
        (
            "a silent server",
            Scenario::NodeStopsReporting("tor-2".into()),
        ),
        ("no connection", Scenario::ConnectionLost),
        ("an ended session", Scenario::SessionEnds),
    ] {
        let mut h = Harness::at(logs_of("shop"));
        h.happen(scenario).wait(2);
        clean(name, &h, 50, 3);
    }
}

#[test]
fn exploring_the_job_pages() {
    let mut sent = std::collections::BTreeSet::new();
    sent.extend(clean("booking-api", &Harness::at(jobs_of("booking-api")), 150, 4).commands);
    for app in ["shop", "reports", "status-page", "legacy-export"] {
        sent.extend(clean(app, &Harness::at(jobs_of(app)), 80, 3).commands);
    }
    // With a command already going, stopping it is within reach.
    let mut h = Harness::at(jobs_of("docs"));
    h.type_into("Command", "sleep 600").press("Run").wait(1);
    sent.extend(clean("a command running", &h, 60, 3).commands);
    for command in [
        "save_job",
        "pause_job",
        "resume_job",
        "run_job",
        "delete_job",
        "stop_job_run",
        "run_command",
        "stop_command",
    ] {
        assert!(sent.contains(command), "{command} was never sent: {sent:?}");
    }
}

#[test]
fn exploring_the_job_pages_on_a_bad_day() {
    for (name, scenario) in [
        (
            "a silent server",
            Scenario::NodeStopsReporting("win-1".into()),
        ),
        ("no connection", Scenario::ConnectionLost),
        ("an ended session", Scenario::SessionEnds),
    ] {
        let mut h = Harness::at(jobs_of("intranet"));
        h.happen(scenario).wait(2);
        clean(name, &h, 60, 3);
    }
}

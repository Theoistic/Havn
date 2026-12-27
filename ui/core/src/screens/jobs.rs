//! Scheduled jobs and one-off commands of an app.

use havn_types::Timestamp;

use crate::clock::{self, Zone};
use crate::data::apps::App;
use crate::data::work::{
    Cmd, Data, Job, JobField, JobSpec, OneOff, Overlap, Run, RunState, Schedule, Trigger,
};
use crate::data::{Command, Outcome};
use crate::kit::{
    self, Block, Button, Card, Cell, Dialog, Empty, Field, FieldKind, Form, Notice, Page, Row,
    Switch, Table, Text, Tone, facts, text,
};
use crate::route::{AdminTab, AppTab, Route};
use crate::screens::IN_A_SHELL;
use crate::ui::{Cx, View};

/// A job as it is being written, before it is saved.
#[derive(Clone, Debug, PartialEq)]
pub struct Draft {
    pub app: String,
    /// The job being changed; `None` for a new one.
    pub original: Option<String>,
    pub name: String,
    pub command: String,
    pub cron: String,
    pub zone: Zone,
    pub overlap: Overlap,
    /// As typed; checked to be whole numbers when saving.
    pub timeout: String,
    pub retries: String,
    pub alert: bool,
    pub catch_up: bool,
    /// Save was pressed; from then on what is missing is called out.
    pub tried: bool,
    /// What the server said when it refused to save.
    pub refused: Option<String>,
}

impl Draft {
    /// A new job of `app`, its schedule read in `zone`, the installation's.
    fn new(app: &str, zone: Zone) -> Self {
        Self {
            app: app.to_owned(),
            original: None,
            name: String::new(),
            command: String::new(),
            cron: String::new(),
            zone,
            overlap: Overlap::Skip,
            timeout: "30".to_owned(),
            retries: "0".to_owned(),
            alert: true,
            catch_up: false,
            tried: false,
            refused: None,
        }
    }

    fn of(job: &Job) -> Self {
        let spec = &job.spec;
        Self {
            app: job.app.clone(),
            original: Some(spec.name.clone()),
            name: spec.name.clone(),
            command: spec.command.clone(),
            cron: spec.cron.clone(),
            zone: spec.zone,
            overlap: spec.overlap,
            timeout: spec.timeout_minutes.to_string(),
            retries: spec.retries.to_string(),
            alert: spec.alert,
            catch_up: spec.catch_up,
            tried: false,
            refused: None,
        }
    }

    /// The job this draft describes, and what is wrong with it.
    fn read(&self) -> (JobSpec, Vec<(JobField, String)>) {
        let mut problems = Vec::new();
        let mut number = |typed: &str, field: JobField, what: &str| {
            typed.trim().parse::<u32>().unwrap_or_else(|_| {
                problems.push((field, format!("Give {what} as a whole number.")));
                1
            })
        };
        let spec = JobSpec {
            name: self.name.clone(),
            command: self.command.trim().to_owned(),
            cron: self.cron.trim().to_owned(),
            zone: self.zone,
            overlap: self.overlap,
            timeout_minutes: number(&self.timeout, JobField::Timeout, "the minutes"),
            retries: number(&self.retries, JobField::Retries, "the tries"),
            alert: self.alert,
            catch_up: self.catch_up,
        };
        for (field, problem) in spec.problems() {
            if !problems.iter().any(|(known, _)| *known == field) {
                problems.push((field, problem));
            }
        }
        (spec, problems)
    }
}

/// A question that is open on the page.
#[derive(Clone, Debug, PartialEq)]
pub enum Asking {
    Delete(String),
    StopRun(u64),
    StopCommand(u64),
}

#[derive(Clone, Debug, Default)]
pub struct State {
    pub draft: Option<Draft>,
    /// The app the question is about, and the question.
    pub asking: Option<(String, Asking)>,
    /// The one-off command as typed.
    pub command: String,
    /// Run was pressed with nothing to run.
    pub command_tried: bool,
    /// The one-off command whose output is shown.
    pub open: Option<u64>,
}

/// A part of the job editor that is typed into or picked from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Name,
    Command,
    Schedule,
    Zone,
    Overlap,
    Timeout,
    Retries,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    New {
        app: String,
    },
    Edit {
        app: String,
        job: String,
    },
    Typed(Part, String),
    Alert(bool),
    CatchUp(bool),
    Save,
    Close,
    Pause {
        app: String,
        job: String,
        paused: bool,
    },
    RunNow {
        app: String,
        job: String,
    },
    Ask {
        app: String,
        what: Asking,
    },
    Yes,
    No,
    Command(String),
    Run {
        app: String,
    },
    Show(u64),
}

/// The zones a schedule may be read in: the installation's, UTC, and the
/// one the job already has.
fn zones(installation: Zone, current: Zone) -> Vec<Zone> {
    let mut zones = vec![installation];
    for zone in [Zone::Utc, current] {
        if !zones.contains(&zone) {
            zones.push(zone);
        }
    }
    zones
}

pub fn update(state: &mut State, msg: Msg, cx: &mut Cx) {
    match msg {
        Msg::New { app } => state.draft = Some(Draft::new(&app, cx.data.system.installation.zone)),
        Msg::Edit { app, job } => state.draft = cx.data.work.job(&app, &job).map(Draft::of),
        Msg::Typed(part, typed) => {
            let Some(draft) = &mut state.draft else {
                return;
            };
            draft.refused = None;
            match part {
                // Names are lower case with dashes; typing a capital or a space
                // should give that, not an error.
                Part::Name => draft.name = typed.to_lowercase().replace(' ', "-"),
                Part::Command => draft.command = typed,
                Part::Schedule => draft.cron = typed,
                Part::Zone => {
                    let offered = zones(cx.data.system.installation.zone, draft.zone);
                    if let Some(zone) = offered
                        .into_iter()
                        .find(|zone| zone.label().eq_ignore_ascii_case(&typed))
                    {
                        draft.zone = zone;
                    }
                }
                Part::Overlap => {
                    if let Some(overlap) = Overlap::from_key(&typed) {
                        draft.overlap = overlap;
                    }
                }
                Part::Timeout => draft.timeout = typed,
                Part::Retries => draft.retries = typed,
            }
        }
        Msg::Alert(on) => {
            if let Some(draft) = &mut state.draft {
                draft.alert = on;
            }
        }
        Msg::CatchUp(on) => {
            if let Some(draft) = &mut state.draft {
                draft.catch_up = on;
            }
        }
        Msg::Save => {
            let Some(draft) = &mut state.draft else {
                return;
            };
            draft.tried = true;
            let (spec, problems) = draft.read();
            if problems.is_empty() {
                cx.send(Cmd::SaveJob {
                    app: draft.app.clone(),
                    original: draft.original.clone(),
                    spec,
                });
            }
        }
        Msg::Close => state.draft = None,
        Msg::Pause { app, job, paused } => cx.send(Cmd::PauseJob { app, job, paused }),
        Msg::RunNow { app, job } => cx.send(Cmd::RunJob { app, job }),
        Msg::Ask { app, what } => state.asking = Some((app, what)),
        Msg::No => state.asking = None,
        Msg::Yes => {
            if let Some((app, what)) = state.asking.take() {
                cx.send(match what {
                    Asking::Delete(job) => Cmd::DeleteJob { app, job },
                    Asking::StopRun(id) => Cmd::StopRun { id },
                    Asking::StopCommand(id) => Cmd::StopCommand { id },
                });
            }
        }
        Msg::Command(typed) => {
            state.command = typed;
            state.command_tried = false;
        }
        Msg::Run { app } => {
            if state.command.trim().is_empty() {
                state.command_tried = true;
            } else {
                cx.send(Cmd::RunCommand {
                    app,
                    command: state.command.trim().to_owned(),
                });
            }
        }
        Msg::Show(id) => state.open = Some(id),
    }
}

pub fn done(state: &mut State, command: &Command, outcome: &Outcome, cx: &mut Cx) {
    match command {
        Command::Work(Cmd::SaveJob { app, .. }) => {
            let Some(draft) = state.draft.as_mut().filter(|draft| draft.app == *app) else {
                return;
            };
            match outcome {
                Ok(_) => state.draft = None,
                // A name taken meanwhile, a job deleted meanwhile: said at the form.
                Err(refusal) => draft.refused = Some(refusal.message.clone()),
            }
        }
        Command::Work(Cmd::RunCommand { app, command })
            if outcome.is_ok() && state.command.trim() == command =>
        {
            state.command.clear();
            // Show the output of what was just started.
            state.open = cx
                .data
                .work
                .commands
                .iter()
                .find(|known| known.app == *app)
                .map(|known| known.id);
        }
        _ => {}
    }
}

pub fn view(state: &State, name: &str, v: &View) -> Page {
    let data = v.data;
    let Some(app) = data.app(name) else {
        return super::missing("app", name, ("Apps", Route::Apps));
    };
    let draft = state.draft.as_ref().filter(|draft| draft.app == name);
    let mut page = super::app_page(name, AppTab::Jobs).summary(format!(
        "What {name} does by the clock, and commands run once. Each runs in a fresh container of the live release."
    ));
    if draft.is_none() {
        page = page.action(
            Button::new(
                "New job",
                Msg::New {
                    app: name.to_owned(),
                },
            )
            .primary(),
        );
    }
    if app.live.is_none() {
        page = page.notice(Notice::new(
            Tone::Info,
            "Nothing is deployed yet, so there is no release to run anything in. Jobs can be made now; they start running with the first release.",
        ));
    } else if app.stopped {
        page = page.notice(Notice::new(
            Tone::Warn,
            Text::new()
                .toned(Tone::Warn, "The app is stopped, so its jobs do not run. ")
                .and("They pick up at their next time once it is started. Runs that were due meanwhile are not made up. A command can still be run once."),
        ));
    }
    if let Some(draft) = draft {
        page = page.with(editor(draft, v));
    }

    page.with(jobs(app, v))
        .with(Block::Columns {
            wide: vec![runs(app, v)],
            side: vec![good_to_know()],
        })
        .with(commands(state, app, v))
        .dialog(dialog(state, app, v))
}

// ---- scheduled jobs ----

fn zone_label(zone: Zone) -> String {
    zone.label()
}

/// The next few times a schedule comes, written in its own zone.
fn upcoming(schedule: &Schedule, zone: Zone, now: Timestamp) -> Vec<String> {
    let clock = clock::Clock {
        zone,
        twelve_hour: false,
    };
    let mut times = Vec::new();
    let mut after = now;
    for _ in 0..3 {
        let Some(next) = schedule.next_after(after, zone) else {
            break;
        };
        times.push(clock.stamp(next));
        after = next;
    }
    times
}

fn editor(draft: &Draft, v: &View) -> Block {
    let (spec, problems) = draft.read();
    // Nothing is called out before Save was pressed, except what was typed.
    let problem = |field: JobField, typed: &str| {
        problems
            .iter()
            .find(|(known, _)| *known == field)
            .filter(|_| draft.tried || !typed.is_empty())
            .map(|(_, problem)| problem.clone())
    };
    let sending =
        v.sending(|c| matches!(c, Command::Work(Cmd::SaveJob { app, .. }) if *app == draft.app));
    let schedule = Schedule::parse(&draft.cron).ok();
    let reads = match &schedule {
        Some(schedule) => {
            let times = upcoming(schedule, draft.zone, v.now());
            if times.is_empty() {
                format!("{}. That names no time in the coming five years.", schedule.words())
            } else {
                format!("{}. Next: {}.", schedule.words(), times.join("; "))
            }
        }
        None => "Five parts: minute, hour, day of month, month, day of week. 0 3 * * * is every night at 03:00.".to_owned(),
    };
    let installation = v.data.system.installation.zone;

    let mut card = Card::new(match &draft.original {
        Some(name) => format!("Change {name}"),
        None => "New job".to_owned(),
    });
    if let Some(refused) = &draft.refused {
        card = card.with(Notice::new(Tone::Bad, refused.clone()));
    }
    if let Some(warning) = spec.warning(v.now()).filter(|_| problems.is_empty()) {
        card = card.with(Notice::new(Tone::Warn, warning));
    }
    card.with(Form {
        fields: vec![
            Field::new("Name", draft.name.clone(), |typed| Msg::Typed(Part::Name, typed).into())
                .placeholder("nightly-export")
                .help("Lower-case letters, digits and dashes.")
                .error(problem(JobField::Name, &draft.name)),
            Field::new("Command", draft.command.clone(), |typed| Msg::Typed(Part::Command, typed).into())
                .placeholder("bin/export --yesterday")
                .help(format!("In a fresh container of the live release. {IN_A_SHELL}"))
                .error(problem(JobField::Command, &draft.command)),
            Field::new("Schedule", draft.cron.clone(), |typed| Msg::Typed(Part::Schedule, typed).into())
                .placeholder("0 3 * * *")
                .help(reads)
                .error(problem(JobField::Schedule, &draft.cron)),
            Field::new("Time zone", draft.zone.label().to_lowercase(), |typed| Msg::Typed(Part::Zone, typed).into())
                .select(zones(installation, draft.zone).into_iter().map(|zone| {
                    let label = if zone == installation { format!("{} (the installation's)", zone.label()) } else { zone.label() };
                    (zone.label().to_lowercase(), label)
                }))
                .help("The clock the schedule is read by. In UTC no night has an hour twice or not at all."),
            Field::new("If the last run is still going", draft.overlap.key(), |typed| Msg::Typed(Part::Overlap, typed).into())
                .select(Overlap::ALL.map(|overlap| (overlap.key(), overlap.label()))),
            Field::new("Stop a run after (minutes)", draft.timeout.clone(), |typed| Msg::Typed(Part::Timeout, typed).into())
                .kind(FieldKind::Number)
                .help("A run still going then is stopped and counts as failed.")
                .error(problem(JobField::Timeout, &draft.timeout)),
            Field::new("Try again after a failure (times)", draft.retries.clone(), |typed| Msg::Typed(Part::Retries, typed).into())
                .kind(FieldKind::Number)
                .help("Straight away, up to this many times. 0 for never.")
                .error(problem(JobField::Retries, &draft.retries)),
        ],
        submit: Button::send(if draft.original.is_some() { "Save job" } else { "Create job" }, Msg::Save)
            .primary()
            .busy_if(sending),
        cancel: Some(Button::new("Cancel", Msg::Close).quiet()),
        note: None,
    })
    .with(Switch {
        on: draft.alert,
        button: Button::new("Alert when a run fails for good", Msg::Alert(!draft.alert)),
        note: Some(Text::new().muted("After its tries are used up. A run that is skipped raises nothing.")),
    })
    .with(Switch {
        on: draft.catch_up,
        button: Button::new("Make up for a missed run", Msg::CatchUp(!draft.catch_up)),
        note: Some(Text::new().muted(
            "A run that could not start, because no server could take it or Havn was not running, is run once as soon as it can. Off: it is left out.",
        )),
    })
    .into()
}

fn state_text(state: &RunState) -> Text {
    let tone = match state {
        RunState::Running => Tone::Info,
        RunState::Succeeded => Tone::Good,
        RunState::Failed { .. } | RunState::TimedOut | RunState::Missed { .. } => Tone::Bad,
        RunState::Stopped { .. } | RunState::Skipped { .. } | RunState::Lost { .. } => Tone::Warn,
    };
    Text::new().toned(tone, state.label())
}

fn lasted(started: Timestamp, ended: Option<Timestamp>, v: &View) -> String {
    let secs = ended.unwrap_or(v.now()).duration_since(started).as_secs();
    if ended.is_some() {
        clock::span(secs)
    } else {
        format!("{} so far", clock::span(secs))
    }
}

fn jobs(app: &App, v: &View) -> Block {
    let work = &v.data.work;
    let name = &app.name;
    let rows = work.jobs_of(name).map(|job| {
        let spec = &job.spec;
        let schedule = Schedule::parse(&spec.cron).ok();
        let last = work.own_runs(job).next();
        let going = work.runs_of(name, &spec.name).any(|run| run.state.is_running());
        let next = if job.paused {
            Text::new().toned(Tone::Warn, "Paused").muted(format!(" by {}", job.by))
        } else if app.live.is_none() {
            Text::new().muted("once something is deployed")
        } else if app.stopped {
            Text::new().muted("not while the app is stopped")
        } else if job.waiting {
            Text::new().toned(Tone::Info, "when the run before it ends")
        } else if job.owed {
            Text::new().toned(Tone::Warn, "as soon as a server can take it")
        } else {
            match job.next {
                Some(next) => text(format!(
                    "{}, in {}",
                    v.at(next),
                    clock::span(next.duration_since(v.now()).as_secs().max(1))
                )),
                None => Text::new().toned(Tone::Warn, "never: the schedule names no time"),
            }
        };
        let sending = |test: fn(&Cmd) -> bool| {
            v.sending(|c| matches!(c, Command::Work(cmd) if test(cmd) && cmd_job(cmd) == Some((name.as_str(), spec.name.as_str()))))
        };
        let of = || (name.clone(), spec.name.clone());
        Row::new(spec.name.clone())
            .cell(Cell::Lines(vec![Text::new().strong(spec.name.clone()), Text::new().mono(spec.command.clone())]))
            .cell(Cell::Lines(vec![
                text(format!(
                    "{}, {} time",
                    schedule.map_or("Not a schedule".to_owned(), |schedule| schedule.words()),
                    zone_label(spec.zone)
                )),
                Text::new().mono(spec.cron.clone()),
            ]))
            .cell(next)
            .cell(match last {
                Some(run) => Cell::Lines(vec![state_text(&run.state), Text::new().muted(run_when(run, v))]),
                None => Cell::Text(Text::new().muted("has not run yet")),
            })
            .cell(vec![
                Button::send("Run now", Msg::RunNow { app: of().0, job: of().1 })
                    .busy_if(sending(|cmd| matches!(cmd, Cmd::RunJob { .. })))
                    .unless(app.live.is_none(), "Nothing is deployed, so there is no release to run it in.")
                    .unless(app.stopped, "The app is stopped. Start it first.")
                    .unless(
                        going && spec.overlap == Overlap::Skip,
                        "It is running now, and this job does not run twice at once. Stop that run or wait for it.",
                    ),
                Button::send(
                    if job.paused { "Resume" } else { "Pause" },
                    Msg::Pause {
                        app: of().0,
                        job: of().1,
                        paused: !job.paused,
                    },
                )
                .busy_if(sending(|cmd| matches!(cmd, Cmd::PauseJob { .. }))),
                Button::new("Change", Msg::Edit { app: of().0, job: of().1 }),
                Button::new(
                    "Delete",
                    Msg::Ask {
                        app: of().0,
                        what: Asking::Delete(of().1),
                    },
                )
                .quiet(),
            ])
    });

    Card::new("Scheduled jobs")
        .with(
            Table::new(["Job", "Runs", "Next", "Last run", ""]).rows(rows).empty(
                Empty::new(
                    "No scheduled jobs",
                    Text::new().and("A job is a command and a time: a nightly export, a clean-up every hour. Make one here."),
                )
                .action(Button::new("Make the first job", Msg::New { app: name.clone() })),
            ),
        )
        .into()
}

/// The app and job a command is about, for the commands that name one.
fn cmd_job(cmd: &Cmd) -> Option<(&str, &str)> {
    match cmd {
        Cmd::PauseJob { app, job, .. } | Cmd::RunJob { app, job } | Cmd::DeleteJob { app, job } => {
            Some((app, job))
        }
        _ => None,
    }
}

/// When a run was, and for how long or how often.
fn run_when(run: &Run, v: &View) -> String {
    match &run.state {
        RunState::Skipped { .. } | RunState::Missed { .. } if run.times > 1 => {
            format!(
                "{} times, last at {}",
                run.times,
                v.at(run.ended.unwrap_or(run.started))
            )
        }
        RunState::Skipped { .. } | RunState::Missed { .. } => v.at(run.started),
        _ => format!(
            "{}, {}",
            v.at(run.started),
            lasted(run.started, run.ended, v)
        ),
    }
}

fn runs(app: &App, v: &View) -> Block {
    const SHOWN: usize = 12;
    let name = &app.name;
    let all: Vec<&Run> = v
        .data
        .work
        .runs
        .iter()
        .filter(|run| run.app == *name)
        .collect();
    let rows = all.iter().take(SHOWN).map(|run| {
        let why = match &run.state {
            RunState::Skipped { why } | RunState::Missed { why } | RunState::Lost { why } => {
                text(why.clone())
            }
            _ => {
                let mut said = vec![run.trigger.label().to_owned()];
                if run.trigger == Trigger::Manual && !run.by.is_empty() {
                    said.push(format!("by {}", run.by));
                }
                if run.attempt > 1 {
                    said.push(format!("try {}", run.attempt));
                }
                if !run.node.is_empty() {
                    said.push(format!("on {}", run.node));
                }
                Text::new().muted(said.join(", "))
            }
        };
        let stop = if run.state.is_running() {
            vec![
                Button::new(
                    "Stop",
                    Msg::Ask {
                        app: name.clone(),
                        what: Asking::StopRun(run.id),
                    },
                )
                .danger(),
            ]
        } else {
            Vec::new()
        };
        Row::new(run.id.to_string())
            .cell(Text::new().mono(run.job.clone()))
            .cell(run_when(run, v))
            .cell(state_text(&run.state))
            .cell(why)
            .cell(stop)
    });
    let mut card = Card::new("Runs").with(
        Table::new(["Job", "When", "How it went", "Why", ""])
            .rows(rows)
            .empty(Empty::new(
                "Nothing has run yet",
                text("Runs show up here as they start, the newest first."),
            )),
    );
    if all.len() > SHOWN {
        card = card.with(Text::new().muted(format!("The newest {SHOWN} of {}.", all.len())));
    }
    card.into()
}

fn good_to_know() -> Block {
    Card::new("Good to know")
        .with(facts([
            (
                "Clock changes",
                text("On the night the clocks go forward, an hour does not come, and a job set inside it does not run. On the night they go back, an hour comes twice, and a job set inside it runs twice. A job read in UTC has neither."),
            ),
            (
                "A failed run",
                text("Is tried again as often as the job says, then counts as failed and can raise an alert. The next time on the schedule runs as usual."),
            ),
            (
                "On record",
                Text::new().and("Every run by hand, every change and every command is in the ").link("audit log", Route::Admin(AdminTab::Audit)).and(", with who did it."),
            ),
        ]))
        .into()
}

// ---- one-off commands ----

fn commands(state: &State, app: &App, v: &View) -> Block {
    let work = &v.data.work;
    let name = &app.name;
    let all: Vec<&OneOff> = work
        .commands
        .iter()
        .filter(|command| command.app == *name)
        .collect();
    let going = all
        .iter()
        .filter(|command| command.state.is_running())
        .count();
    let sending =
        v.sending(|c| matches!(c, Command::Work(Cmd::RunCommand { app, .. }) if app == name));

    let mut card = Card::new("Run a command once")
        .aside(Text::new().muted("In its own container, beside the ones that serve"))
        .with(Form {
            fields: vec![
                Field::new("Command", state.command.clone(), |typed| Msg::Command(typed).into())
                    .placeholder("bin/rails db:migrate:status")
                    .help(format!("In a fresh container of the live release, with nothing from the containers that serve. {IN_A_SHELL}"))
                    .error(state.command_tried.then(|| "Say what to run.".to_owned())),
            ],
            submit: Button::send("Run", Msg::Run { app: name.clone() })
                .primary()
                .busy_if(sending)
                .unless(app.live.is_none(), "Nothing is deployed, so there is no release to run it in.")
                .unless(
                    going >= Data::COMMANDS_AT_ONCE,
                    format!("{going} commands are running, which is the most at once. Stop one or wait."),
                ),
            cancel: None,
            note: Some(
                Text::new()
                    .and("A command keeps running when this page is closed. It is stopped from the list below. One still going after an hour is stopped by Havn."),
            ),
        });

    // The output shown: what was asked for, else what is running, else the newest.
    let open = state
        .open
        .and_then(|id| all.iter().find(|command| command.id == id))
        .or_else(|| all.iter().find(|command| command.state.is_running()))
        .or(all.first())
        .copied();

    let rows = all.iter().take(8).map(|command| {
        let mut buttons = Vec::new();
        if open.is_none_or(|open| open.id != command.id) {
            buttons.push(Button::new("Show output", Msg::Show(command.id)));
        }
        if command.state.is_running() {
            buttons.push(
                Button::new(
                    "Stop",
                    Msg::Ask {
                        app: name.clone(),
                        what: Asking::StopCommand(command.id),
                    },
                )
                .danger(),
            );
        }
        Row::new(command.id.to_string())
            .cell(Cell::Lines(vec![
                Text::new().mono(command.command.clone()),
                Text::new().muted(format!(
                    "number {}, in v{} on {}",
                    command.id, command.release, command.node
                )),
            ]))
            .cell(command.by.clone())
            .cell(format!(
                "{}, {}",
                v.at(command.started),
                lasted(command.started, command.ended, v)
            ))
            .cell(state_text(&command.state))
            .cell(buttons)
    });
    card = card.with(
        Table::new(["Command", "By", "When", "How it went", ""])
            .rows(rows)
            .empty(Empty::new(
                "No commands run yet",
                text("The last few stay listed here, with what they printed."),
            )),
    );

    if let Some(open) = open {
        card = card.with(Text::new().strong("Output of ").mono(open.command.clone()));
        if open.dropped > 0 {
            card = card.with(Text::new().muted(format!(
                "Only the end of a long output is kept. Lines left out before this: {}.",
                open.dropped
            )));
        }
        card = card.with(Block::Log(
            open.output
                .iter()
                .map(|line| kit::LogLine {
                    time: v.clock().time_s(line.at),
                    source: format!("run {}", open.id),
                    tone: if line.is_error {
                        Tone::Bad
                    } else {
                        Tone::Plain
                    },
                    text: line.text.clone(),
                })
                .collect(),
        ));
    }
    card.into()
}

fn dialog(state: &State, app: &App, v: &View) -> Option<Dialog> {
    let (asked_app, what) = state.asking.as_ref()?;
    if *asked_app != app.name {
        return None;
    }
    let work = &v.data.work;
    Some(match what {
        Asking::Delete(name) => {
            // Deleted by someone else meanwhile: there is nothing to ask.
            let job = work.job(&app.name, name)?;
            let going = work
                .runs_of(&app.name, name)
                .any(|run| run.state.is_running());
            Dialog {
                title: format!("Delete the job {name}?"),
                body: vec![facts([
                    (
                        "Gone",
                        text(format!(
                            "Its schedule and settings. It ran: {}.",
                            Schedule::parse(&job.spec.cron)
                                .map_or(job.spec.cron.clone(), |s| s.words().to_lowercase())
                        )),
                    ),
                    (
                        "Kept",
                        text("The record of its past runs, and its entries in the audit log."),
                    ),
                    (
                        "Not stopped",
                        text(if going {
                            "The run that is going now. It finishes, or is stopped from the list of runs."
                        } else {
                            "Nothing: it is not running now."
                        }),
                    ),
                ])],
                confirm: Button::send("Delete the job", Msg::Yes).danger(),
                cancel: Button::new("Keep it", Msg::No),
            }
        }
        Asking::StopRun(id) => {
            // Ended by itself while the question was open: nothing to stop.
            let run = work
                .runs
                .iter()
                .find(|run| run.id == *id && run.state.is_running())?;
            Dialog {
                title: format!("Stop this run of {}?", run.job),
                body: vec![text(format!(
                    "It has run for {}. It gets the signal to stop, and is killed if it has not ended within the app's time to stop. Whatever it has done so far stays done, and it is not tried again. The job's next time on the schedule is not affected.",
                    lasted(run.started, None, v).trim_end_matches(" so far")
                ))
                .into()],
                confirm: Button::send("Stop the run", Msg::Yes).danger(),
                cancel: Button::new("Let it run", Msg::No),
            }
        }
        Asking::StopCommand(id) => {
            let command = work
                .command(*id)
                .filter(|command| command.state.is_running())?;
            Dialog {
                title: "Stop this command?".to_owned(),
                body: vec![
                    Text::new().mono(command.command.clone()).into(),
                    text("It gets the signal to stop, and is killed if it has not ended within the app's time to stop. Whatever it had changed stays changed: a migration stopped half way is half done.").into(),
                ],
                confirm: Button::send("Stop the command", Msg::Yes).danger(),
                cancel: Button::new("Let it run", Msg::No),
            }
        }
    })
}

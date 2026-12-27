//! How many replicas of each process may run, and how large they are.

use havn_types::ByteSize;

use super::{Asking, Msg, State, cancel};
use crate::data::apps::{App, MOST_REPLICAS, Process};
use crate::data::config::{AppConfig, Cmd};
use crate::data::deploys::stop_first::takes_over;
use crate::data::{Command, Snapshot};
use crate::format;
use crate::kit::{
    Block, Button, Card, Dialog, Field, FieldKind, Form, Notice, Row, Switch, Table, Text, Tone,
    text,
};
use crate::ui::View;

const MIB: u64 = 1024 * 1024;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProcessDraft {
    pub app: String,
    pub process: String,
    pub min: String,
    pub max: String,
    pub cpu: String,
    pub memory: String,
    pub refused: Option<String>,
    /// What the four fields held when the form was opened.
    pub was: [String; 4],
}

/// Bounds and limits as numbers, once everything typed makes sense.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Limits {
    pub min: u32,
    pub max: u32,
    pub cpu_millis: u32,
    pub memory_mib: u64,
}

/// Reads a process form. The errors are per field: fewest, most, CPU, memory.
pub(super) fn read_process(
    draft: &ProcessDraft,
    data: &Snapshot,
) -> Result<Limits, [Option<String>; 4]> {
    let most_cores = data.cluster.most_cores();
    let most_memory = data.cluster.most_memory().bytes() / MIB;
    let whole = |typed: &str| {
        typed
            .trim()
            .parse::<u32>()
            .map_err(|_| "A whole number.".to_owned())
    };

    let min = whole(&draft.min).and_then(|min| {
        if min < 1 {
            Err("At least 1. To run nothing, stop the app.".to_owned())
        } else {
            Ok(min)
        }
    });
    let max = whole(&draft.max).and_then(|max| match &min {
        Ok(min) if max < *min => Err(format!("Not below the fewest, {min}.")),
        _ if max > MOST_REPLICAS => Err(format!("At most {MOST_REPLICAS}.")),
        _ => Ok(max),
    });
    let cpu = match draft.cpu.trim().parse::<f64>() {
        Ok(cores) if cores.is_finite() && cores >= 0.05 && cores <= f64::from(most_cores) => {
            Ok((cores * 1_000.0).round() as u32)
        }
        _ => Err(format!(
            "A number of cores from 0.05 to {most_cores}, such as 0.5. No server has more."
        )),
    };
    let memory = match draft.memory.trim().parse::<u64>() {
        Ok(mib) if (32..=most_memory).contains(&mib) => Ok(mib),
        _ => Err(format!(
            "A whole number of MiB from 32 to {most_memory}. No server has more."
        )),
    };
    match (min, max, cpu, memory) {
        (Ok(min), Ok(max), Ok(cpu_millis), Ok(memory_mib)) => Ok(Limits {
            min,
            max,
            cpu_millis,
            memory_mib,
        }),
        (min, max, cpu, memory) => Err([min.err(), max.err(), cpu.err(), memory.err()]),
    }
}

/// A process's bounds and limits as the form shows them: fewest, most,
/// cores, MiB.
pub(super) fn process_fields(process: &Process) -> [String; 4] {
    [
        process.min.to_string(),
        process.max.to_string(),
        format::cores(process.cpu),
        (process.memory.bytes() / MIB).to_string(),
    ]
}

fn same_limits(limits: Limits, process: &Process) -> bool {
    limits.min == process.min
        && limits.max == process.max
        && limits.cpu_millis == (process.cpu * 1_000.0).round() as u32
        && limits.memory_mib * MIB == process.memory.bytes()
}

/// What saving `limits` does to what runs right now, if anything that a
/// person should agree to first.
pub(super) fn consequences(
    limits: Limits,
    app: &App,
    process: &Process,
    data: &Snapshot,
) -> Vec<Text> {
    let mut lines = Vec::new();
    if !app.runs() {
        return lines;
    }
    let name = &process.name;
    if process.replicas > limits.max {
        let over = process.replicas - limits.max;
        lines.push(Text::new().toned(Tone::Warn, format!("{over} of its {} replicas stop at once, ", process.replicas)).and(
            "after finishing the requests they have. A most below what runs takes effect immediately.",
        ));
    }
    if process.replicas < limits.min {
        let under = limits.min - process.replicas;
        lines.push(text(format!(
            "{under} more {} started at once: {name} runs {} now, and the fewest becomes {}.",
            if under == 1 {
                "replica is"
            } else {
                "replicas are"
            },
            process.replicas,
            limits.min
        )));
    }
    let used = data
        .cluster
        .of_process(&app.name, name)
        .filter_map(|container| container.memory.last())
        .fold(0.0, f64::max);
    if (limits.memory_mib * MIB) as f64 <= used {
        lines.push(
            Text::new()
                .toned(Tone::Warn, format!("{name} uses up to {} right now. ", format::bytes(ByteSize(used as u64))))
                .and(format!(
                    "With a limit of {} its replicas are killed as soon as they reach it, and started again, over and over.",
                    format::bytes(ByteSize(limits.memory_mib * MIB))
                )),
        );
    }
    lines
}

pub(super) fn scaling(state: &State, app: &App, config: &AppConfig, v: &View) -> Block {
    let name = app.name.as_str();
    let mut card = Card::new("Replicas and limits").aside(
        Text::new().muted("The bounds hold for people, for the advisor and for agents alike"),
    );
    let rows = app.processes.iter().map(|process| {
        let editing = state
            .process
            .as_ref()
            .is_some_and(|draft| draft.app == name && draft.process == process.name);
        Row::new(process.name.clone())
            .cell(Text::new().mono(process.name.clone()))
            .cell(if app.stopped {
                Text::new().muted("stopped")
            } else {
                text(format!("{} now", process.replicas))
            })
            .cell(format!("{} to {}", process.min, process.max))
            .cell(format!(
                "{} cores, {}",
                format::cores(process.cpu),
                format::bytes(process.memory)
            ))
            .cell(
                Button::new(
                    "Change",
                    Msg::EditProcess {
                        app: name.to_owned(),
                        process: process.name.clone(),
                    },
                )
                .unless(editing, "The form is open below."),
            )
    });
    card = card
        .with(Table::new(["Process", "Replicas", "Fewest to most", "Each replica", ""]).rows(rows));

    if let Some(draft) = state.process.as_ref().filter(|draft| draft.app == name)
        && let Some(process) = app.process(&draft.process)
    {
        card = card.with(process_form(draft, app, process, v));
    }

    // The engine has no advisor that acts, so it gets no switch for one.
    if v.data.capabilities.server {
        return card
            .with(
                Text::new().muted(
                    "The advisor only suggests; a person applies its advice under Attention.",
                ),
            )
            .into();
    }
    for process in &app.processes {
        let on = config.advisor_applies.contains(&process.name);
        let sending = v.sending(|command| {
            matches!(command, Command::Config(Cmd::SetAdvisorApplies { app: a, process: p, .. }) if a == name && *p == process.name)
        });
        card = card.with(Switch {
            on,
            button: Button::send(
                format!("{}: the advisor applies its advice by itself", process.name),
                Msg::AdvisorApplies {
                    app: name.to_owned(),
                    process: process.name.clone(),
                    on: !on,
                },
            )
            .busy_if(sending),
            note: Some(Text::new().muted(if on {
                format!(
                    "On. It changes replicas between {} and {}, at most once every 10 minutes. Each change is in the audit log and can be undone under Attention, Past advice.",
                    process.min, process.max
                )
            } else {
                "Off. The advisor only suggests; a person applies.".to_owned()
            })),
        });
    }
    card.into()
}

fn process_form(draft: &ProcessDraft, app: &App, process: &Process, v: &View) -> Block {
    let read = read_process(draft, v.data);
    let errors = read.as_ref().err().cloned().unwrap_or_default();
    let [min_error, max_error, cpu_error, memory_error] = errors;
    let sending = v.sending(|command| matches!(command, Command::Config(Cmd::SetProcess { app: a, .. }) if *a == app.name));
    let deploying = v.data.active_deploy(&app.name).is_some();
    let runs = app.runs();

    let submit = match &read {
        Ok(limits) => {
            let changes_limits = limits.cpu_millis != (process.cpu * 1_000.0).round() as u32
                || limits.memory_mib * MIB != process.memory.bytes();
            let releases = changes_limits && runs;
            let frozen = crate::screens::freeze(v).map(|(window, until)| {
                format!("Deploys are frozen until {until}: {window}. The bounds can change now.")
            });
            let asks = !consequences(*limits, app, process, v.data).is_empty();
            let button = if asks {
                Button::new(
                    "Save",
                    Msg::Ask {
                        app: app.name.clone(),
                        what: Asking::Process,
                    },
                )
            } else {
                Button::send("Save", Msg::SendProcess)
            };
            button
                .unless(same_limits(*limits, process), "Nothing is changed yet.")
                .unless(
                    changes_limits && deploying,
                    format!("A deploy of {} is running. Limits can change once it is done; the bounds can change now.", app.name),
                )
                .blocked_by(frozen.filter(|_| releases))
        }
        Err(_) => {
            Button::send("Save", Msg::SendProcess).unless(true, "Fix what is marked above first.")
        }
    };

    let mut blocks = Vec::new();
    if let Some(refused) = &draft.refused {
        blocks.push(Notice::new(Tone::Bad, refused.clone()).into());
    }
    // Two people never overwrite each other in silence, here either.
    if process_fields(process) != draft.was {
        blocks.push(
            Notice::new(
                Tone::Warn,
                Text::new()
                    .toned(Tone::Warn, format!("{} was changed by someone else while this form was open. ", process.name))
                    .and(format!(
                        "It is now {} to {} replicas, {} cores and {} each. Saving puts what is typed here in its place.",
                        process.min,
                        process.max,
                        format::cores(process.cpu),
                        format::bytes(process.memory)
                    )),
            )
            .into(),
        );
    }
    blocks.push(
        Form {
            fields: vec![
                Field::new("Fewest replicas", draft.min.clone(), |typed| {
                    Msg::Min(typed).into()
                })
                .kind(FieldKind::Number)
                .error(min_error),
                Field::new("Most replicas", draft.max.clone(), |typed| {
                    Msg::Max(typed).into()
                })
                .kind(FieldKind::Number)
                .error(max_error),
                Field::new(
                    "CPU for each replica, in cores",
                    draft.cpu.clone(),
                    |typed| Msg::Cpu(typed).into(),
                )
                .help("0.5 is half a core.")
                .error(cpu_error),
                Field::new(
                    "Memory for each replica, in MiB",
                    draft.memory.clone(),
                    |typed| Msg::Memory(typed).into(),
                )
                .kind(FieldKind::Number)
                .help("1024 MiB is 1 GiB. A replica that reaches it is killed and started again.")
                .error(memory_error),
            ],
            submit: submit.primary().busy_if(sending),
            cancel: Some(Button::new("Cancel", Msg::CancelProcess).quiet()),
            note: Some(text(if runs {
                format!(
                    "Bounds apply at once. New limits need new replicas. {}",
                    takes_over(v.data.config.stops_first(&app.name))
                )
            } else {
                "The app is not running, so this applies when it next starts.".to_owned()
            })),
        }
        .into(),
    );
    Card::new(format!("Change {}", process.name))
        .with_all(blocks)
        .into()
}

pub(super) fn question(state: &State, app: &App, v: &View) -> Option<Dialog> {
    let draft = state
        .process
        .as_ref()
        .filter(|draft| draft.app == app.name)?;
    let process = app.process(&draft.process)?;
    let limits = read_process(draft, v.data).ok()?;
    let lines = consequences(limits, app, process, v.data);
    Some(Dialog {
        title: format!("Save the new bounds and limits of {}?", process.name),
        body: lines.into_iter().map(Block::Para).collect(),
        confirm: Button::send("Save", Msg::Yes).danger(),
        cancel: cancel(),
    })
}

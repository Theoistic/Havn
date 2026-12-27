//! What an app keeps on disk.

use super::{Asking, Msg, State, cancel};
use crate::data::Command;
use crate::data::apps::App;
use crate::data::cluster::ContainerState;
use crate::data::config::{AppConfig, Cmd, VOLUME_GIB, Volume};
use crate::data::databases::KEPT_AFTER_DELETE_DAYS;
use crate::data::volumes::Backups;
use crate::kit::{
    Block, Button, Card, Cell, Dialog, Empty, Field, FieldKind, Form, Meter, Notice, Row, Table,
    Text, Tone, facts, text,
};
use crate::route::{AppTab, Route};
use crate::screens::{databases::node_link, number, volumes::last_backup};
use crate::ui::View;
use crate::{Pressure, format};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct VolumeDraft {
    pub app: String,
    pub process: String,
    pub mount: String,
    pub size: String,
    pub refused: Option<String>,
}

/// The process a new volume is for: the draft's if it exists, else the first.
pub(super) fn volume_process(app: &App, draft: &VolumeDraft) -> Option<String> {
    app.process(&draft.process)
        .or_else(|| app.processes.first())
        .map(|process| process.name.clone())
}

/// Why the volume form cannot be sent: at the path field, at the size
/// field, and at the button.
pub(super) fn volume_problems(
    draft: &VolumeDraft,
    process: &str,
    config: &AppConfig,
) -> (Option<String>, Option<String>, Option<String>) {
    let (mount, size) = (draft.mount.trim(), draft.size.trim());
    let path = config
        .mount_problem(process, mount)
        .filter(|_| !mount.is_empty());
    let size_problem = number(size, &VOLUME_GIB, "GiB")
        .err()
        .filter(|_| !size.is_empty());
    let button = if mount.is_empty() || size.is_empty() {
        Some("Say where it appears and how large it is first.".to_owned())
    } else if path.is_some() || size_problem.is_some() {
        Some("Fix what is marked above first.".to_owned())
    } else {
        None
    };
    (path, size_problem, button)
}

/// How much of what it is meant to hold is on it.
fn fill(volume: &Volume) -> Cell {
    if volume.lost {
        return Text::new().toned(Tone::Bad, "Lost").into();
    }
    let size = format::bytes(volume.size);
    let (Some(used), Some(ratio)) = (volume.used, volume.fullness()) else {
        return Text::new()
            .muted(format!("not measured yet, of {size}"))
            .into();
    };
    Meter {
        ratio,
        label: format!("{} of {size}", format::bytes(used)),
        tone: Pressure::of(Some(ratio)).tone(),
    }
    .into()
}

/// What a person has to know about the volumes there are.
fn notices(app: &App, config: &AppConfig, v: &View) -> Vec<Notice> {
    let name = app.name.as_str();
    let mut notices = Vec::new();
    for process in &app.processes {
        let volumes: Vec<&Volume> = config.volumes_of(&process.name).collect();
        let Some(first) = volumes.first() else {
            continue;
        };
        let lost = volumes.iter().filter(|volume| volume.lost);
        notices.extend(lost.map(|volume| Notice::new(Tone::Bad, volume.lost_words())));
        let names = volumes.iter().map(|volume| volume.name.as_str());
        let names = names.collect::<Vec<_>>().join(", ");
        if v.data.cluster.nodes.len() > 1 {
            notices.push(Notice::new(
                Tone::Warn,
                Text::new()
                    .toned(
                        Tone::Warn,
                        format!("{name} / {} can only run on {}. ", process.name, first.node),
                    )
                    .and(format!(
                        "What it keeps on {names} is there. If {} stops, the process cannot start elsewhere.",
                        first.node
                    )),
            ));
        }
        let containers = v.data.cluster.of_process(name, &process.name);
        let mut stay = containers.filter(|c| c.state != ContainerState::Stopping);
        let unseen = stay.any(|container| {
            volumes
                .iter()
                .any(|volume| !container.volumes.contains(&volume.name))
        });
        if unseen {
            notices.push(
                Notice::new(
                    Tone::Info,
                    format!(
                        "{} does not see all of its volumes yet. It does from its next restart.",
                        process.name
                    ),
                )
                .action(restart_from_overview(name)),
            );
        }
    }
    let deleted = v.data.config.deleted_volumes.iter();
    for gone in deleted.filter(|gone| gone.app == name) {
        let volume = &gone.volume;
        let notice = if v.data.is_mounted(&volume.name) {
            let so = format!(
                "{} goes with what is on it once no container has it open. {} has, until its next restart.",
                volume.name, volume.process
            );
            Notice::new(Tone::Info, so).action(restart_from_overview(name))
        } else if let Some(why) = &gone.failed {
            Notice::new(Tone::Warn, still_there(&volume.name, why))
        } else {
            Notice::new(Tone::Info, format!("Deleting {}.", volume.name))
        };
        notices.push(notice);
    }
    notices
}

/// A deleted volume the container engine kept, and why.
pub fn still_there(volume: &str, why: &str) -> String {
    format!(
        "{volume} is deleted, and what is on it is still there: {why}. Havn tries again every half minute."
    )
}

fn restart_from_overview(app: &str) -> Button {
    Button::go(
        "Restart it from the overview",
        Route::App(app.to_owned(), AppTab::Overview),
    )
}

pub(super) fn volumes(state: &State, app: &App, config: &AppConfig, v: &View) -> Block {
    let name = app.name.as_str();
    let draft = state.volume.as_ref().filter(|draft| draft.app == name);
    let removing = v.sending(
        |command| matches!(command, Command::Config(Cmd::RemoveVolume { app: a, .. }) if a == name),
    );
    let rows = config.volumes.iter().map(|volume| {
        Row::new(volume.name.clone())
            .cell(Text::new().mono(volume.name.clone()))
            .cell(Text::new().mono(volume.process.clone()))
            .cell(Text::new().mono(volume.mount.clone()))
            .cell(fill(volume))
            .cell(node_link(&volume.node, v))
            .cell(last_backup(&volume.name, v))
            .cell(vec![
                Button::go("Backups", Route::Volume(volume.name.clone())).unless(
                    v.data.volumes.get(&volume.name).is_none(),
                    "It was only just added.",
                ),
                Button::new(
                    "Delete",
                    Msg::Ask {
                        app: name.to_owned(),
                        what: Asking::DeleteVolume(volume.name.clone()),
                    },
                )
                .busy_if(removing),
            ])
    });
    let mut card = Card::new("Volumes")
        .aside(Text::new().muted("Disk that outlives a container"))
        .action(
            Button::new(
                "Add a volume",
                Msg::AddVolume {
                    app: name.to_owned(),
                },
            )
            .unless(draft.is_some(), "The form is open below."),
        );
    for notice in notices(app, config, v) {
        card = card.with(notice);
    }
    card = card.with(
        Table::new([
            "Volume",
            "Process",
            "Appears at",
            "Used",
            "Server",
            "Last backup",
            "",
        ])
            .rows(rows)
            .empty(Empty::new(
                "No volumes",
                text("Everything a container writes is gone when it is replaced. That is right for most apps: keep data in a database or in object storage."),
            )),
    );
    if !config.volumes.is_empty() {
        card = card.with(Text::new().muted(
            "A volume stays when the app is stopped, deployed or rolled back. Every night it is backed up, unless you switch that off. Its size is what it is meant to hold: nothing stops it from growing past that, and Havn sends no alert. For a short while during a deploy, the new container and the old one have the same volume open. Scheduled jobs, one-off commands and the release command do not see it.",
        ));
    }
    if let Some(draft) = draft
        && let Some(process) = volume_process(app, draft)
    {
        card = card.with(form(draft, process, app, config, v));
    }
    card.into()
}

fn form(draft: &VolumeDraft, process: String, app: &App, config: &AppConfig, v: &View) -> Block {
    let (path, size, blocked) = volume_problems(draft, &process, config);
    let sending = v.sending(|command| {
        matches!(command, Command::Config(Cmd::AddVolume { app: a, .. }) if *a == app.name)
    });
    let replicas = app.process(&process).map_or(0, |found| found.replicas);
    let mut card = Card::new("Add a volume");
    if let Some(refused) = &draft.refused {
        card = card.with(Notice::new(Tone::Bad, refused.clone()));
    }
    let processes = app
        .processes
        .iter()
        .map(|found| (found.name.clone(), found.name.clone()));
    card.with(Form {
        fields: vec![
            Field::new("Process", process.clone(), |typed| {
                Msg::VolumeProcess(typed).into()
            })
            .select(processes)
            .help(if replicas > 1 {
                format!("{process} runs {replicas} replicas. All of them have the one volume open, and have to run on the server that holds it.")
            } else {
                "The volume is made on the server this process runs on.".to_owned()
            }),
            Field::new("Appears at", draft.mount.clone(), |typed| {
                Msg::VolumeMount(typed).into()
            })
            .placeholder("/var/lib/data")
            .help("A new volume starts with what the image has in that folder, and with its owner.")
            .error(path),
            Field::new("Size in GiB", draft.size.clone(), |typed| {
                Msg::VolumeSize(typed).into()
            })
            .kind(FieldKind::Number)
            .help("What it is meant to hold. This page compares that with what is used. Nothing stops the volume from growing further, and Havn sends no alert.")
            .error(size),
        ],
        submit: Button::send("Add volume", Msg::SendVolume)
            .primary()
            .busy_if(sending)
            .blocked_by(blocked),
        cancel: Some(Button::new("Cancel", Msg::CancelVolume).quiet()),
        note: Some(text(
            "A volume ties the process to one server. It is backed up every night, unless you switch that off. During a deploy the new container and the old one have it open at the same time for a short while. For a program that cannot share its files, turn on Stop the old containers first under Deploy.",
        )),
    })
    .into()
}

/// What is left of a deleted volume.
fn kept(volume: &str, v: &View) -> Text {
    let held = v.data.volumes.get(volume);
    match held.and_then(Backups::newest) {
        Some(newest) => text(format!(
            "Its backups, for {KEPT_AFTER_DELETE_DAYS} days. The newest is from {}. They can be restored into another volume.",
            v.at(newest.at)
        )),
        None => Text::new().toned(
            Tone::Bad,
            "Nothing: it has no finished backup to restore from.",
        ),
    }
}

pub(super) fn question(volume: &str, config: &AppConfig, v: &View) -> Option<Dialog> {
    let found: &Volume = config.volumes.iter().find(|known| known.name == volume)?;
    if let Some(why) = v.data.only_on_record(found) {
        return Some(Dialog {
            title: format!("Take {volume} off the record?"),
            body: vec![facts([(
                "What was on it",
                text(format!("{why} {} starts again without it.", found.process)),
            )])],
            confirm: Button::send("Take it off the record", Msg::Yes).danger(),
            cancel: cancel(),
        });
    }
    Some(Dialog {
        title: format!("Delete the volume {volume}?"),
        body: vec![facts([
            (
                "Gone for good",
                Text::new()
                    .toned(
                        Tone::Bad,
                        match found.used {
                            Some(used) => {
                                format!("{} of data on {}. ", format::bytes(used), found.node)
                            }
                            None => format!("Whatever is on it on {}. ", found.node),
                        },
                    )
                    .and("There is no undo."),
            ),
            ("Kept", kept(volume, v)),
            (
                "The process",
                text(if v.data.is_mounted(volume) {
                    format!(
                        "{} has it open until its next restart, and only then is it deleted. After that it finds nothing of it at {}.",
                        found.process, found.mount
                    )
                } else {
                    format!(
                        "No container has it open, so it is deleted at once. {} finds nothing of it at {} when it next starts.",
                        found.process, found.mount
                    )
                }),
            ),
        ])],
        confirm: Button::send("Delete the volume and its data", Msg::Yes).danger(),
        cancel: cancel(),
    })
}

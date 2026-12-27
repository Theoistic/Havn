//! The backups of apps' volumes: the page of one volume, and what other
//! pages say of them.

mod backups;
mod dialogs;
mod restore;

use crate::data::databases::{BackupKind, KEEP_DAYS};
use crate::data::volumes::{Backups, Cmd, Work};
use crate::data::{Command, Outcome};
use crate::format;
use crate::kit::{
    Block, Button, Card, Cell, Chip, Empty, Notice, Page, Row, Table, Text, Tone, text,
};
use crate::route::{AppTab, Route};
use crate::screens::{databases, missing};
use crate::ui::{Cx, View};

pub use self::restore::Draft;

/// A question that is open on a volume's page.
#[derive(Clone, Debug, PartialEq)]
pub enum Asking {
    /// Restore over a volume, as the open form says.
    RestoreOver,
    StopNightly,
}

#[derive(Clone, Debug, Default)]
pub struct State {
    /// The volume a question is about, and the question.
    pub asking: Option<(String, Asking)>,
    /// What was typed to confirm it.
    pub typed: String,
    /// The backup that is to be restored, and into what.
    pub restore: Option<Draft>,
    /// Every backup is listed, not only the newest few.
    pub all: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    BackUp { volume: String },
    Download { volume: String, backup: u32 },
    NightlyOn { volume: String },
    Pause { volume: String, on: bool },
    Dismiss { volume: String },
    All,
    Ask { volume: String, what: Asking },
    Typed(String),
    Yes,
    No,
    // The form for a restore.
    Restore { volume: String, backup: u32 },
    Into { new: bool },
    Over(String),
    App(String),
    Process(String),
    Mount(String),
    MakeNew,
    CancelRestore,
}

pub fn update(state: &mut State, msg: Msg, cx: &mut Cx) {
    match msg {
        Msg::BackUp { volume } => cx.send(Cmd::BackUp { volume }),
        Msg::Download { volume, backup } => cx.send(Cmd::Download { volume, backup }),
        Msg::NightlyOn { volume } => cx.send(Cmd::SetNightly { volume, on: true }),
        Msg::Pause { volume, on } => cx.send(Cmd::SetPause { volume, on }),
        Msg::Dismiss { volume } => cx.send(Cmd::Dismiss { volume }),
        Msg::All => state.all = true,
        Msg::Ask { volume, what } => {
            state.typed.clear();
            state.asking = Some((volume, what));
        }
        Msg::Typed(typed) => state.typed = typed,
        Msg::No => state.asking = None,
        Msg::Yes => answered_yes(state, cx),
        Msg::Restore { volume, backup } => {
            state.restore = Some(Draft::of(volume, backup, cx.data));
        }
        Msg::Into { new } => edit(state, |draft| draft.new = new),
        Msg::Over(volume) => edit(state, |draft| draft.over = volume),
        Msg::App(app) => edit(state, |draft| draft.app = app),
        Msg::Process(process) => edit(state, |draft| draft.process = process),
        Msg::Mount(mount) => edit(state, |draft| draft.mount = mount),
        Msg::MakeNew => {
            if let Some(command) = state.restore.as_ref().and_then(|d| d.as_new(cx.data)) {
                cx.send(command);
            }
        }
        Msg::CancelRestore => state.restore = None,
    }
}

fn edit(state: &mut State, edit: impl FnOnce(&mut Draft)) {
    if let Some(draft) = &mut state.restore {
        edit(draft);
        draft.refused = None;
    }
}

/// The open question was answered with yes.
fn answered_yes(state: &mut State, cx: &mut Cx) {
    match state.asking.take() {
        Some((volume, Asking::StopNightly)) => cx.send(Cmd::SetNightly { volume, on: false }),
        Some((volume, Asking::RestoreOver)) => {
            let Some(draft) = &state.restore else {
                return;
            };
            // Not without the name, whatever the button looked like.
            if state.typed.trim() == draft.over {
                cx.send(Cmd::RestoreOver {
                    volume,
                    backup: draft.backup,
                    over: draft.over.clone(),
                });
            } else {
                state.asking = Some((volume, Asking::RestoreOver));
            }
        }
        None => {}
    }
}

pub fn done(state: &mut State, command: &Command, outcome: &Outcome, _cx: &mut Cx) {
    if let Command::Volumes(Cmd::RestoreOver { .. } | Cmd::RestoreAsNew { .. }) = command {
        match outcome {
            Ok(_) => state.restore = None,
            Err(refusal) => edit(state, |draft| {
                draft.refused = Some(refusal.message.clone());
            }),
        }
    }
}

pub fn view(state: &State, name: &str, v: &View) -> Page {
    let Some(held) = v.data.volumes.get(name) else {
        return missing("volume", name, ("Databases", Route::Databases));
    };
    let mut page = Page::new(name)
        .crumb("Databases", Route::Databases)
        .status(standing(held))
        .summary(summary(held, v));
    for notice in notices(held, v) {
        page = page.notice(notice);
    }
    let mut wide: Vec<Block> = Vec::new();
    wide.extend(held.operation.as_ref().map(|operation| {
        let waits = v.data.volume_reachable(held).err();
        let waits = waits.map(|_| format!("Waiting: {} is not reporting", held.volume.node));
        Card::new(format!("{name} is {}", operation.work.label()))
            .aside(Text::new().muted(format!("Started {}", v.at(operation.started))))
            .with(databases::progress_steps(
                operation.work.steps(&held.app),
                operation.step,
                waits,
            ))
            .into()
    }));
    wide.push(backups::backups(state, held, v));
    if let Some(draft) = state.restore.as_ref().filter(|draft| draft.volume == name) {
        wide.push(restore::form(draft, held, v));
    }
    page.with(Block::Columns {
        wide,
        side: vec![backups::how(held, v)],
    })
    .dialog(dialogs::dialog(state, held, v))
}

fn standing(held: &Backups) -> Chip {
    let work = held.operation.as_ref().map(|operation| &operation.work);
    match work {
        Some(Work::BackingUp { .. }) => return Chip::new(Tone::Info, "Backing up"),
        Some(Work::RestoringOver { .. }) => return Chip::new(Tone::Info, "Restoring"),
        Some(Work::Filling { .. }) => return Chip::new(Tone::Info, "Being filled"),
        None => {}
    }
    if held.deleted.is_some() {
        Chip::new(Tone::Quiet, "Deleted")
    } else if held.volume.lost {
        Chip::new(Tone::Bad, "Data lost")
    } else if held.broken.is_some() {
        Chip::new(Tone::Bad, "Not whole")
    } else if held.last_failed().is_some() {
        Chip::new(Tone::Warn, "Last backup failed")
    } else {
        Chip::new(Tone::Good, "Ready")
    }
}

/// `text`, then the app as a link while it is there.
fn and_app(text: Text, app: &str, v: &View) -> Text {
    if v.data.app(app).is_some() {
        text.link(app, Route::App(app.to_owned(), AppTab::Runtime))
    } else {
        text.mono(app)
    }
}

fn summary(held: &Backups, v: &View) -> Text {
    let volume = &held.volume;
    if let Some(gone) = &held.deleted {
        let of = Text::new().and("It was a volume of ");
        return and_app(of, &held.app, v).and(format!(
                " and was deleted {}. Its backups stay until {}, and can be restored into another volume.",
                v.ago(gone.at),
                v.clock().date(gone.until)
        ));
    }
    let used = volume.used.map_or_else(String::new, |used| {
        format!(", {} of it used", format::bytes(used))
    });
    and_app(Text::new().and("A volume of "), &held.app, v).and(format!(
        " on {}{used}. {} has it at {}.",
        volume.node, volume.process, volume.mount
    ))
}

fn notices(held: &Backups, v: &View) -> Vec<Notice> {
    let mut notices = Vec::new();
    if let Some(ended) = &held.finished {
        let tone = if ended.ok { Tone::Good } else { Tone::Bad };
        let volume = held.name().to_owned();
        notices.push(
            Notice::new(tone, format!("{}: {}", v.at(ended.at), ended.text))
                .action(Button::send("Dismiss", Msg::Dismiss { volume }).quiet()),
        );
    }
    if held.deleted.is_some() {
        return notices;
    }
    if held.volume.lost {
        notices.push(Notice::new(Tone::Bad, held.volume.lost_words()));
    }
    if let Some(safety) = held.broken {
        notices.push(Notice::new(
            Tone::Bad,
            Text::new()
                .toned(Tone::Bad, "What is on it is not whole. ")
                .and(format!(
                    "A restore over it broke off, and what was there before could not be put back. {} does not start until a backup is restored over it. Backup {safety} holds what was on it before.",
                    held.app
                )),
        ));
    }
    if v.data.databases.target.is_none() {
        notices.push(
            Notice::new(
                Tone::Warn,
                Text::new()
                    .toned(Tone::Warn, "No backup target is set up. ")
                    .and("Nothing on it is backed up until there is somewhere to keep backups."),
            )
            .action(Button::go("Say where backups go", Route::Databases)),
        );
    }
    notices
}

// ---- what other pages say ----

/// How the backups of the volume `name` stand, for its row in a list.
pub(super) fn last_backup(name: &str, v: &View) -> Cell {
    let Some(held) = v.data.volumes.get(name) else {
        return Text::new().muted("none yet").into();
    };
    if !held.is_whole() {
        return Text::new().toned(Tone::Bad, "not whole").into();
    }
    match held.backups.first() {
        Some(backup) => databases::backup_words(backup, v).into(),
        None if v.data.databases.target.is_none() => {
            Text::new().toned(Tone::Warn, "nowhere to keep it").into()
        }
        None if !held.nightly => Text::new().toned(Tone::Warn, "none, off at night").into(),
        None => Text::new().muted("none yet").into(),
    }
}

/// The volumes there are backups of, or could be, beside the databases.
pub(super) fn card(v: &View) -> Option<Block> {
    let list = &v.data.volumes.list;
    if list.is_empty() {
        return None;
    }
    let rows = list.iter().map(|held| {
        let name = held.name();
        Row::new(name)
            .cell(Text::new().link(name, Route::Volume(name.to_owned())))
            .cell(and_app(Text::new(), &held.app, v))
            .cell(last_backup(name, v))
            .cell(match &held.deleted {
                Some(gone) => text(format!("until {}", v.clock().date(gone.until))),
                None if held.nightly => text(format!("{KEEP_DAYS} days")),
                None => Text::new().toned(Tone::Warn, "off at night"),
            })
            .cell(standing(held))
    });
    Some(
        Card::new("Volumes of apps")
            .aside(Text::new().muted("What apps keep on disk"))
            .with(
                Table::new(["Volume", "App", "Last backup", "Kept", "State"])
                    .rows(rows)
                    .empty(Empty::new("No volumes", text("No app has one."))),
            )
            .into(),
    )
}

/// What going to another backup target loses, if anything.
pub(super) fn left_behind(v: &View) -> Option<String> {
    let list = v.data.volumes.list.iter();
    let count = list.flat_map(Backups::only_there).count();
    let (backups, they, them) = match count {
        0 => return None,
        1 => ("1 backup of a volume is".to_owned(), "It leaves", "it"),
        _ => (
            format!("{count} backups of volumes are"),
            "They leave",
            "them",
        ),
    };
    Some(format!(
        "{backups} only there, and not on this server. {they} Havn's list, and Havn cannot restore {them} any more."
    ))
}

/// What a backup by hand would be refused for, before it is asked for.
fn no_backup(held: &Backups, v: &View) -> Option<String> {
    let refused = v.data.volume_backup(held.name(), BackupKind::Manual).err();
    refused.map(|refusal| refusal.message)
}

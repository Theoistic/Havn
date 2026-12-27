//! The form that puts a backup back: over a volume, or into a new one.

use super::{Asking, Msg};
use crate::data::apps::App;
use crate::data::volumes::{Backups, Cmd};
use crate::data::{Command, Snapshot};
use crate::kit::{Block, Button, Card, Choice, Field, Notice, Text, Tone, facts, text};
use crate::ui::View;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Draft {
    pub volume: String,
    pub backup: u32,
    /// Into a new volume, not over one that is there.
    pub new: bool,
    pub over: String,
    pub app: String,
    pub process: String,
    pub mount: String,
    pub refused: Option<String>,
}

impl Draft {
    /// Over the volume the backup is of, unless that is deleted.
    pub(super) fn of(volume: String, backup: u32, data: &Snapshot) -> Self {
        let over = match data.volumes.there(&volume) {
            Ok(_) => volume.clone(),
            Err(_) => targets(data).next().unwrap_or_default().to_owned(),
        };
        let app = data.volumes.get(&volume).map(|held| held.app.as_str());
        let app = app.and_then(|app| data.app(app)).or(data.apps.first());
        Self {
            new: over.is_empty(),
            over,
            app: app.map(|app| app.name.clone()).unwrap_or_default(),
            volume,
            backup,
            ..Self::default()
        }
    }

    fn app<'a>(&self, data: &'a Snapshot) -> Option<&'a App> {
        data.app(&self.app)
    }

    /// The process that gets the new volume: the one picked, else the first.
    fn process(&self, data: &Snapshot) -> Option<String> {
        let app = self.app(data)?;
        let picked = app.process(&self.process).or(app.processes.first())?;
        Some(picked.name.clone())
    }

    /// Asks for the new volume, once everything is filled in.
    pub(super) fn as_new(&self, data: &Snapshot) -> Option<Cmd> {
        self.no_new(data).is_none().then(|| Cmd::RestoreAsNew {
            volume: self.volume.clone(),
            backup: self.backup,
            app: self.app.clone(),
            process: self.process(data).unwrap_or_default(),
            mount: self.mount.trim().to_owned(),
        })
    }

    /// Why no new volume can be made as the form is filled in.
    fn no_new(&self, data: &Snapshot) -> Option<String> {
        let mount = self.mount.trim();
        let (Some(app), Some(process)) = (self.app(data), self.process(data)) else {
            return Some("There is no app to give it to.".to_owned());
        };
        if mount.is_empty() {
            return Some("Say where it appears first.".to_owned());
        }
        let (volume, backup) = (&self.volume, self.backup);
        let refused = data.volume_from_backup(volume, backup, app, &process, mount);
        refused.err().map(|refusal| refusal.message)
    }
}

/// The volumes a backup can be restored over.
fn targets(data: &Snapshot) -> impl Iterator<Item = &str> {
    let list = data.volumes.list.iter();
    let there = list.filter(|held| held.deleted.is_none() && !held.is_being_filled());
    there.map(Backups::name)
}

pub(super) fn form(draft: &Draft, held: &Backups, v: &View) -> Block {
    let made = held.backup(draft.backup);
    let title = match &made {
        Ok(backup) => format!(
            "Restore backup {}, from {}",
            backup.id,
            v.clock().stamp(backup.at)
        ),
        Err(_) => format!("Restore backup {}", draft.backup),
    };
    let mut card = Card::new(title);
    if let Some(refused) = &draft.refused {
        card = card.with(Notice::new(Tone::Bad, refused.clone()));
    }
    let nothing_there = targets(v.data).next().is_none();
    if !nothing_there {
        card = card.with(
            Choice::new("Restore")
                .option("Over a volume", !draft.new, Msg::Into { new: false })
                .option("Into a new volume", draft.new, Msg::Into { new: true }),
        );
    }
    if draft.new || nothing_there {
        into_new(card, draft, v)
    } else {
        over(card, draft, v)
    }
    .into()
}

fn cancel() -> Button {
    Button::new("Cancel", Msg::CancelRestore).quiet()
}

fn over(card: Card, draft: &Draft, v: &View) -> Card {
    let refused = v
        .data
        .volume_restore_over(&draft.volume, draft.backup, &draft.over)
        .err();
    let sending = v.sending(|command| {
        matches!(command, Command::Volumes(Cmd::RestoreOver { over, .. }) if *over == draft.over)
    });
    let options = targets(v.data).map(|name| (name, name));
    let ask = Msg::Ask {
        volume: draft.volume.clone(),
        what: Asking::RestoreOver,
    };
    card.with(
        Field::new("Volume", draft.over.clone(), |typed| {
            Msg::Over(typed).into()
        })
        .select(options),
    )
    .with(replaced(&draft.over, v))
    .with(vec![
        Button::new("Restore over it", ask)
            .danger()
            .busy_if(sending)
            .blocked_by(refused.map(|refusal| refusal.message)),
        cancel(),
    ])
}

/// What a restore over `volume` does.
pub(super) fn replaced(volume: &str, v: &View) -> Block {
    let held = v.data.volumes.get(volume);
    let app = held.map_or("its app", |held| held.app.as_str());
    let is_whole = held.is_none_or(Backups::is_whole);
    facts([
        (
            "Replaced",
            Text::new()
                .toned(Tone::Warn, format!("Everything on {volume}. "))
                .and("A file that is not in the backup is gone from it afterwards."),
        ),
        (
            "First",
            text(if is_whole {
                "A safety backup of what is there now, so this can be taken back."
            } else {
                "No safety backup: what was on it is not whole, or gone. The backups from before stay."
            }),
        ),
        (
            "Meanwhile",
            text(format!("{app} is stopped until it is done.")),
        ),
    ])
}

fn into_new(card: Card, draft: &Draft, v: &View) -> Card {
    let data = v.data;
    let process = draft.process(data).unwrap_or_default();
    let processes = draft.app(data).into_iter().flat_map(|app| &app.processes);
    let mount = draft.mount.trim();
    let problem = data.config.get(&draft.app).mount_problem(&process, mount);
    let sending = v.sending(|command| {
        matches!(command, Command::Volumes(Cmd::RestoreAsNew { volume, .. }) if *volume == draft.volume)
    });
    card.with(
        Field::new("App", draft.app.clone(), |typed| Msg::App(typed).into())
            .select(data.apps.iter().map(|app| (&app.name, &app.name))),
    )
    .with(
        Field::new("Process", process, |typed| Msg::Process(typed).into())
            .select(processes.map(|process| (&process.name, &process.name))),
    )
    .with(
        Field::new("Appears at", draft.mount.clone(), |typed| {
            Msg::Mount(typed).into()
        })
        .placeholder("/var/lib/restored")
        .error(problem.filter(|_| !mount.is_empty())),
    )
    .with(facts([
        (
            "Made",
            text("A new volume with what is in the backup and nothing else. The process sees it from its next restart."),
        ),
        (
            "Untouched",
            text(format!("{} itself, and the app that uses it.", draft.volume)),
        ),
    ]))
    .with(vec![
        Button::send("Make the new volume", Msg::MakeNew)
            .primary()
            .busy_if(sending)
            .blocked_by(draft.no_new(data)),
        cancel(),
    ])
}

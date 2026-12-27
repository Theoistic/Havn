//! The commands about the backups of apps' volumes.

use anyhow::bail;
use havn_client::HavnClient;
use havn_ui_contract::clock;
use havn_ui_contract::data::Snapshot;
use havn_ui_contract::data::databases::{KEEP_DAYS, KEPT_AFTER_DELETE_DAYS};
use havn_ui_contract::data::volumes::{Backups, Cmd, Data, missing};

use super::databases::{backup_cells, copied_to, download, how_far};
use super::{send, snapshot};
use crate::cli::VolumeCommand;
use crate::table;

pub async fn run(client: &HavnClient, command: VolumeCommand) -> anyhow::Result<()> {
    let command = match command {
        VolumeCommand::Backups { volume } => {
            let data = snapshot(client).await?.volumes;
            match volume {
                Some(volume) => print_one(find(&data, &volume)?),
                None => print_all(&data),
            }
            return Ok(());
        }
        VolumeCommand::Download { volume, backup, to } => {
            return download(client, Cmd::Download { volume, backup }, backup, to).await;
        }
        VolumeCommand::Backup { volume } => Cmd::BackUp { volume },
        VolumeCommand::Restore {
            volume,
            backup,
            over: Some(over),
            yes,
            ..
        } => {
            if !yes {
                bail!(
                    "this replaces everything on {over} by what is in backup {backup} of {volume}, and its app is stopped meanwhile; add --yes to do it"
                );
            }
            Cmd::RestoreOver {
                volume,
                backup,
                over,
            }
        }
        VolumeCommand::Restore {
            volume,
            backup,
            over: None,
            mount,
            app,
            process,
            ..
        } => {
            let data = snapshot(client).await?.volumes;
            let from = find(&data, &volume)?;
            Cmd::RestoreAsNew {
                app: app.unwrap_or_else(|| from.app.clone()),
                process: process.unwrap_or_else(|| from.volume.process.clone()),
                // One of the two is always given.
                mount: mount.unwrap_or_default(),
                volume,
                backup,
            }
        }
        VolumeCommand::NightlyOn { volume } => Cmd::SetNightly { volume, on: true },
        VolumeCommand::NightlyOff { volume, yes } => {
            if !yes {
                bail!(
                    "from then on {volume} is backed up only when someone asks, and the backups there are go after {KEEP_DAYS} days, but for the newest; add --yes to do it"
                );
            }
            Cmd::SetNightly { volume, on: false }
        }
        VolumeCommand::PauseOn { volume } => Cmd::SetPause { volume, on: true },
        VolumeCommand::PauseOff { volume } => Cmd::SetPause { volume, on: false },
    };
    let follow = follow(&command);
    send(client, command).await?;
    if let Some(follow) = follow {
        println!("{follow}");
    }
    Ok(())
}

/// What `command` changed, or where to see what becomes of it when it only
/// begins something.
fn follow(command: &Cmd) -> Option<String> {
    match command {
        Cmd::BackUp { volume } => Some(format!(
            "Backing up {volume}. `havn volumes:backups {volume}` says how far that is and how it ends."
        )),
        Cmd::RestoreOver { backup, over, .. } => Some(format!(
            "Putting backup {backup} on {over}. `havn volumes:backups {over}` says how far that is and how it ends."
        )),
        Cmd::RestoreAsNew { volume, .. } => Some(format!(
            "`havn volumes:backups` says how far that is. If it does not work, `havn volumes:backups {volume}` says why."
        )),
        Cmd::SetNightly { volume, on: true } => {
            Some(format!("{volume} is backed up every night from now on."))
        }
        Cmd::SetNightly { volume, on: false } => {
            Some(format!("{volume} is no longer backed up every night."))
        }
        Cmd::SetPause { volume, on: true } => Some(format!(
            "From now on its app is stopped while {volume} is copied, every night too."
        )),
        Cmd::SetPause { volume, on: false } => Some(format!(
            "From now on its app goes on while {volume} is copied."
        )),
        _ => None,
    }
}

fn find<'a>(data: &'a Data, volume: &str) -> anyhow::Result<&'a Backups> {
    data.get(volume)
        .ok_or_else(|| anyhow::Error::msg(missing(volume).message))
}

/// When the newest backup of `volume` was made.
pub(super) fn newest(data: &Snapshot, volume: &str) -> String {
    made(data.volumes.get(volume))
}

fn made(held: Option<&Backups>) -> String {
    let newest = held.and_then(Backups::newest);
    newest.map_or_else(|| "none".to_owned(), |backup| clock::iso(backup.at))
}

/// What is left of `volume` once it is deleted, as a sentence.
pub(super) fn kept(data: &Snapshot, volume: &str) -> String {
    match data.volumes.get(volume).and_then(Backups::newest) {
        Some(newest) => format!(
            "Its backups are kept for {KEPT_AFTER_DELETE_DAYS} days, the newest from {}.",
            clock::iso(newest.at)
        ),
        None => "Havn has no backup of it.".to_owned(),
    }
}

fn print_one(held: &Backups) {
    let rows: Vec<_> = held.backups.iter().map(backup_cells).collect();
    println!(
        "{}",
        table::render(["BACKUP", "MADE", "WHY", "SIZE", "COPIED TO"], &rows)
    );
    if let Some(doing) = doing(held) {
        println!("{doing}");
    }
    if let Some(ended) = &held.finished {
        println!("{}: {}", clock::iso(ended.at), ended.text);
    }
}

/// What goes on with `held` now, and how far that is.
fn doing(held: &Backups) -> Option<String> {
    let doing = held.operation.as_ref()?;
    let (work, steps) = (doing.work.label(), doing.work.steps(&held.app));
    how_far(held.name(), &work, doing.started, doing.step, &steps)
}

fn print_all(data: &Data) {
    let rows = data.list.iter().map(|held| {
        let newest = held.newest().and_then(|backup| backup.copied.as_ref());
        [
            held.name().to_owned(),
            held.app.clone(),
            made(Some(held)),
            copied_to(newest),
            match &held.deleted {
                Some(gone) => format!("deleted, backups kept until {}", clock::iso(gone.until)),
                None if held.nightly => "every night".to_owned(),
                None => "by hand only".to_owned(),
            },
        ]
    });
    let rows: Vec<[String; 5]> = rows.collect();
    println!(
        "{}",
        table::render(
            ["VOLUME", "APP", "NEWEST BACKUP", "COPIED TO", "BACKED UP"],
            &rows
        )
    );
    for doing in data.list.iter().filter_map(doing) {
        println!("{doing}");
    }
    let broken = data
        .list
        .iter()
        .filter_map(|held| Some((held, held.broken?)));
    for (held, safety) in broken {
        eprintln!(
            "What is on {} is not whole, and {} does not start: restore backup {safety} over it.",
            held.name(),
            held.app
        );
    }
}

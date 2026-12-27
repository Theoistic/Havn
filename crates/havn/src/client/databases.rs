//! The commands about databases and their backups.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, bail};
use havn_client::HavnClient;
use havn_types::{ByteSize, Timestamp};
use havn_ui_contract::data::databases::{Backup, BackupState, Cmd, Data, Database, missing};
use havn_ui_contract::data::target::{self, Site};
use havn_ui_contract::data::{Command, Download, Snapshot};
use havn_ui_contract::{clock, format};
use tokio::io::AsyncWriteExt as _;
use tokio::time::sleep;

use super::{PAUSE, next_state, say_untidy, send, snapshot};
use crate::cli::DatabaseCommand;
use crate::table;
use crate::target::login;

/// The longest between two times Havn is asked whether a backup has come
/// from the backup target.
const LONGEST_PAUSE: Duration = Duration::from_secs(15);

pub async fn run(client: &HavnClient, command: DatabaseCommand) -> anyhow::Result<()> {
    let command = match command {
        DatabaseCommand::List => {
            print_all(&snapshot(client).await?);
            return Ok(());
        }
        DatabaseCommand::Backups { name } => {
            print_backups(find(&snapshot(client).await?.databases, &name)?);
            return Ok(());
        }
        DatabaseCommand::Download { name, backup, to } => {
            return download(client, Cmd::Download { name, backup }, backup, to).await;
        }
        DatabaseCommand::UpgradeCheck { name, to } => {
            return check_upgrade(client, name, to).await;
        }
        DatabaseCommand::Upgrade { name, to, yes } => {
            if !yes {
                bail!(
                    "apps cannot use {name} while it is upgraded, and it cannot go back to an older version; db:upgrade-check says for how long and what stands in the way; add --yes to do it"
                );
            }
            return upgrade(client, name, to).await;
        }
        DatabaseCommand::Backup { name } => Cmd::Backup { name },
        DatabaseCommand::Restore {
            name,
            backup,
            over_live,
            yes,
        } => {
            if over_live && !yes {
                bail!(
                    "this replaces what {name} holds now by what it held then, and apps cannot reach it meanwhile; add --yes to do it"
                );
            }
            let data = snapshot(client).await?.databases;
            let mut backups = find(&data, &name)?.backups.iter();
            let to = backups
                .find(|known| known.id == backup)
                .with_context(|| format!("{name} has no backup {backup}; see db:backups {name}"))?
                .at;
            Cmd::Restore {
                name,
                to,
                backup: Some(backup),
                over_live,
            }
        }
        DatabaseCommand::RestoreTest { name } => Cmd::TestRestore { name },
        DatabaseCommand::CopyTo {
            address,
            login: args,
        } => {
            let place = target::parse_elsewhere(&address).map_err(anyhow::Error::msg)?;
            let login = login(&args, &place)?;
            Cmd::SetTarget {
                url: address,
                login,
            }
        }
        DatabaseCommand::CopyStop { yes } => {
            if !yes {
                bail!(
                    "from then on backups and buckets are on this server only, and lost with it. Backups of volumes that are only at the target now cannot be restored any more; add --yes to do it"
                );
            }
            Cmd::DropTarget
        }
    };
    let follow = follow(&command);
    send(client, command).await?;
    if let Some(follow) = follow {
        println!("{follow}");
    }
    Ok(())
}

/// What `command` began, where Havn does not say so itself, and where to see
/// what becomes of it.
fn follow(command: &Cmd) -> Option<String> {
    let (begun, name) = match command {
        Cmd::Backup { name } => (format!("Backing up {name}."), name),
        Cmd::TestRestore { name } => (
            format!("Restoring the newest backup of {name} into a throwaway copy."),
            name,
        ),
        Cmd::Restore {
            name,
            backup: Some(backup),
            over_live: true,
            ..
        } => (format!("Putting backup {backup} over {name}."), name),
        _ => return None,
    };
    Some(format!(
        "{begun} `havn db:backups {name}` says how far that is and how it ends."
    ))
}

async fn check_upgrade(client: &HavnClient, name: String, to: String) -> anyhow::Result<()> {
    let (database, version) = (name.clone(), to.clone());
    send(client, Cmd::Precheck { name, to }).await?;
    let check = until_idle(client, &database).await?.precheck;
    let check = check
        .filter(|check| check.to == version)
        .with_context(|| format!("something else was asked of {database} meanwhile; try again"))?;
    if !check.problems.is_empty() {
        bail!("{}", check.problems.join("\n"));
    }
    println!(
        "Nothing stands in the way of {version}. Expect {} without {database}, which is a guess.",
        check.downtime()
    );
    Ok(())
}

async fn upgrade(client: &HavnClient, name: String, to: String) -> anyhow::Result<()> {
    let database = name.clone();
    send(client, Cmd::Upgrade { name, to }).await?;
    match until_idle(client, &database).await?.finished {
        Some(ended) if !ended.ok => bail!("{}", ended.text),
        Some(ended) => println!("{}", ended.text),
        // Someone has read the note and put it away.
        None => {}
    }
    Ok(())
}

/// Waits until the database `name` is done with what was asked of it, and
/// says each step it comes to. That is not among what a script reads.
async fn until_idle(client: &HavnClient, name: &str) -> anyhow::Result<Database> {
    let (mut seen, mut said) = (None, None);
    loop {
        let state = next_state(client, seen)
            .await
            .with_context(|| format!("{name} may still be at it"))?;
        seen = Some(state.cursor);
        let database = find(&state.snapshot.databases, name)?;
        let Some(operation) = &database.operation else {
            return Ok(database.clone());
        };
        if let Some(trouble) = &operation.trouble {
            bail!("{trouble}");
        }
        if said != Some(operation.step) {
            said = Some(operation.step);
            let steps = operation.work.steps();
            eprintln!("{}", steps.get(operation.step).map_or("", String::as_str));
        }
    }
}

/// Writes the backup `backup` that `ask` asks for to the file `to`, or to
/// one named as the server names it. Havn may have to fetch it from the
/// backup target first.
pub(super) async fn download(
    client: &HavnClient,
    ask: impl Into<Command>,
    backup: u32,
    to: Option<PathBuf>,
) -> anyhow::Result<()> {
    let refuse_existing = |to: &Path| {
        if to.exists() {
            bail!(
                "{} is there already; give another name with --to",
                to.display()
            );
        }
        Ok(())
    };
    // Before a wait that may take long.
    to.as_deref().map_or(Ok(()), refuse_existing)?;
    let command = ask.into();
    let mut pause = PAUSE;
    let file: Download = loop {
        let receipt = match client.command(1, &command).await? {
            Ok(receipt) => receipt,
            Err(refusal) => bail!("{}", refusal.message),
        };
        if let Some(file) = receipt.file {
            break file;
        }
        if receipt.held.is_some() {
            bail!("{}", receipt.note.unwrap_or_default());
        }
        if pause == PAUSE {
            eprintln!("Havn fetches backup {backup} from the backup target first.");
        }
        sleep(pause).await;
        pause = (pause * 2).min(LONGEST_PAUSE);
    };
    let to = to.unwrap_or_else(|| PathBuf::from(&file.name));
    refuse_existing(&to)?;
    let written = write(client, &file, &to).await;
    if written.is_err() {
        // Half a backup must not be taken for a whole one.
        let _ = tokio::fs::remove_file(&to).await;
    }
    let size = written.with_context(|| format!("backup {backup} was not downloaded"))?;
    println!(
        "Wrote backup {backup} to {} ({}).",
        to.display(),
        format::bytes(ByteSize(size))
    );
    Ok(())
}

/// Writes what waits at `file` to `to`. Returns its size.
async fn write(client: &HavnClient, file: &Download, to: &Path) -> anyhow::Result<u64> {
    let mut body = client.download(file).await?;
    let cannot = || format!("cannot write {}", to.display());
    let mut written = tokio::fs::File::create(to).await.with_context(cannot)?;
    let mut size = 0;
    while let Some(bytes) = body.next().await? {
        let bytes = bytes.as_ref();
        written.write_all(bytes).await.with_context(cannot)?;
        size += bytes.len() as u64;
    }
    written.sync_all().await.with_context(cannot)?;
    Ok(size)
}

fn find<'a>(data: &'a Data, name: &str) -> anyhow::Result<&'a Database> {
    data.get(name)
        .ok_or_else(|| anyhow::Error::msg(missing(name).message))
}

fn print_all(snapshot: &Snapshot) {
    let data = &snapshot.databases;
    let rows: Vec<[String; 5]> = data
        .list
        .iter()
        .map(|database| {
            let mut done = database.backups.iter();
            let newest = done.find(|backup| backup.state == BackupState::Done);
            [
                database.name.clone(),
                format!("{} {}", database.kind.label(), database.version),
                newest.map_or_else(|| "none".to_owned(), |backup| clock::iso(backup.at)),
                match &database.restore_test {
                    Some(test) if test.ok => format!("passed {}", clock::iso(test.at)),
                    Some(test) => format!("failed {}", clock::iso(test.at)),
                    None => "none".to_owned(),
                },
                copied_to(newest.and_then(|backup| backup.copied.as_ref())),
            ]
        })
        .collect();
    println!(
        "{}",
        table::render(
            [
                "DATABASE",
                "KIND",
                "NEWEST BACKUP",
                "RESTORE TEST",
                "COPIED TO"
            ],
            &rows
        )
    );
    for database in data.list.iter().filter(|database| database.lost) {
        eprintln!(
            "{} Restore a backup of it as a copy with db:restore.",
            database.lost_words()
        );
    }
    if let (Some(target), Some((since, why))) = (data.elsewhere(), &data.copy_failing) {
        let since = clock::iso(*since);
        // One that was restored copies nothing until it takes over.
        let what = match snapshot.system.holds_back() {
            true => "Havn cannot look at",
            false => "Nothing is copied to",
        };
        eprintln!("{what} {target} since {since}: {why}");
    }
    say_untidy(data.elsewhere(), data.tidying_failing.as_ref());
}

pub(super) fn copied_to(site: Option<&Site>) -> String {
    site.map_or_else(|| "no".to_owned(), |site| site.address.clone())
}

fn print_backups(database: &Database) {
    let rows: Vec<[String; 7]> = database
        .backups
        .iter()
        .map(|backup| {
            let [id, made, why, size, copied] = backup_cells(backup);
            let taken_on = database.version_of(backup).to_owned();
            let tested = match backup.tested {
                Some(true) => "passed",
                Some(false) => "failed",
                None => "none",
            };
            [id, made, why, taken_on, size, tested.to_owned(), copied]
        })
        .collect();
    println!(
        "{}",
        table::render(
            [
                "BACKUP",
                "MADE",
                "WHY",
                "TAKEN ON",
                "SIZE",
                "RESTORE TEST",
                "COPIED TO"
            ],
            &rows
        )
    );
    if let Some(doing) = &database.operation {
        let (work, steps) = (doing.work.label(), doing.work.steps());
        if let Some(how_far) = how_far(&database.name, &work, doing.started, doing.step, &steps) {
            println!("{how_far}");
        }
        if let Some(trouble) = &doing.trouble {
            println!("{trouble}");
        }
    }
    let ended = database.finished.as_ref();
    if let Some(ended) = ended {
        println!("{}: {}", clock::iso(ended.at), ended.text);
    }
    // What ended last may have been that test, and says the same.
    let test = database.restore_test.as_ref();
    if let Some(test) = test.filter(|test| ended.is_none_or(|ended| ended.at != test.at)) {
        println!(
            "{}: the restore test of backup {}: {}",
            clock::iso(test.at),
            test.backup,
            test.note
        );
    }
}

/// How far `work` on `name` is, of what is backed up.
pub(super) fn how_far(
    name: &str,
    work: &str,
    started: Timestamp,
    step: usize,
    steps: &[String],
) -> Option<String> {
    Some(format!(
        "{name} is {work} since {}, step {} of {}: {}.",
        clock::iso(started),
        step + 1,
        steps.len(),
        steps.get(step)?
    ))
}

/// What a list of backups says of each, whatever it is a backup of.
pub(super) fn backup_cells(backup: &Backup) -> [String; 5] {
    [
        backup.id.to_string(),
        clock::iso(backup.at),
        backup.kind.label().to_owned(),
        match &backup.state {
            BackupState::Done => format::bytes(backup.size),
            BackupState::Running => "running".to_owned(),
            BackupState::Failed(why) => format!("failed: {why}"),
            BackupState::Missed(why) => format!("missed: {why}"),
        },
        copied_to(backup.copied.as_ref()),
    ]
}

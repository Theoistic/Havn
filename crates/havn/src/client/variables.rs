//! The commands about an app's variables.
//!
//! As in the web UI a change is saved first, and goes live when it is
//! released. The value of a secret is no argument of a command: other users of
//! a computer can read those, and shells remember them.

use std::io::{self, BufRead as _, IsTerminal as _, Read as _};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, bail, ensure};
use havn_client::HavnClient;
use havn_ui_contract::data::config::{AppConfig, Change, Cmd};

use super::{follow, known, send, snapshot};
use crate::cli::VariableCommand;
use crate::table;

/// The most characters of a value that a list shows.
const LONGEST_SHOWN: usize = 80;

pub async fn run(client: &HavnClient, command: VariableCommand) -> anyhow::Result<()> {
    match command {
        VariableCommand::List { app } => {
            let data = snapshot(client).await?;
            known(&data, &app)?;
            print_all(&data.config.get(&app));
            Ok(())
        }
        VariableCommand::Set {
            app,
            variables,
            secret,
            file,
        } => {
            let data = snapshot(client).await?;
            known(&data, &app)?;
            let config = data.config.get(&app);
            let changes = to_set(&config, variables, secret, file, read)?;
            save(client, app, changes).await
        }
        VariableCommand::Remove { app, names } => {
            let changes = names.into_iter().map(|name| Change::Remove { name });
            save(client, app, changes.collect()).await
        }
        VariableCommand::Release { app, wait } => release(client, &app, wait).await,
    }
}

/// The changes that `given` asks for: names with their values, or one name
/// alone, whose value `read` gets from a file or the standard input.
fn to_set(
    config: &AppConfig,
    given: Vec<String>,
    secret: bool,
    file: Option<PathBuf>,
    read: impl FnOnce(&str, Option<&Path>) -> anyhow::Result<String>,
) -> anyhow::Result<Vec<Change>> {
    let is_secret = |name: &str| secret || config.is_kept_secret(name);
    if let [name] = &given[..]
        && !name.contains('=')
    {
        let value = read(name, file.as_deref())?;
        ensure!(
            !value.is_empty(),
            "no value came for {name}. Pipe it into this command, or name a file that has it with --file. To leave {name} empty, write {name}="
        );
        return Ok(vec![Change::Set {
            name: name.clone(),
            value,
            secret: is_secret(name),
        }]);
    }
    ensure!(
        file.is_none(),
        "--file has the value of one variable: give its name alone, without a ="
    );
    let given = given.iter().map(|given| {
        let Some((name, value)) = given.split_once('=') else {
            bail!(
                "{given} has no value: write {given}=value. If its value is to come from a file or the standard input, set it by itself"
            );
        };
        ensure!(
            !is_secret(name),
            "{name} is to be kept secret, so its value cannot be typed into a command, where other users of this computer can read it. Give the name alone, and the value on the standard input or in a file with --file"
        );
        Ok(Change::Set {
            name: name.to_owned(),
            value: value.to_owned(),
            secret: false,
        })
    });
    given.collect()
}

/// The value of `name`: what is in `file`, or else what is piped in or typed.
fn read(name: &str, file: Option<&Path>) -> anyhow::Result<String> {
    let value = if let Some(file) = file {
        std::fs::read_to_string(file).with_context(|| format!("cannot read {}", file.display()))?
    } else {
        let mut input = io::stdin().lock();
        let mut value = String::new();
        let read = if input.is_terminal() {
            eprint!("The value of {name}, which can be seen while you type: ");
            input.read_line(&mut value)
        } else {
            input.read_to_string(&mut value)
        };
        read.context("the value cannot be read from the standard input")?;
        value
    };
    // Neither the line end that an editor or `echo` adds is part of it, nor
    // the mark that Windows writes in front, which nobody would ever see.
    let value = value.trim_start_matches('\u{feff}');
    Ok(value.trim_end_matches(['\r', '\n']).to_owned())
}

/// Saves `changes`, and says what became of them: one that changes nothing
/// does not wait.
async fn save(client: &HavnClient, app: String, changes: Vec<Change>) -> anyhow::Result<()> {
    let names: Vec<String> = changes.iter().map(|c| c.name().to_owned()).collect();
    let stage = Cmd::Stage {
        app: app.clone(),
        changes,
    };
    send(client, stage).await?;
    let config = snapshot(client).await?.config.get(&app);
    println!("{}", what_became_of(&names, &config));
    Ok(())
}

fn what_became_of(names: &[String], config: &AppConfig) -> String {
    let mut said = Vec::new();
    let (waiting, live): (Vec<&String>, Vec<&String>) =
        names.iter().partition(|name| config.staged(name).is_some());
    if !live.is_empty() {
        let names = list(live);
        said.push(format!("{names}: that changes nothing, so nothing waits."));
    }
    if !waiting.is_empty() {
        said.push(format!(
            "Saved, and not live yet: {}. To release what waits: havn variables:release {}",
            list(waiting),
            config.app
        ));
    }
    said.join("\n")
}

fn list(names: Vec<&String>) -> String {
    let names: Vec<&str> = names.into_iter().map(String::as_str).collect();
    names.join(", ")
}

/// Releases what waits, after saying what that is: other people may have saved
/// some of it. A change that comes in between is refused by the server.
async fn release(client: &HavnClient, app: &str, wait: bool) -> anyhow::Result<()> {
    let data = snapshot(client).await?;
    known(&data, app)?;
    let config = data.config.get(app);
    for staged in &config.staged {
        println!(
            "{}: {}, saved by {}",
            staged.change.name(),
            what_waits(&staged.change),
            staged.by
        );
    }
    let release = Cmd::Release {
        app: app.to_owned(),
        seen: config.staged_rev,
    };
    // An app that does not run needs no deploy for them.
    let deploy = send(client, release).await?.deploy;
    if let Some(deploy) = deploy.filter(|_| wait) {
        follow(client, app, deploy).await?;
    }
    Ok(())
}

fn print_all(config: &AppConfig) {
    println!("{}", listed(config));
    if let Some(failed) = &config.failed {
        eprintln!(
            "The last release of changes did not go live. What is still wanted of them is pending again. {}",
            failed.reason
        );
    }
    if let Some(releasing) = &config.releasing {
        eprintln!(
            "Changes are being released as v{}, with deploy {}.",
            releasing.release, releasing.deploy
        );
    }
    if !config.staged.is_empty() {
        eprintln!(
            "What waits is not live. To release it: havn variables:release {}",
            config.app
        );
    }
}

fn listed(config: &AppConfig) -> String {
    let live = config.variables.iter().map(|variable| {
        let waits = config.staged(&variable.name);
        [
            variable.name.clone(),
            match variable.managed {
                Some(_) => "Havn".to_owned(),
                None => variable.changed_by.clone(),
            },
            if variable.secret {
                "(secret)".to_owned()
            } else {
                shown(&variable.value)
            },
            waits.map_or_else(String::new, |staged| what_waits(&staged.change)),
        ]
    });
    let new = config.staged.iter();
    let new = new.filter(|staged| config.variable(staged.change.name()).is_none());
    let new = new.map(|staged| {
        [
            staged.change.name().to_owned(),
            staged.by.clone(),
            "(not live)".to_owned(),
            what_waits(&staged.change),
        ]
    });
    let rows: Vec<[String; 4]> = live.chain(new).collect();
    table::render(
        ["VARIABLE", "SET BY", "VALUE", "WAITS FOR A RELEASE"],
        &rows,
    )
}

fn what_waits(change: &Change) -> String {
    match change {
        Change::Set { secret: true, .. } => "set to a new secret".to_owned(),
        Change::Set { value, .. } => format!("set to {}", shown(value)),
        Change::Remove { .. } => "removed".to_owned(),
    }
}

/// `value` as it fits into a line: cut when it is long, and what would break
/// the line written as `\n` is.
fn shown(value: &str) -> String {
    if value.is_empty() {
        return "(empty)".to_owned();
    }
    let mut line = String::new();
    for (count, c) in value.chars().enumerate() {
        if count == LONGEST_SHOWN {
            line.push('…');
            break;
        }
        if c.is_control() {
            line.extend(c.escape_default());
        } else {
            line.push(c);
        }
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(given: &[&str], secret: bool, file: Option<&str>) -> Result<Vec<Change>, String> {
        let given = given.iter().map(|&given| given.to_owned()).collect();
        let read =
            |_: &str, file: Option<&Path>| Ok(file.map_or("piped", |_| "from the file").to_owned());
        let config = AppConfig::new("shop");
        to_set(&config, given, secret, file.map(PathBuf::from), read)
            .map_err(|error| error.to_string())
    }

    fn change(name: &str, value: &str, secret: bool) -> Change {
        Change::Set {
            name: name.to_owned(),
            value: value.to_owned(),
            secret,
        }
    }

    #[test]
    fn a_secret_is_never_taken_from_the_command() {
        assert_eq!(
            set(&["GREETING=a=b", "EMPTY="], false, None),
            Ok(vec![
                change("GREETING", "a=b", false),
                change("EMPTY", "", false)
            ])
        );
        assert_eq!(
            set(&["API_KEY"], false, None),
            Ok(vec![change("API_KEY", "piped", true)])
        );
        assert_eq!(
            set(&["GREETING"], true, Some("greeting.txt")),
            Ok(vec![change("GREETING", "from the file", true)])
        );
        for (given, secret) in [(["API_KEY=x"], false), (["GREETING=x"], true)] {
            let refused = set(&given, secret, None).unwrap_err();
            assert!(refused.contains("Give the name alone"), "{refused}");
            assert!(!refused.contains("=x"), "{refused}");
        }
        set(&["GREETING", "LOG_LEVEL=debug"], false, None).unwrap_err();
        set(&["GREETING=x"], false, Some("greeting.txt")).unwrap_err();
    }

    #[test]
    fn a_value_takes_one_line_of_a_list() {
        assert_eq!(shown(""), "(empty)");
        assert_eq!(shown("two\nlines"), "two\\nlines");
        assert_eq!(shown(&"a".repeat(81)), format!("{}…", "a".repeat(80)));
    }
}

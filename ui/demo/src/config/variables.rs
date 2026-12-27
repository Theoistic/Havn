//! Variables and secrets, changed in two steps as on the real thing: a
//! change is saved as pending, by anyone, and pending changes go live
//! together as a release. If that release fails, the app keeps its old
//! values and the changes are pending again.

use std::time::Duration;

use havn_types::Timestamp;
use havn_ui_core::data::apps::App;
use havn_ui_core::data::audit::Via;
use havn_ui_core::data::config::{
    AppConfig, Change, FailedRelease, REVEALED_FOR_SECS, Releasing, Revealed, Staged, Variable,
};
use havn_ui_core::data::deploys::{Deploy, DeployState, rollback_to};
use havn_ui_core::data::{Outcome, Receipt, Refusal, Why};

use super::{Keep, entry};
use crate::{World, deploys};

/// Secret values by app and variable.
pub type Vault = Vec<(String, String, String)>;

/// An app's settings, and the vault that holds secret values beside them.
fn parts<'a>(world: &'a mut World, app: &str) -> (&'a mut AppConfig, &'a mut Vault) {
    (world.data.config.of_mut(app), &mut world.config.vault)
}

/// Where the value of a secret waits while its change is pending. It is
/// never part of what browsers are sent.
fn pending_key(name: &str) -> String {
    format!("pending:{name}")
}

fn forget_pending(vault: &mut Vault, app: &str, name: &str) {
    let key = pending_key(name);
    vault.retain(|(owner, known, _)| !(owner == app && *known == key));
}

pub fn stage(world: &mut World, app: &str, changes: Vec<Change>, by: &str, via: Via) -> Outcome {
    world.app(app)?;
    if changes.is_empty() {
        return Err(Refusal::new(Why::Invalid, "There was nothing to save."));
    }
    let now = world.now();
    let (config, vault) = parts(world, app);
    // All of it or none of it: half an import would be worse than none.
    for change in &changes {
        config.check_change(change)?;
    }
    let mut took_over = Vec::new();
    for change in changes {
        let name = change.name().to_owned();
        let replaced = config
            .staged(&name)
            .filter(|staged| staged.by != by)
            .map(|staged| staged.by.clone());
        config.staged.retain(|staged| staged.change.name() != name);
        forget_pending(vault, app, &name);
        if let Some(whose) = &replaced {
            took_over.push(format!("{whose}'s pending change to {name}"));
        }
        if config.is_pointless(&change) {
            continue;
        }
        // The value of a pending secret stays with the server: what goes
        // out to browsers says only that there is one.
        let change = match change {
            Change::Set {
                name,
                value,
                secret: true,
            } => {
                vault.push((app.to_owned(), pending_key(&name), value));
                Change::Set {
                    name,
                    value: String::new(),
                    secret: true,
                }
            }
            other => other,
        };
        config.staged.push(Staged {
            change,
            by: by.to_owned(),
            via,
            at: now,
            replaced,
        });
    }
    config.staged_rev += 1;
    config.failed = None;
    // Nobody's pending change is replaced without the one replacing it
    // being told.
    Ok(if took_over.is_empty() {
        Receipt::silent()
    } else {
        Receipt::note(format!(
            "Saved. It took the place of {}.",
            took_over.join(" and of ")
        ))
    })
}

pub fn unstage(world: &mut World, app: &str, name: &str) -> Outcome {
    world.app(app)?;
    let (config, vault) = parts(world, app);
    let before = config.staged.len();
    config.staged.retain(|staged| staged.change.name() != name);
    if config.staged.len() == before {
        return Err(Refusal::new(
            Why::Missing,
            format!(
                "{name} has no pending change any more. It may have been released or taken back."
            ),
        ));
    }
    forget_pending(vault, app, name);
    config.staged_rev += 1;
    Ok(Receipt::silent())
}

pub fn drop_mine(world: &mut World, app: &str) -> Outcome {
    world.app(app)?;
    let me = world.actor.name.clone();
    let (config, vault) = parts(world, app);
    let mine: Vec<String> = config
        .staged
        .iter()
        .filter(|staged| staged.by == me)
        .map(|staged| staged.change.name().to_owned())
        .collect();
    if mine.is_empty() {
        return Err(Refusal::new(
            Why::Missing,
            "None of the pending changes are yours.",
        ));
    }
    config.staged.retain(|staged| staged.by != me);
    for name in &mine {
        forget_pending(vault, app, name);
    }
    config.staged_rev += 1;
    Ok(Receipt::note(if config.staged.is_empty() {
        "Your pending changes were dropped."
    } else {
        "Your pending changes were dropped. The others are still pending."
    }))
}

pub fn release(world: &mut World, app: &str, seen: u32) -> Outcome {
    let found = world.app(app)?.clone();
    let now = world.now();
    world.data.may_release(app, seen, &world.actor.name)?;
    let config = entry(world, app);
    let changes = std::mem::take(&mut config.staged);
    config.staged_rev += 1;
    let failed_before = config.failed.take();
    let what = match changes.len() {
        1 => "1 change".to_owned(),
        count => format!("{count} changes"),
    };

    if !found.runs() {
        // Nothing runs, so there is nothing to restart: the values wait.
        let (config, vault) = parts(world, app);
        apply(config, vault, changes, now);
        return Ok(Receipt::note(format!(
            "Stored {what}. {app} is not running, so they are used when it next starts."
        )));
    }
    let names: Vec<&str> = changes.iter().map(|staged| staged.change.name()).collect();
    match deploys::start(world, app, format!("config: {}", names.join(", ")), None) {
        Ok(deploy) => {
            let release = world
                .data
                .deploy(app, deploy)
                .map_or(0, |deploy| deploy.release);
            entry(world, app).releasing = Some(Releasing {
                deploy,
                release,
                changes,
            });
            let note = format!("Releasing {what} to {app} as v{release}, deploy {deploy}.");
            Ok(Receipt::deploy(note, deploy))
        }
        Err(refusal) => {
            // Nothing was released, so nothing has changed for anyone.
            let config = entry(world, app);
            config.staged = changes;
            config.staged_rev = seen;
            config.failed = failed_before;
            Err(refusal)
        }
    }
}

pub fn reveal(world: &mut World, app: &str, name: &str) -> Outcome {
    world.app(app)?;
    let until = world.now().plus(Duration::from_secs(REVEALED_FOR_SECS));
    let data = &mut world.data.config;
    data.get(app).check_reveal(name)?;
    let vault = &world.config.vault;
    let Some((_, _, value)) = vault.iter().find(|(a, n, _)| a == app && n == name) else {
        return Err(Refusal::new(
            Why::Missing,
            format!("Havn has no value stored for {name}."),
        ));
    };
    data.revealed = Some(Revealed {
        app: app.to_owned(),
        name: name.to_owned(),
        value: value.clone(),
        until,
    });
    Ok(Receipt::silent())
}

/// Makes pending changes the live values.
fn apply(config: &mut AppConfig, vault: &mut Vault, changes: Vec<Staged>, now: Timestamp) {
    for staged in changes {
        match staged.change {
            Change::Set {
                name,
                value,
                secret,
            } => {
                config.variables.retain(|variable| variable.name != name);
                let shown = if secret {
                    // The value waited in the vault while the change was pending.
                    let key = pending_key(&name);
                    let waiting = vault
                        .iter()
                        .position(|(app, known, _)| *app == config.app && *known == key)
                        .map(|index| vault.remove(index).2);
                    vault.retain(|(app, known, _)| !(*app == config.app && *known == name));
                    vault.push((config.app.clone(), name.clone(), waiting.unwrap_or(value)));
                    String::new()
                } else {
                    value
                };
                config.variables.push(Variable {
                    name,
                    value: shown,
                    secret,
                    managed: None,
                    changed_by: staged.by,
                    changed_at: now,
                });
            }
            // The stored value of a removed secret is kept, so that rolling
            // back to a release that had it can bring it back.
            Change::Remove { name } => config.variables.retain(|variable| variable.name != name),
        }
    }
}

pub fn tick(world: &mut World) {
    let now = world.now();
    let (data, keep) = (&mut *world.data, &mut world.config);
    for config in &mut data.config.apps {
        end_of_release(config, &mut keep.vault, &data.deploys, now);
        if let Some(app) = data.apps.iter().find(|app| app.name == config.app) {
            new_release(config, keep, app);
        }
    }
}

/// A release of variables has ended, well or badly.
fn end_of_release(config: &mut AppConfig, vault: &mut Vault, deploys: &[Deploy], now: Timestamp) {
    let Some(deploy) = config.releasing.as_ref().map(|releasing| releasing.deploy) else {
        return;
    };
    let state = deploys.iter().find(|known| known.id == deploy);
    let failed = match state.map(|known| &known.state) {
        Some(DeployState::Succeeded) => {
            if let Some(done) = config.releasing.take() {
                apply(config, vault, done.changes, now);
            }
            None
        }
        Some(state) => state.failure(),
        None => Some("The deploy is gone.".to_owned()),
    };
    if let Some(reason) = failed
        && let Some(back) = config.releasing.take()
    {
        // The app keeps its old values.
        config.pending_again(back.changes);
        config.failed = Some(FailedRelease { deploy, reason });
    }
}

/// Notices a new release that went live. A rollback brings back the
/// variables the release it goes back to ran with; every release is
/// remembered.
fn new_release(config: &mut AppConfig, keep: &mut Keep, app: &App) {
    let Some(live) = app.live else {
        return;
    };
    if keep.live_seen.insert(app.name.clone(), live) == Some(live) {
        return;
    }
    let history = keep.history.entry(app.name.clone()).or_default();
    let release = app.release(live);
    let back_to = release.and_then(|release| rollback_to(&release.source));
    if let Some(then) = back_to.and_then(|to| history.get(&to)) {
        config.variables.retain(|v| v.managed.is_some());
        let own = then.iter().filter(|v| v.managed.is_none());
        config.variables.extend(own.cloned());
    }
    history.insert(live, config.variables.clone());
}

//! Variables and secrets: saved as pending by anyone, released together
//! as a settings-only deploy, remembered per release for rolling back.
//!
//! Every release runs with the variables it was given when its first
//! container started: the live ones, plus the changes being released for
//! a release of variables, or those of the release gone back to for a
//! rollback (with the managed ones as they are now). When a release goes
//! live, what it runs with becomes the live variables. A container's
//! environment is always that of its release, so a restart or a new
//! replica never picks up changes that were not released.

use std::collections::BTreeMap;
use std::time::Duration;

use havn_types::Timestamp;
use havn_ui_contract::data::apps::ReleaseState;
use havn_ui_contract::data::config::{
    AppConfig, Change, FailedRelease, REVEALED_FOR_SECS, Releasing, Revealed, Staged, Variable,
};
use havn_ui_contract::data::deploys::rollback_to;
use havn_ui_contract::data::{Outcome, Receipt, Refusal, Why};
use serde::{Deserialize, Serialize};

use crate::deploys;
use crate::identity;
use crate::ops::Env;
use crate::secrets::Sealed;
use crate::system::Relock;
use crate::world::World;

/// One app's secret values, sealed, by variable name, and what each of its
/// releases was given.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Secrets {
    /// Of the variables in use now, managed ones included.
    #[serde(default)]
    live: BTreeMap<String, Sealed>,
    /// Of pending changes.
    #[serde(default)]
    pending: BTreeMap<String, Sealed>,
    /// Of the changes on their way to going live.
    #[serde(default)]
    releasing: BTreeMap<String, Sealed>,
    /// Of each release, as it was given them. A removed secret stays here
    /// so that rolling back to a release that had it brings it back.
    #[serde(default)]
    releases: BTreeMap<u32, BTreeMap<String, Sealed>>,
    /// The variables of each release, for its containers and for rolling
    /// back. The values of the secret ones are in `releases`.
    #[serde(default)]
    pub(super) variables: BTreeMap<u32, Vec<Variable>>,
}

impl Secrets {
    pub fn holds_any(&self) -> bool {
        !(self.live.is_empty()
            && self.pending.is_empty()
            && self.releasing.is_empty()
            && self.releases.values().all(BTreeMap::is_empty))
    }
}

/// An app's settings and its secrets, side by side.
fn parts<'a>(world: &'a mut World, app: &str) -> (&'a mut AppConfig, &'a mut Secrets) {
    let secrets = world.config.secrets.entry(app.to_owned()).or_default();
    (world.data.config.of_mut(app), secrets)
}

/// What a secret value is bound to: the app and the variable's name, so a
/// sealed value copied to another variable does not open.
fn context(app: &str, name: &str) -> String {
    format!("variable {app}\0{name}")
}

/// `secrets` with every value locked again by `relock`, or the first
/// variable that did not open.
pub(super) fn relocked(
    secrets: &BTreeMap<String, Secrets>,
    relock: &Relock<'_>,
) -> Result<BTreeMap<String, Secrets>, String> {
    let again = |app: &str, values: &BTreeMap<String, Sealed>| {
        values
            .iter()
            .map(|(name, sealed)| {
                relock(sealed, &context(app, name))
                    .map(|sealed| (name.clone(), sealed))
                    .ok_or_else(|| format!("The secret {name} of {app}"))
            })
            .collect::<Result<BTreeMap<_, _>, String>>()
    };
    secrets
        .iter()
        .map(|(app, kept)| {
            let releases = kept
                .releases
                .iter()
                .map(|(release, values)| Ok((*release, again(app, values)?)))
                .collect::<Result<_, String>>()?;
            Ok((
                app.clone(),
                Secrets {
                    live: again(app, &kept.live)?,
                    pending: again(app, &kept.pending)?,
                    releasing: again(app, &kept.releasing)?,
                    releases,
                    variables: kept.variables.clone(),
                },
            ))
        })
        .collect()
}

// ---- commands ----

pub fn stage(world: &mut World, app: &str, changes: Vec<Change>) -> Outcome {
    world.app(app)?;
    if changes.is_empty() {
        return Err(Refusal::new(Why::Invalid, "There was nothing to save."));
    }
    let (by, via, now) = (world.actor.name.clone(), world.actor.via, world.now());
    // All of it or none of it: half an import would be worse than none.
    let config = super::entry(world, app);
    for change in &changes {
        config.check_change(change)?;
    }
    // Sealed before anything changes, so a failure changes nothing.
    let mut sealed = BTreeMap::new();
    for change in &changes {
        if let Change::Set {
            name,
            value,
            secret: true,
        } = change
        {
            let value = world.seal(value, &context(app, name)).ok_or_else(|| {
                Refusal::new(
                    Why::Failed,
                    "Havn has no key to keep secrets with, so it cannot store them. Nothing was changed.",
                )
            })?;
            sealed.insert(name.clone(), value);
        }
    }

    let (config, secrets) = parts(world, app);
    let mut took_over = Vec::new();
    for change in changes {
        let name = change.name().to_owned();
        let replaced = config
            .staged(&name)
            .filter(|staged| staged.by != by)
            .map(|staged| staged.by.clone());
        config.staged.retain(|staged| staged.change.name() != name);
        secrets.pending.remove(&name);
        if let Some(whose) = &replaced {
            took_over.push(format!("{whose}'s pending change to {name}"));
        }
        if config.is_pointless(&change) {
            continue;
        }
        // The value of a pending secret stays with the server, sealed: what
        // goes out to browsers says only that there is one.
        let change = match change {
            Change::Set {
                name, secret: true, ..
            } => {
                // Copied, not taken: a list that sets the name twice gets
                // here twice, and its last value is the one that counts.
                if let Some(value) = sealed.get(&name) {
                    secrets.pending.insert(name.clone(), value.clone());
                }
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
            by: by.clone(),
            via,
            at: now,
            replaced,
        });
    }
    config.staged_rev += 1;
    config.failed = None;
    // Whoever asked a person to release what was pending before learns at
    // once that they have to ask again.
    identity::lapse_requests(world);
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
    let (config, secrets) = parts(world, app);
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
    secrets.pending.remove(name);
    config.staged_rev += 1;
    Ok(Receipt::silent())
}

pub fn drop_mine(world: &mut World, app: &str) -> Outcome {
    world.app(app)?;
    let me = world.actor.name.clone();
    let (config, secrets) = parts(world, app);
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
        secrets.pending.remove(name);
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
    let config = super::entry(world, app);
    let changes = std::mem::take(&mut config.staged);
    config.staged_rev += 1;
    let failed_before = config.failed.take();
    let what = match changes.len() {
        1 => "1 change".to_owned(),
        count => format!("{count} changes"),
    };
    let names: Vec<String> = changes
        .iter()
        .map(|staged| staged.change.name().to_owned())
        .collect();

    let (config, secrets) = parts(world, app);
    if !found.runs() {
        // Nothing runs, so there is nothing to restart: the values wait,
        // and a stopped app starts again with them.
        let mut waiting = take_seals(&mut secrets.pending, &changes);
        apply(
            &mut config.variables,
            &mut secrets.live,
            changes,
            &mut waiting,
            now,
        );
        if let Some(live) = found.live {
            remember(config, secrets, live);
        }
        return Ok(Receipt::note(format!(
            "Stored {what}. {app} is not running, so they are used when it next starts."
        )));
    }

    // The release's containers start inside `deploys::start` and take
    // their variables from what is being released, so it is set first;
    // its numbers are filled in once the deploy exists.
    secrets.releasing = take_seals(&mut secrets.pending, &changes);
    config.releasing = Some(Releasing {
        deploy: 0,
        release: 0,
        changes,
    });
    match deploys::start(world, app, format!("config: {}", names.join(", ")), None) {
        Ok(deploy) => {
            let release = world
                .data
                .deploy(app, deploy)
                .map_or(0, |deploy| deploy.release);
            if let Some(releasing) = &mut super::entry(world, app).releasing {
                (releasing.deploy, releasing.release) = (deploy, release);
            }
            let note = format!("Releasing {what} to {app} as v{release}, deploy {deploy}.");
            Ok(Receipt::deploy(note, deploy))
        }
        Err(refusal) => {
            // Nothing was released, so nothing has changed for anyone.
            let (config, secrets) = parts(world, app);
            if let Some(back) = config.releasing.take() {
                config.staged = back.changes;
            }
            config.staged_rev = seen;
            config.failed = failed_before;
            secrets.pending.append(&mut secrets.releasing);
            Err(refusal)
        }
    }
}

pub fn reveal(world: &mut World, app: &str, name: &str) -> Outcome {
    world.app(app)?;
    let until = world.now().plus(Duration::from_secs(REVEALED_FOR_SECS));
    world.data.config.get(app).check_reveal(name)?;
    let Some(sealed) = world
        .config
        .secrets
        .get(app)
        .and_then(|secrets| secrets.live.get(name))
    else {
        return Err(Refusal::new(
            Why::Missing,
            format!("Havn has no value stored for {name}."),
        ));
    };
    let value = world.unseal(sealed, &context(app, name)).ok_or_else(|| {
        Refusal::new(
            Why::Failed,
            format!(
                "Havn could not read the stored value of {name}: the key in the data directory is not the one it was stored with."
            ),
        )
    })?;
    // Shown to the person who asked, and to nobody else.
    let viewer = world.viewer();
    world.config.revealed.insert(
        viewer,
        Revealed {
            app: app.to_owned(),
            name: name.to_owned(),
            value,
            until,
        },
    );
    Ok(Receipt::silent())
}

// ---- what containers are given ----

/// The environment of a container of `process` of `app` at `release`:
/// the variables of that release, the managed ones as they are now, and
/// what Havn tells every container about itself.
pub fn environment(world: &mut World, app: &str, process: &str, release: u32) -> Env {
    if variables_of(world, app, release).is_none() {
        freeze(world, app, release);
    }
    let mut env = BTreeMap::new();
    let current = world.data.config.of(app).map(|config| &config.variables);
    let given = variables_of(world, app, release)
        .into_iter()
        .flatten()
        .filter(|variable| variable.managed.is_none());
    let managed = current
        .into_iter()
        .flatten()
        .filter(|variable| variable.managed.is_some());
    let secrets = world.config.secrets.get(app);
    for variable in given {
        let sealed =
            secrets.and_then(|secrets| secrets.releases.get(&release)?.get(&variable.name));
        if let Some(value) = value_of(world, app, variable, sealed) {
            env.insert(variable.name.clone(), value);
        }
    }
    // A managed variable is what the area managing it says now: a linked
    // database gives its address, password included, a linked bucket its
    // address and key.
    let mut linked = crate::databases::env_for(world, app);
    linked.extend(crate::storage::env_for(world, app));
    for variable in managed.filter(|variable| !linked.contains_key(&variable.name)) {
        let sealed = secrets.and_then(|secrets| secrets.live.get(&variable.name));
        if let Some(value) = value_of(world, app, variable, sealed) {
            env.insert(variable.name.clone(), value);
        }
    }
    env.extend(linked);
    env.insert("HAVN_APP".to_owned(), app.to_owned());
    env.insert("HAVN_PROCESS".to_owned(), process.to_owned());
    env.insert("HAVN_RELEASE".to_owned(), release.to_string());
    Env(env)
}

/// The values of the secrets of `app`: those of `release`, those in use now,
/// and those of the changes on their way to going live.
pub(crate) fn secret_values(world: &World, app: &str, release: u32) -> Vec<String> {
    let Some(secrets) = world.config.secrets.get(app) else {
        return Vec::new();
    };
    let given = secrets.releases.get(&release).into_iter().flatten();
    let sealed = given.chain(&secrets.live).chain(&secrets.releasing);
    sealed
        .filter_map(|(name, sealed)| world.unseal(sealed, &context(app, name)))
        .collect()
}

/// The value a container gets for `variable`: sealed if there is a sealed
/// one, as shown otherwise. A secret that cannot be read is left out, and
/// said so in the server's log, rather than given wrong.
fn value_of(
    world: &World,
    app: &str,
    variable: &Variable,
    sealed: Option<&Sealed>,
) -> Option<String> {
    let Some(sealed) = sealed else {
        if variable.secret {
            tracing::error!(%app, variable = %variable.name, "no stored value for a secret; it is left out");
            return None;
        }
        return Some(variable.value.clone());
    };
    let opened = world.unseal(sealed, &context(app, &variable.name));
    if opened.is_none() {
        tracing::error!(%app, variable = %variable.name, "a secret could not be decrypted; it is left out");
    }
    opened
}

fn variables_of<'a>(world: &'a World, app: &str, release: u32) -> Option<&'a Vec<Variable>> {
    world.config.secrets.get(app)?.variables.get(&release)
}

/// Decides, once, the variables `release` of `app` runs with.
fn freeze(world: &mut World, app: &str, release: u32) {
    let now = world.now();
    let source = world
        .data
        .app(app)
        .and_then(|found| found.release(release))
        .map(|release| release.source.clone())
        .unwrap_or_default();
    let (config, secrets) = parts(world, app);
    let earlier =
        rollback_to(&source).and_then(|to| Some((to, secrets.variables.get(&to)?.clone())));
    let (variables, mut seals) = match earlier {
        // A rollback brings back that release's variables, and keeps what
        // Havn manages as it is now.
        Some((to, then)) => {
            let mut variables: Vec<Variable> = config
                .variables
                .iter()
                .filter(|variable| variable.managed.is_some())
                .cloned()
                .collect();
            variables.extend(then.into_iter().filter(|v| v.managed.is_none()));
            let mut seals = secrets.releases.get(&to).cloned().unwrap_or_default();
            for variable in variables.iter().filter(|v| v.managed.is_some()) {
                match secrets.live.get(&variable.name) {
                    Some(sealed) => seals.insert(variable.name.clone(), sealed.clone()),
                    None => seals.remove(&variable.name),
                };
            }
            (variables, seals)
        }
        None => {
            let mut variables = config.variables.clone();
            let mut seals = secrets.live.clone();
            if source.starts_with("config:")
                && let Some(releasing) = &config.releasing
            {
                let mut waiting = secrets.releasing.clone();
                apply(
                    &mut variables,
                    &mut seals,
                    releasing.changes.clone(),
                    &mut waiting,
                    now,
                );
            }
            (variables, seals)
        }
    };
    seals.retain(|name, _| variables.iter().any(|variable| variable.name == *name));
    secrets.releases.insert(release, seals);
    secrets.variables.insert(release, variables);
}

/// Records what `config` uses now as what `release` runs with.
fn remember(config: &AppConfig, secrets: &mut Secrets, release: u32) {
    secrets.variables.insert(release, config.variables.clone());
    secrets.releases.insert(release, secrets.live.clone());
}

/// Takes the sealed values of the secrets `changes` set out of `from`.
fn take_seals(from: &mut BTreeMap<String, Sealed>, changes: &[Staged]) -> BTreeMap<String, Sealed> {
    changes
        .iter()
        .filter_map(|staged| match &staged.change {
            Change::Set {
                name, secret: true, ..
            } => Some((name.clone(), from.remove(name)?)),
            _ => None,
        })
        .collect()
}

/// Makes `changes` part of `variables`, with the sealed values of their
/// secrets taken from `waiting` into `seals`.
fn apply(
    variables: &mut Vec<Variable>,
    seals: &mut BTreeMap<String, Sealed>,
    changes: Vec<Staged>,
    waiting: &mut BTreeMap<String, Sealed>,
    now: Timestamp,
) {
    for staged in changes {
        match staged.change {
            Change::Set {
                name,
                value,
                secret,
            } => {
                variables.retain(|variable| variable.name != name);
                seals.remove(&name);
                let shown = if secret {
                    if let Some(sealed) = waiting.remove(&name) {
                        seals.insert(name.clone(), sealed);
                    }
                    String::new()
                } else {
                    value
                };
                variables.push(Variable {
                    name,
                    value: shown,
                    secret,
                    managed: None,
                    changed_by: staged.by,
                    changed_at: now,
                });
            }
            Change::Remove { name } => {
                variables.retain(|variable| variable.name != name);
                seals.remove(&name);
            }
        }
    }
}

// ---- time passing ----

pub fn tick(world: &mut World) {
    let apps: Vec<(String, Option<u32>)> = world
        .data
        .apps
        .iter()
        .map(|app| (app.name.clone(), app.live))
        .collect();
    for (app, live) in apps {
        if let Some(live) = live
            && world.config.live_seen.get(&app) != Some(&live)
        {
            went_live(world, &app, live);
        }
        end_of_release(world, &app);
        forget_failed_releases(world, &app);
    }
}

/// `release` of `app` went live: what it runs with is what is live now.
fn went_live(world: &mut World, app: &str, release: u32) {
    if variables_of(world, app, release).is_none() {
        freeze(world, app, release);
    }
    let (config, secrets) = parts(world, app);
    let given = secrets.variables.get(&release).cloned().unwrap_or_default();
    let mut variables: Vec<Variable> = config
        .variables
        .iter()
        .filter(|variable| variable.managed.is_some())
        .cloned()
        .collect();
    let mut live: BTreeMap<String, Sealed> = variables
        .iter()
        .filter_map(|variable| {
            Some((
                variable.name.clone(),
                secrets.live.get(&variable.name)?.clone(),
            ))
        })
        .collect();
    let release_seals = secrets.releases.get(&release);
    for variable in given.into_iter().filter(|v| v.managed.is_none()) {
        if let Some(sealed) = release_seals.and_then(|seals| seals.get(&variable.name)) {
            live.insert(variable.name.clone(), sealed.clone());
        }
        variables.push(variable);
    }
    config.variables = variables;
    secrets.live = live;
    world.config.live_seen.insert(app.to_owned(), release);
}

/// A release of variables has ended, well or badly.
fn end_of_release(world: &mut World, app: &str) {
    let Some(releasing) = world
        .data
        .config
        .of(app)
        .and_then(|config| config.releasing.as_ref())
    else {
        return;
    };
    let deploy = releasing.deploy;
    let state = world.deploy(deploy).map(|known| known.state.clone());
    let failed = match &state {
        Some(state) if state.is_active() => return,
        // `None` if it succeeded: the values went live with the release.
        Some(state) => state.failure(),
        None => Some("The deploy is gone.".to_owned()),
    };
    let (config, secrets) = parts(world, app);
    let Some(back) = config.releasing.take() else {
        return;
    };
    let mut sealed = std::mem::take(&mut secrets.releasing);
    let Some(reason) = failed else {
        return;
    };
    // The app keeps its old values.
    for staged in &back.changes {
        let name = staged.change.name();
        if config.staged(name).is_none()
            && let Some(value) = sealed.remove(name)
        {
            secrets.pending.insert(name.to_owned(), value);
        }
    }
    config.pending_again(back.changes);
    config.failed = Some(FailedRelease { deploy, reason });
}

/// What a release that never went live was to run with is of no use.
fn forget_failed_releases(world: &mut World, app: &str) {
    let Some(found) = world.data.app(app) else {
        return;
    };
    let keep: Vec<u32> = found
        .releases
        .iter()
        .filter(|release| release.state != ReleaseState::Failed)
        .map(|release| release.version)
        .collect();
    let (_, secrets) = parts(world, app);
    secrets
        .variables
        .retain(|version, _| keep.contains(version));
    secrets.releases.retain(|version, _| keep.contains(version));
}

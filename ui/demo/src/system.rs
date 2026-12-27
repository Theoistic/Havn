//! Havn itself: version, its own backup, its key, registries and deploy
//! rules, and what belongs to the person who is signed in.

mod account;
mod seed;
mod update;

use std::time::Duration;

use havn_types::Timestamp;
use havn_ui_core::data::system::{
    Available, Cmd, Freeze, KeyCopy, MetricsDisk, Registry, Restored, When,
};
use havn_ui_core::data::target::{self, Account, Address, Login};
use havn_ui_core::data::{Outcome, Receipt, Refusal, Why};

use crate::World;

use account::LOCK_SECS;
pub(crate) use seed::backup_account;
pub use seed::seed;

/// Seconds a backup of Havn's own data takes.
const BACKUP_SECS: i64 = 2;

/// What the simulation keeps to itself about Havn.
#[derive(Clone, Debug, Default)]
pub(crate) struct Keep {
    fail_next_update: bool,
    /// Who started the update that is running.
    started_by: String,
    /// The connection was taken down for the restart of this update.
    link_taken: bool,
    /// Seconds in a row the connection was up during the restart.
    up_for: u32,
    /// The session as it was a second ago, to notice that a command which
    /// is not audited was carried out just now.
    session_seen: String,
    /// The hour, counted from 1970, of the last scheduled backup.
    backup_hour: i64,
    failed_attempts: u32,
    /// The passkey that is offered is not one Havn knows.
    passkey_unknown: bool,
    /// The number the last passkey or freeze window got.
    last_id: u32,
    backup_target_down: bool,
}

fn next_id(world: &mut World) -> u32 {
    world.system.last_id += 1;
    world.system.last_id
}

pub fn exec(world: &mut World, command: Cmd) -> Outcome {
    let now = world.now();
    match command {
        Cmd::CheckUpdates => Ok(update::look(world)),
        Cmd::Update => update::update(world),
        Cmd::UpdateAgent { node } => update::update_agent(world, &node),
        Cmd::BackUpNow => back_up_now(world),
        Cmd::SetBackupTarget { address, login } => set_backup_target(world, address.trim(), login),
        Cmd::TakeOver => world.data.system.take_over(),
        Cmd::ConfirmKeyCopy => {
            let by = world.actor.name.clone();
            Ok(world.data.system.confirm_key_copy(by, now))
        }
        Cmd::ForgetKeyCopy => world.data.system.forget_key_copy(),
        Cmd::ChangeKey => {
            world.data.system.check_key_change()?;
            Ok(world.data.system.key_changed(now))
        }
        Cmd::AddRegistry {
            address,
            user,
            token,
            expires,
        } => add_registry(world, address.trim(), user.trim(), &token, expires),
        Cmd::RotateRegistry {
            address,
            token,
            expires,
        } => {
            world.data.system.check_new_token(&address, &token)?;
            if let Some(registry) = world.data.system.registry_mut(&address) {
                registry.token_expires = expires;
            }
            Ok(Receipt::note(format!(
                "{address} has a new token. The old one is forgotten."
            )))
        }
        Cmd::RemoveRegistry { address } => {
            let data = &mut *world.data;
            data.system.remove_registry(&address, &data.apps)
        }
        Cmd::SetRule { rule, on } => world.data.system.set_rule(rule, on),
        Cmd::SaveFreeze { id, name, when } => save_freeze(world, id, name.trim(), when),
        Cmd::RemoveFreeze { id } => world.data.system.remove_freeze(id, now),
        Cmd::AddPasskey { name } => account::add_passkey(world, name.trim()),
        Cmd::RemovePasskey { id } => account::remove_passkey(world, id),
        Cmd::SignOutLogin { id } => account::sign_out_login(world, id),
        Cmd::SignOutOthers => account::sign_out_others(world),
        Cmd::SetNotify { email, chat } => {
            world.data.system.notify.email = email;
            world.data.system.notify.chat = chat;
            Ok(Receipt::silent())
        }
        Cmd::SetQuietHours { on, from, to } => {
            let on_call = !world.data.alerts.on_call.is_empty();
            let notify = &mut world.data.system.notify;
            notify.set_quiet_hours(on, from, to, on_call)
        }
        Cmd::SignOutCli => account::sign_out_cli(world),
        Cmd::Attempt => account::attempt(world),
    }
}

fn back_up_now(world: &mut World) -> Outcome {
    let now = world.now();
    let system = &mut world.data.system;
    let target = system.check_backup()?;
    if world.system.backup_target_down {
        let message = no_answer(&target);
        let refusal = format!("{message} Havn tries again every hour.");
        system.backup.fail(now, message);
        return Refusal::err(Why::Failed, refusal);
    }
    system.backup.running_since = Some(now);
    Ok(Receipt::silent())
}

fn no_answer(target: &str) -> String {
    format!("The backup target did not answer: {target}. Nothing was copied.")
}

/// What a page shows once Havn signed in at `address` with `login`.
pub(crate) fn sign_in(address: &Address, login: &Login) -> Account {
    let host_key = matches!(address, Address::Sftp { .. })
        .then(|| "SHA256:uNiVztksCsDhcc0u9e8BgrJXVGDcz1cLYsF5qIBtdjE".to_owned());
    Account {
        host_key,
        ..login.account()
    }
}

fn set_backup_target(world: &mut World, address: &str, login: Option<Login>) -> Outcome {
    let (place, login) = target::check(target::parse(address), login)?;
    let account = login.map(|login| sign_in(&place, &login));
    let now = world.now();
    let system = &mut world.data.system;
    let moved = system.back_up_to(address, account)?;
    // A backup that runs begins anew.
    system.backup.running_since = (!system.holds_back()).then_some(now);
    world.system.backup_target_down = false;
    Ok(moved)
}

fn add_registry(
    world: &mut World,
    address: &str,
    user: &str,
    token: &str,
    expires: Option<Timestamp>,
) -> Outcome {
    let system = &mut world.data.system;
    system.check_new_registry(address, user, token)?;
    let anonymous = user.is_empty();
    system.registries.push(Registry {
        address: address.to_owned(),
        user: user.to_owned(),
        built_in: false,
        unreachable_since: None,
        trouble: None,
        token_expires: expires.filter(|_| !anonymous),
        pull_limit: anonymous.then_some((0, 100)),
    });
    Ok(Receipt::note(if anonymous {
        format!("Added {address} without an account. Pulls from it are limited.")
    } else {
        format!("Added {address}. Havn signed in to check the token works.")
    }))
}

fn save_freeze(world: &mut World, id: Option<u32>, name: &str, when: When) -> Outcome {
    let now = world.now();
    world.data.system.check_freeze(id, name, &when, now)?;
    let id = id.unwrap_or_else(|| next_id(world));
    let name = name.to_owned();
    Ok(world.data.system.put_freeze(Freeze { id, name, when }, now))
}

pub fn tick(world: &mut World) {
    update::tick(world);
    back_up(world);
    account::tick(world);

    // Metrics keep coming; past the trim line the oldest fine data goes.
    let metrics = &mut world.data.system.metrics;
    let ceiling = metrics.total_gib * MetricsDisk::TRIM_FROM;
    metrics.used_gib = (metrics.used_gib + 0.000_05).min(ceiling.max(metrics.used_gib));
}

/// Havn's own backup: every hour on the hour, and when asked.
fn back_up(world: &mut World) {
    let now = world.now();
    let down = world.system.backup_target_down;
    let system = &mut world.data.system;
    let updating = system.update.is_running();
    let held = system.holds_back();
    let backup = &mut system.backup;
    let target = backup.target.clone();
    let failure = || no_answer(target.as_deref().unwrap_or_default());
    if let Some(since) = backup.running_since
        && (now.as_millis() - since.as_millis()) / 1_000 >= BACKUP_SECS
    {
        backup.running_since = None;
        if down {
            backup.fail(now, failure());
        } else {
            backup.last = Some(now);
            backup.size = backup.data;
            backup.failing = None;
        }
    }
    let hour = now.as_millis() / 3_600_000;
    // One that falls into an update is made after it.
    if hour > world.system.backup_hour && !updating {
        world.system.backup_hour = hour;
        if target.is_some() && backup.running_since.is_none() && !held {
            if down {
                backup.fail(now, failure());
            } else {
                backup.running_since = Some(now);
            }
        }
    }
}

/// Things this area can make go wrong on request: a label for the demo
/// panel and what it does to the world.
pub fn scenarios() -> crate::Switches {
    let mut all: crate::Switches = Vec::new();
    let mut add = |label: &'static str, run: fn(&mut World)| all.push((label, run));
    add("The next update of Havn fails", |world| {
        world.system.fail_next_update = true
    });
    add("A new version of Havn is published", |world| {
        let system = &mut world.data.system;
        if system.available.is_none() && !system.update.is_running() {
            let version = next_patch(&system.version);
            system.available = Some(Available {
                version,
                note: "Fixes and small improvements.".to_owned(),
                not_here: None,
            });
        }
    });
    add("The backup target cannot be reached", |world| {
        let now = world.now();
        let backup = &mut world.data.system.backup;
        world.system.backup_target_down = true;
        if let Some(target) = &backup.target
            && backup.failing.is_none()
        {
            backup.failing = Some((now, no_answer(target)));
        }
    });
    add("The backup target can be reached again", |world| {
        let now = world.now();
        let system = &mut world.data.system;
        world.system.backup_target_down = false;
        // Havn catches up at once rather than waiting for the hour.
        if system.backup.target.is_some()
            && !system.holds_back()
            && system.backup.running_since.is_none()
            && system.backup.failing.is_some()
        {
            system.backup.running_since = Some(now);
        }
    });
    add("This Havn is one restored from a backup", |world| {
        let restored = Restored {
            at: world.now(),
            from: "havn-backup-20261219T150000Z.havnbak".to_owned(),
        };
        world.data.system.was_restored(restored);
        for bucket in &mut world.data.storage.buckets {
            bucket.copying = false;
            bucket.copy_failing = None;
        }
    });
    add("The key copy was confirmed over a year ago", |world| {
        let at = world.ago(400 * 86_400);
        world.data.system.key.copy = Some(KeyCopy {
            by: "Jógvan H.".to_owned(),
            at,
        });
    });
    add("The metrics disk is nearly full", |world| {
        let metrics = &mut world.data.system.metrics;
        metrics.used_gib = metrics.total_gib * 0.93;
    });
    add("The agent on tor-2 is of an old series", |world| {
        // Two series before the 0.9 of the simulated Havn.
        let old = "0.7.4".to_owned();
        if let Some(node) = world
            .data
            .cluster
            .nodes
            .iter_mut()
            .find(|node| node.name == "tor-2")
        {
            node.agent_version = old;
        }
    });
    add("The ghcr.io token expires", |world| {
        let past = world.ago(3_600);
        if let Some(registry) = world.data.system.registry_mut("ghcr.io/acme") {
            registry.token_expires = Some(past);
        }
    });
    add("ghcr.io cannot be reached", |world| {
        let now = world.now();
        if let Some(registry) = world.data.system.registry_mut("ghcr.io/acme") {
            registry.unreachable_since.get_or_insert(now);
        }
    });
    add("ghcr.io can be reached again", |world| {
        if let Some(registry) = world.data.system.registry_mut("ghcr.io/acme") {
            registry.unreachable_since = None;
        }
    });
    add("Someone signs you out", |world| {
        world.data.session = Default::default()
    });
    add("Sign-in: the passkey is not recognised", |world| {
        world.system.passkey_unknown = true
    });
    add("Sign-in: too many failed attempts", |world| {
        let until = world.now().plus(Duration::from_secs(LOCK_SECS));
        world.data.system.locked_until = Some(until);
    });
    add("Sign-in works again", |world| {
        world.system.passkey_unknown = false;
        world.data.system.locked_until = None;
        world.system.failed_attempts = 0;
    });
    all
}

/// The version after `version` in the same series.
fn next_patch(version: &str) -> String {
    let (series, patch) = version.rsplit_once('.').unwrap_or_default();
    format!("{series}.{}", patch.parse().unwrap_or(0) + 1)
}

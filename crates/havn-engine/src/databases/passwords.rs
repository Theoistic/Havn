//! The passwords of databases: made here, kept only sealed with the
//! installation key ([`crate::secrets`]), and opened when a container is
//! made, a command needs one, a linked app starts, or a person asks to see
//! it. A revealed password is shown only to the person who asked.

use std::collections::BTreeMap;
use std::time::Duration;

use havn_services::Credentials;
use havn_types::Timestamp;
use havn_ui_contract::data::databases::{Database, OLD_PASSWORD_SECS, REVEAL_SECS, Work};
use havn_ui_contract::data::{Outcome, Receipt, Refusal, Why};
use serde::{Deserialize, Serialize};

use super::containers::{self, Purpose, Target};
use super::{Keep, begin, find, find_mut, plugin};
use crate::secrets::{Sealed, random_password};
use crate::system::Relock;
use crate::world::World;

/// Seconds until an old password that could not be ended is tried again.
const DROP_AGAIN_SECS: u64 = 60;

impl Keep {
    /// Whether any password is kept, which only the key can open.
    pub(crate) fn holds_secrets(&self) -> bool {
        !self.secrets.is_empty()
    }

    /// Every password locked again by `relock`, to be kept with
    /// [`Keep::relock_with`]; or the first database whose did not open.
    pub(crate) fn relocked(
        &self,
        relock: &Relock<'_>,
    ) -> Result<BTreeMap<String, Secrets>, String> {
        self.secrets
            .iter()
            .map(|(name, secrets)| {
                let context = context(name);
                let again = |sealed: &Sealed| relock(sealed, &context);
                let again_maybe = |sealed: &Option<Sealed>| match sealed {
                    Some(sealed) => again(sealed).map(Some),
                    None => Some(None),
                };
                let relocked = || {
                    Some(Secrets {
                        password: again(&secrets.password)?,
                        admin: again(&secrets.admin)?,
                        old: again_maybe(&secrets.old)?,
                        next: again_maybe(&secrets.next)?,
                    })
                };
                relocked()
                    .map(|relocked| (name.clone(), relocked))
                    .ok_or_else(|| format!("The passwords of {name}"))
            })
            .collect()
    }

    pub(crate) fn relock_with(&mut self, secrets: BTreeMap<String, Secrets>) {
        self.secrets = secrets;
    }
}

/// One database's secrets, each sealed with the installation key for
/// [`context`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Secrets {
    password: Sealed,
    admin: Sealed,
    /// The password before a change, while it still works.
    old: Option<Sealed>,
    /// A new password being set. Kept so that a change cut off by a
    /// restart can be made again with the same one.
    next: Option<Sealed>,
}

/// What the passwords of database `name` are bound to.
fn context(name: &str) -> String {
    format!("database {name}")
}

/// A new password for database `name`, sealed. `None` without a key.
fn new_password(world: &World, name: &str) -> Option<Sealed> {
    world.seal(&random_password(), &context(name))
}

/// One of the passwords of database `name`, opened.
fn open(world: &World, name: &str, sealed: &Sealed) -> Option<String> {
    world.unseal(sealed, &context(name))
}

/// Fresh secrets for database `name`. `None` without a key to seal them.
pub(super) fn fresh(world: &World, name: &str) -> Option<Secrets> {
    Some(Secrets {
        password: new_password(world, name)?,
        admin: new_password(world, name)?,
        old: None,
        next: None,
    })
}

/// The secrets of `name`, opened. `None` when there are none or the
/// installation key does not open them.
pub(super) fn credentials(world: &World, name: &str) -> Option<Credentials> {
    let database = world.data.databases.get(name)?;
    let secrets = world.databases.secrets.get(name)?;
    Some(Credentials {
        user: database.user.clone(),
        password: open(world, name, &secrets.password)?,
        admin_password: open(world, name, &secrets.admin)?,
    })
}

pub(super) fn unreadable(name: &str) -> String {
    format!(
        "Havn cannot read the password of {name}: the installation key does not open it. Nothing was changed."
    )
}

pub(super) fn reveal(world: &mut World, name: &str) -> Outcome {
    let until = world.now().plus(Duration::from_secs(REVEAL_SECS));
    find(world, name)?.may_show_password()?;
    let password = credentials(world, name)
        .map(|credentials| credentials.password)
        .ok_or_else(|| Refusal::new(Why::Failed, unreadable(name)))?;
    // Shown to the person who asked, and to nobody else.
    let viewer = world.viewer();
    world
        .databases
        .revealed
        .entry(viewer)
        .or_default()
        .insert(name.to_owned(), (password, until));
    Ok(Receipt::silent())
}

/// Forgets every shown password of database `name`: it changed or went.
pub(super) fn forget_shown(world: &mut World, name: &str) {
    for shown in world.databases.revealed.values_mut() {
        shown.remove(name);
    }
}

// ---- a change of password ----

pub(super) fn rotate(world: &mut World, name: &str) -> Outcome {
    let database = find(world, name)?;
    database.idle()?;
    database.reachable(&world.data)?;
    if credentials(world, name).is_none() {
        return Err(Refusal::new(Why::Failed, unreadable(name)));
    }
    begin(world, name, Work::Rotating);
    Ok(Receipt::silent())
}

/// The new password of `name`, opened. It is kept before it is set, so a
/// change cut off by a restart is made again with the same one.
pub(super) fn next(world: &mut World, name: &str) -> Option<String> {
    let kept = world.databases.secrets.get(name)?.next.clone();
    let sealed = kept.or_else(|| new_password(world, name))?;
    let secrets = world.databases.secrets.get_mut(name)?;
    secrets.next = Some(sealed.clone());
    open(world, name, &sealed)
}

/// The new password of `name` could not be set, and is forgotten.
pub(super) fn next_failed(world: &mut World, name: &str) {
    if let Some(secrets) = world.databases.secrets.get_mut(name) {
        secrets.next = None;
    }
}

/// The new password of `name` is set: it is the one from now on. The one
/// before keeps working for a while where the kind can have two.
pub(super) fn next_is_set(world: &mut World, name: &str) {
    let Ok(database) = find(world, name) else {
        return;
    };
    let keeps_old = plugin(database.kind).keeps_old_password();
    let until = world.now().plus(Duration::from_secs(OLD_PASSWORD_SECS));
    if let Some(secrets) = world.databases.secrets.get_mut(name)
        && let Some(next) = secrets.next.take()
    {
        let before = std::mem::replace(&mut secrets.password, next);
        secrets.old = keeps_old.then_some(before);
    }
    if let Ok(database) = find_mut(world, name) {
        database.old_password_until = keeps_old.then_some(until);
    }
    // A password shown before the change is wrong now.
    forget_shown(world, name);
}

/// Whether the grace of the password before the last change is over.
fn grace_is_over(database: &Database, now: Timestamp) -> bool {
    database
        .old_password_until
        .is_some_and(|until| until <= now)
}

/// Ends the grace of old passwords whose ten minutes are up. Each is kept,
/// and shown as still working, until the database says it is gone.
pub(super) fn end_old(world: &mut World) {
    let now = world.now();
    let watched = &world.databases.watched;
    let due: Vec<String> = world
        .data
        .databases
        .list
        .iter()
        .filter(|database| {
            grace_is_over(database, now)
                && world.answers(&database.node)
                && watched
                    .get(&database.name)
                    .is_none_or(|watch| !watch.dropping)
        })
        .map(|database| database.name.clone())
        .collect();
    for name in due {
        let kept = world.databases.secrets.get(&name);
        let Some(sealed) = kept.and_then(|secrets| secrets.old.clone()) else {
            old_tried(world, &name, true);
            continue;
        };
        let exec = open(world, &name, &sealed).and_then(|old| {
            containers::command(world, &name, |plugin, instance| {
                plugin.drop_old_password(instance, &old)
            })
        });
        let Some(exec) = exec else {
            old_tried(world, &name, false);
            continue;
        };
        containers::run(
            world,
            &name,
            Target::Own,
            exec,
            containers::SHORT_LIMIT,
            Vec::new(),
            Purpose::DropOld,
        );
        world.databases.watched.entry(name).or_default().dropping = true;
    }
}

/// Writes down whether the old password of `name` is `gone`. One that is not
/// is tried again in a while.
pub(super) fn old_tried(world: &mut World, name: &str, gone: bool) {
    let now = world.now();
    let Ok(database) = find_mut(world, name) else {
        return;
    };
    // The password was changed again meanwhile: the old one of that change
    // has ten minutes of its own.
    if !grace_is_over(database, now) {
        return;
    }
    let again = now.plus(Duration::from_secs(DROP_AGAIN_SECS));
    database.old_password_until = (!gone).then_some(again);
    if gone && let Some(secrets) = world.databases.secrets.get_mut(name) {
        secrets.old = None;
    }
}

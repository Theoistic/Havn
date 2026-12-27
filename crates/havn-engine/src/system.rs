//! Havn itself: how the installation is set up, its version, its own
//! backup and encryption key, the image registries it pulls from, and the
//! rules and freeze windows every deploy must pass. Ported from
//! `ui/demo/src/system.rs`, whose refusals are kept word for word where the
//! behaviour is the same.
//!
//! Real here:
//! - the installation's settings (from `havn.toml`, through [`Config`]),
//!   and the version of this build;
//! - the encryption key: a file in the data directory, made on the first
//!   start, changed on request with every stored secret locked again, the
//!   earlier keys kept; the "copy stored elsewhere" confirmation, asked
//!   again after a year;
//! - Havn's own backup: a locked archive of the data directory written to a
//!   folder (another disk, or a network share mounted on the server) or
//!   sent to S3-compatible storage or an SFTP server, every hour on the hour
//!   and on request, and a restore test every Sunday at 04:00 in the
//!   installation's time, made again after each backup until one works;
//! - registries: tokens locked with the key and used for pulls, an expiry
//!   date when the person gives one, reachability and sign-in checked over
//!   HTTP when one is added or rotated and every ten minutes;
//! - rules and freeze windows (enforced by `deploys.rs` through `rules.rs`).
//!
//! Updating Havn is [`crate::update`]'s. Refused honestly, with what to do
//! instead: updating an agent (the one here is part of the executable, and
//! the installer updates one on another server). The person's own account
//! (passkeys, sessions, notifications, the CLI sign-in) is the identity
//! area's, in [`crate::account`] and [`crate::passkeys`].
//!
//! Work that touches files or the network does not run in `exec` or `tick`:
//! it is written down as a [`Chore`], carried out by the engine off the
//! tick, and its outcome comes back through [`settle`].
//!
//! [`Config`]: crate::Config

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use havn_runtime_api::RegistryAuth;
use havn_types::{ByteSize, Timestamp};
use havn_ui_contract::data::system::{self, Cmd, Freeze, Registry, Rule, When};
use havn_ui_contract::data::target::{self, Address, Login};
use havn_ui_contract::data::{Outcome, Receipt, Refusal, Why};
use serde::{Deserialize, Serialize};

use crate::backup::{self, Written};
use crate::copies;
use crate::probe::RegistryProbe;
use crate::remote::{self, Elsewhere, Visit};
use crate::rules;
use crate::secrets::{KEY_FILE, KeyError, Keys, Sealed};
use crate::update::{self, Updater};
use crate::world::World;
use crate::{blocking, databases, said, volumes};

/// How often every registry is asked again whether it answers.
const PROBE_EVERY_SECS: i64 = 600;
/// The restore test runs on this weekday (0 is Monday) and hour, in the
/// installation's time.
const RESTORE_TEST_DAY: u32 = 6;
const RESTORE_TEST_HOUR: u32 = 4;
/// How long a restore test may be due before that is a failure of its own.
const RESTORE_TEST_LATE: Duration = Duration::from_secs(86_400);
/// What the secret of the backup target is sealed for.
const TARGET_SECRET: &str = "the target of Havn's own backup";

/// What this area keeps beside the snapshot.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct State {
    /// The installation was set up once: rules have their first values.
    #[serde(default)]
    set_up: bool,
    /// Registry tokens, locked with the key, by registry address.
    #[serde(default)]
    tokens: BTreeMap<String, Sealed>,
    /// What Havn signs in with at its own backup target, locked with the
    /// key, where that is on another server.
    #[serde(default)]
    target_secret: Option<Sealed>,
    /// Deploys that wait for a second admin before anything goes live.
    #[serde(default)]
    pub(crate) needs_approval: BTreeSet<u32>,
    /// The hour, counted from 1970, that was last seen to begin.
    #[serde(default)]
    backup_hour: i64,
    /// The day, counted from 1970, that a restore test came due last.
    #[serde(default)]
    restore_test_day: i64,
    /// Since when a restore test is due. It is until one works.
    #[serde(default)]
    restore_test_due: Option<Timestamp>,
    /// The last freeze window's id. Ids are never given twice, so a form
    /// open on a removed window cannot change a new one.
    #[serde(default)]
    last_freeze: u32,
    #[serde(default)]
    pub(crate) update: update::State,

    // What follows is rebuilt on every start, not kept on disk.
    #[serde(skip)]
    keys: Option<Keys>,
    /// Where the key file is. `None` keeps the key in memory only.
    #[serde(skip)]
    key_path: Option<PathBuf>,
    /// The data directory, absolute, to keep backups out of it.
    #[serde(skip)]
    data_dir: Option<PathBuf>,
    #[serde(skip)]
    pub(crate) chores: Vec<Chore>,
    #[serde(skip)]
    restore_test: RestoreTest,
    /// When each registry was last asked to answer, by address.
    #[serde(skip)]
    probed: BTreeMap<String, Timestamp>,
    #[serde(skip)]
    can_probe: bool,
}

impl State {
    pub fn take_chores(&mut self) -> Vec<Chore> {
        std::mem::take(&mut self.chores)
    }

    /// Where Havn keeps its data. `None`: in memory only.
    pub(crate) fn data_dir(&self) -> Option<&Path> {
        self.data_dir.as_deref()
    }
}

/// What becomes of the restore test that is due. One that a restart cut off
/// is begun again.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum RestoreTest {
    #[default]
    Begins,
    Running,
    /// It did not work. What the next backup writes is tried next.
    AfterNextBackup,
}

/// Where Havn's own backup goes.
#[derive(Clone, Debug)]
pub enum Target {
    Folder(PathBuf),
    Elsewhere(Elsewhere),
}

impl Target {
    fn is(&self, other: &Self) -> bool {
        match (self, other) {
            (Target::Folder(one), Target::Folder(other)) => one == other,
            (Target::Elsewhere(one), Target::Elsewhere(other)) => one.is(other),
            _ => false,
        }
    }
}

/// File or network work for the engine to carry out off the tick.
#[derive(Clone, Debug)]
pub enum Chore {
    /// Writes a backup of the data directory into `target`.
    Backup {
        data_dir: PathBuf,
        keys: Keys,
        target: Target,
        at: Timestamp,
        /// Files of the data directory to leave out.
        leave: BTreeSet<PathBuf>,
    },
    /// Unlocks and reads back the newest backup in `target`.
    RestoreTest {
        data_dir: PathBuf,
        keys: Keys,
        target: Target,
        at: Timestamp,
    },
    /// Adds up how much a backup of the data directory holds.
    Measure { data_dir: PathBuf },
    /// Asks a registry whether it answers and takes its account.
    Probe {
        address: String,
        auth: Option<RegistryAuth>,
    },
    /// Gets a newer version of Havn a step further.
    Update {
        updater: Arc<dyn Updater>,
        step: update::Step,
    },
}

/// How a chore ended.
#[derive(Clone, Debug)]
pub enum Done {
    Backup {
        target: Target,
        came: Visit<Written>,
    },
    /// Which archive was read back, or why the newest is of no use. That the
    /// target could not be reached says nothing about what is in it.
    RestoreTest {
        target: Target,
        came: Visit<Result<String, String>>,
    },
    /// In bytes.
    Measure(Result<u64, String>),
    Probe {
        address: String,
        result: Result<(), String>,
    },
    Update(update::Done),
}

impl Chore {
    /// Whether the state should be on disk before the chore starts.
    pub fn wants_fresh_state(&self) -> bool {
        matches!(
            self,
            Chore::Backup { .. }
                | Chore::Measure { .. }
                | Chore::Update {
                    step: update::Step::Place(_),
                    ..
                }
        )
    }

    /// Carries the chore out. File work runs on a thread of its own.
    pub async fn perform(self, probe: Option<Arc<dyn RegistryProbe>>) -> Done {
        match self {
            Chore::Backup {
                data_dir,
                keys,
                target,
                at,
                leave,
            } => {
                let came = match &target {
                    Target::Folder(to) => {
                        let to = to.clone();
                        here(move || backup::write(&data_dir, &keys, &to, at, &leave)).await
                    }
                    Target::Elsewhere(place) => {
                        place
                            .visit(|files| async move {
                                backup::elsewhere::write(&*files, &data_dir, keys, at, leave).await
                            })
                            .await
                    }
                };
                Done::Backup { target, came }
            }
            Chore::RestoreTest {
                data_dir,
                keys,
                target,
                at,
            } => {
                let came = match &target {
                    Target::Folder(from) => {
                        let from = from.clone();
                        let test = move || {
                            if !from.is_dir() {
                                return Err(format!("the folder {} is not there", from.display()));
                            }
                            let tested = backup::test_restore(&from, &keys, at);
                            Ok(tested.map(|archive| archive.display().to_string()))
                        };
                        here(test).await
                    }
                    Target::Elsewhere(place) => {
                        place
                            .visit(|files| async move {
                                backup::elsewhere::test_restore(&*files, &data_dir, keys, at).await
                            })
                            .await
                    }
                };
                Done::RestoreTest { target, came }
            }
            Chore::Measure { data_dir } => {
                let size = move || backup::data_size(&data_dir).map_err(|error| error.to_string());
                Done::Measure(blocking(size).await)
            }
            Chore::Probe { address, auth } => {
                let result = match probe {
                    Some(probe) => probe.check(&address, auth.as_ref()).await,
                    None => Ok(()),
                };
                Done::Probe { address, result }
            }
            Chore::Update { updater, step } => Done::Update(step.perform(&*updater).await),
        }
    }
}

/// What came of file work in a folder on this server.
async fn here<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Visit<T> {
    Visit {
        host_key: None,
        result: blocking(work).await,
    }
}

// ---- start ----

/// Sets the area up as Havn starts: the installation's settings, the key
/// (made on the first start), and what a restart cut off.
pub fn start(
    world: &mut World,
    installation: system::Installation,
    data_dir: Option<&Path>,
    can_probe: bool,
) -> Result<(), KeyError> {
    let now = world.now();
    let fresh = !world.system.set_up;
    // Written out whole, so what the pages show can be used anywhere.
    let data_dir = data_dir.map(|dir| std::path::absolute(dir).unwrap_or_else(|_| dir.to_owned()));
    let (keys, made, path) = match &data_dir {
        Some(dir) => {
            let path = dir.join(KEY_FILE);
            // A new key would open none of them, and starting would hide it.
            if !path.exists() && holds_secrets(world) {
                return Err(KeyError::Missing { path });
            }
            let (keys, made) = Keys::load_or_create(&path)?;
            (keys, made, Some(path))
        }
        None => (Keys::generate(), true, None),
    };
    if let Some(dir) = &data_dir {
        // A file on its way to another server when Havn stopped.
        let _ = std::fs::remove_dir_all(dir.join(backup::PASSING_DIR));
    }
    let earlier_kept = keys.earlier.len() as u32;
    let updating = world.data.system.update.is_running();
    let state = &mut world.system;
    state.keys = Some(keys);
    state.data_dir.clone_from(&data_dir);
    state.key_path = path.clone();
    state.can_probe = can_probe;
    // The backup of an hour that began while Havn was updated is still to be
    // made: see `tick`.
    if !updating {
        state.backup_hour = now.as_millis() / 3_600_000;
    }
    if fresh {
        state.set_up = true;
        // A fresh installation keeps the rule that costs nothing. The
        // others would stop the first deploy of a new installation: a list
        // of registries is empty, a second admin may not exist yet.
        world.data.system.rules_on = vec![Rule::NoPrivileged];
    }

    let system = &mut world.data.system;
    system.installation = system::Installation {
        // The folder the engine really uses, whatever the settings said.
        data_dir: data_dir.as_ref().map_or_else(
            || "(in memory only)".to_owned(),
            |dir| dir.display().to_string(),
        ),
        url: world.setting.origin.clone(),
        ..installation
    };
    system.key.path = path.map_or_else(
        || "(in memory only: this Havn keeps nothing on disk)".to_owned(),
        |path| path.display().to_string(),
    );
    if made {
        system.key.changed = now;
        system.key.copy = None;
    }
    if system.key.earlier_kept != earlier_kept {
        // The key file is newer or older than this state, and so the copy
        // on record may be one of another key.
        system.key.earlier_kept = earlier_kept;
        system.key.copy = None;
    }
    if system.backup.running_since.take().is_some() {
        let target = system.backup.target.clone().unwrap_or_default();
        let why = format!("Havn restarted while it was copying to {target}. Nothing was copied.");
        system.backup.fail(now, why);
    }
    if world.data.system.holds_back() {
        copies::dumps::look_for_more(world);
    }
    update::start(world);
    measure(world);
    Ok(())
}

/// The backups a restored Havn takes are numbered from the minute it was
/// restored in, counted from the beginning of 2026.
const NUMBERED_FROM: Timestamp = Timestamp::from_millis(1_767_225_600_000);

/// This Havn starts for the first time since it was restored from a backup.
///
/// Files at the backup targets are named by number, and the old Havn went on
/// counting after the archive was made. So the numbers go on from where
/// neither it nor another Havn restored from the same archive comes: no
/// backup of theirs is ever overwritten, or taken for one to delete.
pub fn restored(world: &mut World, restored: system::Restored) {
    let minutes = restored.at.duration_since(NUMBERED_FROM).as_secs() / 60;
    let last = u32::try_from(minutes).unwrap_or(0);
    databases::restored(world, last);
    volumes::restored(world, last);
    copies::buckets::restored(world);
    world.data.system.was_restored(restored);
}

// ---- commands ----

pub fn exec(world: &mut World, command: Cmd) -> Outcome {
    let now = world.now();
    match command {
        Cmd::CheckUpdates => update::check(world),
        Cmd::Update => update::begin(world),
        Cmd::UpdateAgent { node } => {
            if !world.data.cluster.known_node(&node)?.control_plane {
                return Refusal::err(
                    Why::Refused,
                    format!(
                        "Havn does not update the agents of other servers. Run the installer on {node}: it puts {} in place, and the containers there go on meanwhile.",
                        world.data.system.version
                    ),
                );
            }
            Refusal::err(
                Why::Conflict,
                format!(
                    "The agent on {node} is part of Havn itself, so it is already on {}. Updating Havn updates it too.",
                    world.data.system.version
                ),
            )
        }
        Cmd::BackUpNow => back_up_now(world),
        Cmd::SetBackupTarget { address, login } => set_backup_target(world, address.trim(), login),
        Cmd::TakeOver => {
            let taken_over = world.data.system.take_over()?;
            // The old one may have gone on until a moment ago.
            copies::dumps::look_for_more(world);
            Ok(taken_over)
        }
        Cmd::ConfirmKeyCopy => {
            let by = world.actor.name.clone();
            Ok(world.data.system.confirm_key_copy(by, now))
        }
        Cmd::ForgetKeyCopy => world.data.system.forget_key_copy(),
        Cmd::ChangeKey => change_key(world),
        Cmd::AddRegistry {
            address,
            user,
            token,
            expires,
        } => add_registry(world, &address, &user, &token, expires),
        Cmd::RotateRegistry {
            address,
            token,
            expires,
        } => rotate_registry(world, &address, &token, expires),
        Cmd::RemoveRegistry { address } => remove_registry(world, &address),
        Cmd::SetRule { rule, on } => world.data.system.set_rule(rule, on),
        Cmd::SaveFreeze { id, name, when } => save_freeze(world, id, name.trim(), when),
        Cmd::RemoveFreeze { id } => world.data.system.remove_freeze(id, now),
        // The person's own account (passkeys, sessions, notifications)
        // and signing in are answered by the identity area.
        account @ (Cmd::AddPasskey { .. }
        | Cmd::RemovePasskey { .. }
        | Cmd::SignOutLogin { .. }
        | Cmd::SignOutOthers
        | Cmd::SetNotify { .. }
        | Cmd::SetQuietHours { .. }
        | Cmd::SignOutCli
        | Cmd::Attempt) => crate::account::exec(world, account),
    }
}

fn save_freeze(world: &mut World, id: Option<u32>, name: &str, when: When) -> Outcome {
    let now = world.now();
    let system = &mut world.data.system;
    system.check_freeze(id, name, &when, now)?;
    let id = id.unwrap_or_else(|| {
        let last = &mut world.system.last_freeze;
        let known = system.freezes.iter().map(|freeze| freeze.id);
        *last = known.fold(*last, u32::max) + 1;
        *last
    });
    let name = name.to_owned();
    Ok(system.put_freeze(Freeze { id, name, when }, now))
}

fn back_up_now(world: &mut World) -> Outcome {
    world.data.system.check_backup()?;
    if world.system.data_dir.is_none() {
        return Refusal::err(
            Why::Refused,
            "This Havn keeps its state in memory only, so there is nothing to back up.",
        );
    }
    begin_backup(world);
    Ok(Receipt::silent())
}

/// Where the backup goes, or why Havn cannot go there. `None` while no
/// target is set.
fn target(world: &World) -> Option<Result<Target, String>> {
    let backup = &world.data.system.backup;
    let address = backup.target.as_ref()?;
    Some(match target::parse(address) {
        Ok(place) if place.is_elsewhere() => {
            let secret = world.system.target_secret.as_ref();
            world
                .elsewhere(address, backup.account.as_ref(), secret, TARGET_SECRET)
                .map(Target::Elsewhere)
        }
        // An address an earlier Havn took is a folder, as it was then.
        _ => Ok(Target::Folder(PathBuf::from(address))),
    })
}

/// Starts a backup to the target, if there is one, no backup runs, and this
/// Havn does not hold back.
fn begin_backup(world: &mut World) {
    let now = world.now();
    let (Some(data_dir), Some(keys)) = (world.system.data_dir.clone(), world.system.keys.clone())
    else {
        return;
    };
    let system = &mut world.data.system;
    if system.backup.running_since.is_some() || system.holds_back() {
        return;
    }
    match target(world) {
        None => {}
        Some(Err(why)) => backup_failed(world, &why),
        Some(Ok(target)) => {
            world.data.system.backup.running_since = Some(now);
            let leave = copies::dumps::safe_elsewhere(world);
            world.system.chores.push(Chore::Backup {
                data_dir,
                keys,
                target,
                at: now,
                leave,
            });
        }
    }
}

fn backup_failed(world: &mut World, why: &str) {
    let now = world.now();
    let backup = &mut world.data.system.backup;
    let target = backup.target.clone().unwrap_or_default();
    tracing::warn!(%target, %why, "Havn's own backup failed");
    let why = format!(
        "Havn could not write to {target}: {} Nothing was copied.",
        said(why)
    );
    backup.fail(now, why);
}

/// Has the size of the data directory looked up, which the page shows.
fn measure(world: &mut World) {
    if let Some(data_dir) = world.system.data_dir.clone() {
        world.system.chores.push(Chore::Measure { data_dir });
    }
}

fn set_backup_target(world: &mut World, address: &str, login: Option<Login>) -> Outcome {
    let (place, login) = target::check(target::parse(address), login)?;
    if let (Address::Folder(folder), Some(data_dir)) = (&place, &world.system.data_dir)
        && Path::new(folder).starts_with(data_dir)
    {
        return Refusal::err(
            Why::Invalid,
            "That folder is inside Havn's data directory, so it would be lost with it. Give a folder on another disk or a mounted network share.",
        );
    }
    let (account, secret) = world.seal_login(login, TARGET_SECRET)?.unzip();
    let moved = world.data.system.back_up_to(address, account)?;
    world.system.target_secret = secret;
    // While one to the old target runs, `settle` starts it after that.
    begin_backup(world);
    Ok(moved)
}

/// Whether anything locked with the key is kept, in any area.
fn holds_secrets(world: &World) -> bool {
    !world.system.tokens.is_empty()
        || world.system.target_secret.is_some()
        || world.config.holds_secrets()
        || world.databases.holds_secrets()
        || world.copies.holds_secrets()
        || world.builds.holds_secrets()
        || world.storage.holds_secrets()
        || world.insight.alerts.channels.holds_secrets()
}

impl World {
    /// Locks `plain` with the installation's key, bound to `context`, what
    /// it is for: a sealed value moved to another place does not open.
    /// `None` while no key is loaded.
    pub(crate) fn seal(&self, plain: &str, context: &str) -> Option<Sealed> {
        let keys = self.system.keys.as_ref()?;
        Some(Sealed::lock(&keys.current, plain, context))
    }

    /// Opens what [`World::seal`] locked for `context`, or `None`.
    pub(crate) fn unseal(&self, sealed: &Sealed, context: &str) -> Option<String> {
        self.system.keys.as_ref()?.unlock(sealed, context)
    }
}

/// Opens a secret locked with one key and locks it with another; `None`
/// if it does not open. Areas re-lock what they keep through this.
pub(crate) type Relock<'a> = dyn Fn(&Sealed, &str) -> Option<Sealed> + 'a;

fn change_key(world: &mut World) -> Outcome {
    world.data.system.check_key_change()?;
    let Some(keys) = world.system.keys.as_ref() else {
        return Refusal::err(Why::Failed, "Havn has no key loaded. Nothing was changed.");
    };
    // Everything is locked again first, and only kept once the new key is
    // safely on disk: a failure leaves the old key and secrets as they were.
    let changed = keys.changed();
    let relock = |sealed: &Sealed, context: &str| {
        let plain = keys.unlock(sealed, context)?;
        Some(Sealed::lock(&changed.current, &plain, context))
    };
    let failed = |what: String| {
        Refusal::new(
            Why::Failed,
            format!("{what} does not unlock with the current key. Nothing was changed."),
        )
    };
    let variables = world.config.relocked(&relock).map_err(failed)?;
    let passwords = world.databases.relocked(&relock).map_err(failed)?;
    let copies = world.copies.relocked(&relock).map_err(failed)?;
    let repository_tokens = world.builds.relocked(&relock).map_err(failed)?;
    let certificates = world.config.certs.relocked(&relock).map_err(failed)?;
    let dns_credentials = world.config.dns.relocked(&relock).map_err(failed)?;
    let storage_keys = world.storage.relocked(&relock).map_err(failed)?;
    let channels = &world.insight.alerts.channels;
    let channels = channels.relocked(&relock).map_err(failed)?;
    let mut tokens = BTreeMap::new();
    for (address, sealed) in &world.system.tokens {
        let sealed = relock(sealed, &token_context(address))
            .ok_or_else(|| failed(format!("The token for {address}")))?;
        tokens.insert(address.clone(), sealed);
    }
    let target_secret = world.system.target_secret.as_ref();
    let target_secret = remote::relocked(target_secret, &relock, TARGET_SECRET).map_err(failed)?;
    if let Some(path) = &world.system.key_path
        && let Err(error) = changed.write(path)
    {
        return Refusal::err(
            Why::Failed,
            format!("Havn could not write the new key: {error}. The key is unchanged."),
        );
    }
    world.system.keys = Some(changed);
    world.system.tokens = tokens;
    world.system.target_secret = target_secret;
    world.config.relock_with(variables);
    world.databases.relock_with(passwords);
    world.copies.relock_with(copies);
    world.builds.relock_with(repository_tokens);
    world.config.certs.relock_with(certificates);
    world.config.dns.relock_with(dns_credentials);
    world.storage.relock_with(storage_keys);
    world.insight.alerts.channels = channels;
    let now = world.now();
    Ok(world.data.system.key_changed(now))
}

fn token_context(address: &str) -> String {
    format!("registry token for {address}")
}

fn add_registry(
    world: &mut World,
    address: &str,
    user: &str,
    token: &str,
    expires: Option<Timestamp>,
) -> Outcome {
    let (address, user) = (address.trim().to_owned(), user.trim().to_owned());
    let system = &world.data.system;
    system.check_new_registry(&address, &user, token)?;
    let anonymous = user.is_empty();
    if !anonymous {
        lock_token(world, &address, token)?;
    }
    world.data.system.registries.push(Registry {
        address: address.clone(),
        user,
        built_in: false,
        unreachable_since: None,
        trouble: None,
        token_expires: expires.filter(|_| !anonymous),
        pull_limit: None,
    });
    let checking = probe_now(world, &address);
    Ok(Receipt::note(match (anonymous, checking) {
        (true, _) => format!("Added {address} without an account. Pulls from it are limited."),
        (false, true) => format!(
            "Added {address}. Havn is signing in to check that the token works; the list says so if it does not."
        ),
        (false, false) => format!("Added {address}."),
    }))
}

fn lock_token(world: &mut World, address: &str, token: &str) -> Result<(), Refusal> {
    let Some(sealed) = world.seal(token, &token_context(address)) else {
        return Refusal::err(
            Why::Failed,
            "Havn has no key loaded, so it cannot store a token. Nothing was changed.",
        );
    };
    world.system.tokens.insert(address.to_owned(), sealed);
    Ok(())
}

fn rotate_registry(
    world: &mut World,
    address: &str,
    token: &str,
    expires: Option<Timestamp>,
) -> Outcome {
    world.data.system.check_new_token(address, token)?;
    lock_token(world, address, token)?;
    if let Some(registry) = world.data.system.registry_mut(address) {
        registry.token_expires = expires;
    }
    probe_now(world, address);
    Ok(Receipt::note(format!(
        "{address} has a new token. The old one is forgotten."
    )))
}

fn remove_registry(world: &mut World, address: &str) -> Outcome {
    let removed = (world.data.system).remove_registry(address, &world.data.apps)?;
    world.system.tokens.remove(address);
    world.system.probed.remove(address);
    Ok(removed)
}

// ---- registries and pulls ----

/// The account to pull `image` with: that of the listed registry it comes
/// from, if Havn holds one.
pub fn pull_auth(world: &World, image: &str) -> Option<RegistryAuth> {
    let registry = rules::registry_of(&world.data.system.registries, image)?;
    auth_for(world, registry)
}

fn auth_for(world: &World, registry: &Registry) -> Option<RegistryAuth> {
    if registry.user.is_empty() {
        return None;
    }
    let sealed = world.system.tokens.get(&registry.address)?;
    let password = world.unseal(sealed, &token_context(&registry.address))?;
    Some(RegistryAuth {
        username: registry.user.clone(),
        password,
    })
}

/// Asks the registry at `address` to answer, now. Says whether it will be
/// asked: not when this Havn has no way to reach registries.
fn probe_now(world: &mut World, address: &str) -> bool {
    if !world.system.can_probe {
        return false;
    }
    let Some(registry) = world.data.system.registry(address) else {
        return false;
    };
    let auth = auth_for(world, registry);
    let now = world.now();
    world.system.probed.insert(address.to_owned(), now);
    world.system.chores.push(Chore::Probe {
        address: address.to_owned(),
        auth,
    });
    true
}

// ---- time passes ----

/// The server's clock was ahead: registries asked at a time that is still
/// to come are asked again.
pub fn clock_set_back(world: &mut World) {
    let now = world.now();
    world.system.probed.retain(|_, at| *at <= now);
    update::clock_set_back(world);
}

pub fn tick(world: &mut World) {
    let now = world.now();
    update::tick(world);

    // Every hour on the hour: how much there is to back up, and the backup.
    // An update would cut it off, so it is made after that. A clock that was
    // ahead and was set right does not stop them, nor the restore test.
    let hour = now.as_millis() / 3_600_000;
    if hour != world.system.backup_hour && !world.data.system.update.is_running() {
        world.system.backup_hour = hour;
        measure(world);
        begin_backup(world);
    }

    // The restore test: every Sunday at 04:00, once there is a backup of
    // this Havn's own.
    let civil = world.data.system.installation.clock().civil(now);
    let day = now.as_millis().div_euclid(86_400_000);
    let has_one = world.data.system.backup.last.is_some() && !world.data.system.holds_back();
    if civil.weekday == RESTORE_TEST_DAY
        && civil.hour == RESTORE_TEST_HOUR
        && day != world.system.restore_test_day
        && has_one
    {
        world.system.restore_test_day = day;
        world.system.restore_test_due.get_or_insert(now);
        // Also when an earlier one waits for a backup.
        if world.system.restore_test == RestoreTest::AfterNextBackup {
            world.system.restore_test = RestoreTest::Begins;
        }
    }
    let begins = world.system.restore_test == RestoreTest::Begins;
    if world.system.restore_test_due.is_some() && begins && has_one {
        begin_restore_test(world);
    }

    // Registries are asked again now and then whether they answer.
    let due: Vec<String> = world
        .data
        .system
        .registries
        .iter()
        .filter(|registry| {
            world.system.probed.get(&registry.address).is_none_or(|at| {
                now.duration_since(*at) >= Duration::from_secs(PROBE_EVERY_SECS as u64)
            })
        })
        .map(|registry| registry.address.clone())
        .collect();
    for address in due {
        probe_now(world, &address);
    }
}

/// Whether backups still go to `target`.
fn is_still(world: &World, target: &Target) -> bool {
    matches!(self::target(world), Some(Ok(current)) if current.is(target))
}

fn begin_restore_test(world: &mut World) {
    let (Some(data_dir), Some(keys)) = (world.system.data_dir.clone(), world.system.keys.clone())
    else {
        return;
    };
    match target(world) {
        None => {}
        Some(Ok(target)) => {
            world.system.restore_test = RestoreTest::Running;
            world.system.chores.push(Chore::RestoreTest {
                data_dir,
                keys,
                target,
                at: world.now(),
            });
        }
        Some(Err(why)) => restore_test_not_made(world, why),
    }
}

/// The restore test could not be made, for `why`. That says nothing about
/// the backups, unless it goes on: then nobody knows whether they are good.
fn restore_test_not_made(world: &mut World, why: String) {
    world.system.restore_test = RestoreTest::AfterNextBackup;
    let (now, due) = (world.now(), world.system.restore_test_due);
    if due.is_some_and(|due| now.duration_since(due) >= RESTORE_TEST_LATE) {
        let why = format!("it could not be fetched for a day: {why}");
        return restore_test_failed(world, why);
    }
    tracing::warn!(%why, "the restore test could not be made and is tried again");
}

fn restore_test_failed(world: &mut World, why: String) {
    tracing::warn!(%why, "the restore test failed");
    world.system.restore_test = RestoreTest::AfterNextBackup;
    let now = world.now();
    let backup = &mut world.data.system.backup;
    backup.restore_tested = None;
    backup.restore_failed = Some((now, why));
}

/// Takes in how a chore ended.
pub fn settle(world: &mut World, done: Done) {
    let now = world.now();
    match done {
        Done::Backup { target, came } => {
            world.data.system.backup.running_since = None;
            if !is_still(world, &target) {
                // The target changed meanwhile: what was written says
                // nothing about the new one, which has waited for its turn.
                begin_backup(world);
                return;
            }
            let backup = &mut world.data.system.backup;
            remote::pin(&mut backup.account, came.host_key);
            match came.result {
                Ok(written) => {
                    backup.last = Some(now);
                    backup.size = ByteSize(written.bytes);
                    backup.failing = None;
                    if world.system.restore_test == RestoreTest::AfterNextBackup {
                        world.system.restore_test = RestoreTest::Begins;
                    }
                }
                Err(why) => backup_failed(world, &why),
            }
        }
        Done::RestoreTest { target, came } => {
            if !is_still(world, &target) {
                world.system.restore_test = RestoreTest::AfterNextBackup;
                return;
            }
            let backup = &mut world.data.system.backup;
            remote::pin(&mut backup.account, came.host_key);
            match came.result {
                Ok(Ok(archive)) => {
                    tracing::info!(%archive, "the restore test read the newest backup back");
                    backup.restore_tested = Some(now);
                    backup.restore_failed = None;
                    world.system.restore_test_due = None;
                    world.system.restore_test = RestoreTest::Begins;
                }
                Ok(Err(why)) => restore_test_failed(world, why),
                Err(why) => restore_test_not_made(world, why),
            }
        }
        Done::Measure(Ok(bytes)) => {
            world.data.system.backup.data = ByteSize(bytes);
        }
        Done::Measure(Err(why)) => {
            tracing::warn!(%why, "could not look up the size of the data directory");
        }
        Done::Probe { address, result } => {
            if let Some(registry) = world.data.system.registry_mut(&address) {
                match result {
                    Ok(()) => {
                        registry.unreachable_since = None;
                        registry.trouble = None;
                    }
                    Err(trouble) => {
                        registry.unreachable_since.get_or_insert(now);
                        registry.trouble = Some(trouble);
                    }
                }
            }
        }
        Done::Update(done) => update::settle(world, done),
    }
}

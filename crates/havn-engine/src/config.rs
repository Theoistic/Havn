//! An app's settings: variables and secrets, domains, and how it runs.
//!
//! Ported from `ui/demo/src/config.rs`, whose validation and refusals are
//! the specification. What is real:
//!
//! - variables are saved as pending and go live together as a release,
//!   which is a settings-only deploy through the deploy path, so the new
//!   containers really get the new environment ([`variables`]);
//! - secret values never enter the snapshot or the state file in clear:
//!   they are sealed with the installation's key ([`crate::secrets`]),
//!   and a revealed one is shown only to the person who asked;
//! - which processes an app has, what they run, their replica bounds and
//!   their CPU and memory limits ([`processes`]);
//! - health check settings (used by `readiness.rs`; the grace is what a
//!   stopping container gets) and who the advisor may act for
//!   ([`runtime`]);
//! - volumes, which its containers keep their files on ([`volumes`]);
//! - domains and redirects are stored and checked, and reach the reverse
//!   proxy's routing table through [`World::routes`] ([`domains`]);
//! - where a name points is looked up, and its certificate is uploaded or
//!   got from Let's Encrypt and renewed; the proxy serves it ([`certs`]);
//! - wildcards, the one over every app's default address among them, are
//!   proven with the credential of a DNS provider ([`dns`]).
//!
//! What waits for something else is refused in words that say so:
//! limiting who reaches an app.

mod certs;
mod dns;
mod domains;
mod processes;
mod runtime;
mod variables;
pub(crate) mod volumes;

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use havn_ui_contract::data::apps::ProcessRelease;
use havn_ui_contract::data::config::{Access, AppConfig, Cmd, HAVN, Health, Revealed, Variable};
use havn_ui_contract::data::{Outcome, Refusal, Snapshot};
use serde::{Deserialize, Serialize};

use crate::system::Relock;
use crate::tls::News;
use crate::world::World;

pub(crate) use certs::{certificates, clock_set_back, take_own_addresses};
pub(crate) use dns::remember as remember_dns_record;
pub use domains::Route;
pub(crate) use processes::release_ended;
pub use variables::environment;
pub(crate) use variables::secret_values;

/// What this area keeps to itself: never sent to a browser.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct State {
    /// Each app's secret values, sealed with the installation's key, and
    /// what each of its releases was given.
    #[serde(default)]
    secrets: BTreeMap<String, variables::Secrets>,
    /// Each app's live release when this area last looked, to notice a new
    /// one going live.
    #[serde(default)]
    live_seen: BTreeMap<String, u32>,
    /// Changes of processes on their way to going live with a deploy, by
    /// app.
    #[serde(default)]
    process_releases: BTreeMap<String, ProcessRelease>,
    /// The secret each person last asked for, by viewer, readable for a
    /// short while. In memory only: a shown secret is never written to
    /// disk, and only the one who asked is shown it.
    #[serde(skip)]
    revealed: BTreeMap<String, Revealed>,
    /// Deleted volumes the container engine was asked to delete.
    #[serde(skip)]
    volumes_asked: volumes::Asked,
    /// Certificates, their keys sealed, and the Let's Encrypt account.
    #[serde(default)]
    pub(crate) certs: certs::Keep,
    /// The credentials of DNS providers, sealed, and the records put with
    /// them.
    #[serde(default)]
    pub(crate) dns: dns::Keep,
}

impl State {
    /// Whether anything sealed is kept, which only the key can open.
    pub fn holds_secrets(&self) -> bool {
        self.secrets.values().any(variables::Secrets::holds_any)
            || self.certs.holds_secrets()
            || self.dns.holds_secrets()
    }

    /// Every secret value locked again by `relock`, to be kept with
    /// [`State::relock_with`]; or the first one that did not open.
    pub(crate) fn relocked(
        &self,
        relock: &Relock<'_>,
    ) -> Result<BTreeMap<String, variables::Secrets>, String> {
        variables::relocked(&self.secrets, relock)
    }

    pub(crate) fn relock_with(&mut self, secrets: BTreeMap<String, variables::Secrets>) {
        self.secrets = secrets;
    }

    /// Takes over what an earlier Havn kept in the settings of `app`: the
    /// variables of its releases.
    pub(crate) fn take_over_history(&mut self, app: String, history: Vec<(u32, Vec<Variable>)>) {
        if !history.is_empty() {
            let secrets = self.secrets.entry(app).or_default();
            secrets.variables = history.into_iter().collect();
        }
    }

    /// Takes over a change of processes an earlier Havn was releasing.
    pub(crate) fn take_over_release(&mut self, app: String, release: ProcessRelease) {
        self.process_releases.insert(app, release);
    }
}

impl fmt::Debug for State {
    // Sealed values are safe to print; a shown secret is not.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("State")
            .field("secrets", &self.secrets)
            .field("live_seen", &self.live_seen)
            .field("process_releases", &self.process_releases)
            .field("revealed", &self.revealed.keys().collect::<Vec<_>>())
            .field("volumes_asked", &self.volumes_asked)
            .field("certs", &self.certs)
            .field("dns", &self.dns)
            .finish()
    }
}

/// What this version cannot do at all.
pub fn impossible(command: &Cmd) -> Option<Refusal> {
    match command {
        Cmd::SetAccess { access, .. } if *access != Access::Public => Some(runtime::no_proxy()),
        _ => None,
    }
}

pub fn exec(world: &mut World, command: Cmd) -> Outcome {
    forget_deleted_apps(world);
    match command {
        Cmd::Stage { app, changes } => variables::stage(world, &app, changes),
        Cmd::Unstage { app, name } => variables::unstage(world, &app, &name),
        Cmd::DropMine { app } => variables::drop_mine(world, &app),
        Cmd::Release { app, seen } => variables::release(world, &app, seen),
        Cmd::Reveal { app, name } => variables::reveal(world, &app, &name),

        Cmd::AddDomain { app, host } => domains::add(world, &app, &host),
        Cmd::RemoveDomain { app, host } => domains::remove(world, &app, &host),
        Cmd::CheckDomain { app, host } => certs::check(world, &app, &host),
        Cmd::Renew { app, host } => certs::renew(world, &app, &host),
        Cmd::AddRedirect { app, from, to } => domains::add_redirect(world, &app, &from, &to),
        Cmd::RemoveRedirect { app, from } => domains::remove_redirect(world, &app, &from),
        Cmd::SetDnsCredential {
            app,
            provider,
            token,
        } => dns::set(world, &app, &provider, &token),
        Cmd::RemoveDnsCredential { app } => dns::remove(world, &app),
        Cmd::UploadCertificate {
            app,
            host,
            certificate,
            key,
        } => certs::upload(world, &app, &host, &certificate, &key),
        Cmd::UseLetsEncrypt { app, host } => certs::use_lets_encrypt(world, &app, &host),
        Cmd::SetToHttps { app, host, on } => domains::set_to_https(world, &app, &host, on),

        Cmd::SetProcess {
            app,
            process,
            min,
            max,
            cpu_millis,
            memory_mib,
        } => {
            let data = &mut world.data;
            let limits = data.set_limits(&app, &process, min, max, cpu_millis, memory_mib)?;
            processes::bring(world, &app, limits)
        }
        Cmd::AddProcess {
            app,
            process,
            command,
        } => {
            let added = world.data.add_process(&app, &process, &command)?;
            processes::bring(world, &app, added)
        }
        Cmd::SetCommand {
            app,
            process,
            command,
        } => {
            let changed = world.data.set_command(&app, &process, &command)?;
            processes::bring(world, &app, changed)
        }
        Cmd::RemoveProcess { app, process } => {
            let removed = world.data.remove_process(&app, &process)?;
            processes::bring(world, &app, removed)
        }
        Cmd::SetAdvisorApplies { app, process, on } => {
            runtime::set_advisor_applies(world, &app, &process, on)
        }
        Cmd::SetHealth { app, health } => runtime::set_health(world, &app, health),
        Cmd::AddVolume {
            app,
            process,
            mount,
            size_gib,
        } => volumes::add(world, &app, &process, &mount, size_gib),
        Cmd::RemoveVolume { app, name } => volumes::remove(world, &app, &name),
        Cmd::SetAccess { app, access } => runtime::set_access(world, &app, access),
        Cmd::SetReleaseCommand { app, command } => {
            world.app(&app)?;
            entry(world, &app).set_release_command(&command)
        }
        Cmd::SetStopFirst { app, on } => {
            world.app(&app)?;
            entry(world, &app).set_stop_first(on)
        }
    }
}

/// One second passes; `news` is what certificate jobs learnt meanwhile.
pub fn tick(world: &mut World, news: &[News]) {
    forget_deleted_apps(world);
    let now = world.now();
    world
        .config
        .revealed
        .retain(|_, revealed| revealed.until > now);
    processes::tick(world);
    variables::tick(world);
    dns::tick(world, news);
    certs::tick(world, news);
    dns::clear_up(world);
    volumes::tick(world);
}

/// Adds to `view` what belongs to `viewer` alone and is kept out of the
/// state: the secret they asked to see.
pub(crate) fn view(world: &World, viewer: &str, view: &mut Snapshot) {
    view.config.revealed = world.config.revealed.get(viewer).cloned();
}

/// Puts the variables an area manages for `app` in line with `wanted`:
/// the managed ones named in `owned` are replaced by them. A person's own
/// variable of the same name stays; what a container is given for a
/// managed name is what the managing area says ([`environment`]).
pub(crate) fn set_managed(
    world: &mut World,
    app: &str,
    owned: &[impl AsRef<str>],
    wanted: Vec<Variable>,
) {
    let config = entry(world, app);
    config.variables.retain(|variable| {
        !(variable.managed.is_some() && owned.iter().any(|name| name.as_ref() == variable.name))
    });
    config.variables.extend(wanted);
}

/// The settings of `app`, made with the defaults the first time.
fn entry<'a>(world: &'a mut World, app: &str) -> &'a mut AppConfig {
    world.data.config.of_mut(app)
}

/// Refuses unless `owner` is an app there is, or Havn itself.
fn known_owner(world: &World, owner: &str) -> Result<(), Refusal> {
    if owner != HAVN {
        world.app(owner)?;
    }
    Ok(())
}

/// Settings go with their app, which frees its domains for others, and so
/// do its volumes.
pub(crate) fn forget_deleted_apps(world: &mut World) {
    let apps = &world.data.apps;
    let known = |name: &str| apps.iter().any(|app| app.name == name);
    world.data.config.keep_apps(known, &world.actor.name);
    world.config.secrets.retain(|app, _| known(app));
    world.config.live_seen.retain(|app, _| known(app));
    world.config.process_releases.retain(|app, _| known(app));
    world.config.dns.retain(known);
    world
        .config
        .revealed
        .retain(|_, revealed| known(&revealed.app));
}

/// The readiness probe and shutdown settings for this app.
pub fn health(world: &World, app: &str) -> Health {
    world
        .data
        .config
        .of(app)
        .map(|config| config.health.clone())
        .unwrap_or_default()
}

/// How long a container of `app` gets to finish its requests when it is
/// stopped.
pub fn stop_grace(world: &World, app: &str) -> Duration {
    Duration::from_secs(u64::from(health(world, app).grace))
}

#[cfg(test)]
mod tests {
    use havn_types::{ByteSize, Timestamp};
    use havn_ui_contract::data::apps::App;
    use havn_ui_contract::data::cluster::{Container, ContainerState, History};

    use super::*;
    use crate::ops::{Op, Order};

    #[test]
    fn a_stopping_container_gets_the_grace_of_its_app() {
        let now = Timestamp::from_millis(0);
        let mut world = World::new(now);
        world.data.apps.push(App {
            name: "shop".to_owned(),
            created: now,
            processes: Vec::new(),
            releases: Vec::new(),
            live: None,
            stopped: false,
            maintenance: false,
            preview_of: None,
            windows: false,
        });
        world.data.cluster.containers.push(Container {
            id: "shop-web-r1-0".to_owned(),
            app: "shop".to_owned(),
            process: "web".to_owned(),
            command: String::new(),
            release: 1,
            node: "local".to_owned(),
            state: ContainerState::Running,
            since: now,
            volumes: Vec::new(),
            started: now,
            restarts: 0,
            restarted: None,
            last_exit: None,
            cpu: History::default(),
            cpu_limit: 0.5,
            memory: History::default(),
            memory_limit: ByteSize::mib(512),
        });
        entry(&mut world, "shop").health.grace = 7;
        world.seen.take_in("local", BTreeMap::new());
        world.stop_container("shop-web-r1-0");
        assert_eq!(
            world.take_ops(),
            [Order {
                server: "local".to_owned(),
                op: Op::Remove {
                    container: "shop-web-r1-0".to_owned(),
                    grace: Duration::from_secs(7),
                },
            }]
        );
    }
}

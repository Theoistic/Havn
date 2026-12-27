//! Per-app settings: variables, domains, scaling bounds, health checks, access.

mod certs;
mod dns;
mod domains;
mod processes;
mod runtime;
mod seed;
mod variables;
mod volumes;

use std::collections::BTreeMap;
use std::time::Duration;

use havn_types::Timestamp;
use havn_ui_core::data::apps::ProcessRelease;
use havn_ui_core::data::audit::{self, Via};
use havn_ui_core::data::config::{AppConfig, Change, Cmd, HAVN, Variable};
use havn_ui_core::data::{Outcome, Refusal};

use crate::World;

pub(crate) use processes::release_ended;
pub use seed::{cover_default_addresses, seed};

const DAY: u64 = 86_400;

/// What the simulation keeps to itself about settings.
#[derive(Clone, Debug, Default)]
pub(crate) struct Keep {
    vault: variables::Vault,
    /// The variables each release of an app went live with, for rolling
    /// back.
    history: BTreeMap<String, BTreeMap<u32, Vec<Variable>>>,
    /// Changes of processes on their way to going live with a deploy, by
    /// app.
    process_releases: BTreeMap<String, ProcessRelease>,
    /// Each app's live release at the last look.
    live_seen: BTreeMap<String, u32>,
    /// The next DNS check finds the domain pointing somewhere else.
    dns_fails: bool,
    /// Whose DNS credential is being tried, and since when.
    trying: BTreeMap<String, Timestamp>,
    /// The DNS provider rejects the next credential.
    dns_rejects: bool,
    /// The CAA record that blocks a renewal has been corrected.
    caa_fixed: bool,
    /// What is wrong with the next uploaded certificate.
    next_certificate: certs::Fault,
}

impl World {
    /// Whether the server holds a secret with this value, pending or live.
    pub fn holds_secret(&self, value: &str) -> bool {
        self.config.vault.iter().any(|(_, _, held)| held == value)
    }
}

fn entry<'a>(world: &'a mut World, app: &str) -> &'a mut AppConfig {
    world.data.config.of_mut(app)
}

/// Refuses unless `owner` is an app there is, or Havn itself.
fn known(world: &World, owner: &str) -> Result<(), Refusal> {
    if owner != HAVN {
        world.app(owner)?;
    }
    Ok(())
}

/// Puts the variables that databases give `app` in line with its links.
pub(crate) fn take_from_databases(world: &mut World, app: &str) {
    let given = world.data.names_from_databases(app);
    let wanted = world.data.variables_from_databases(app);
    let variables = &mut entry(world, app).variables;
    variables.retain(|variable| variable.managed.is_none() || !given.contains(&variable.name));
    variables.extend(wanted);
}

fn days(world: &World, days: u64) -> Timestamp {
    world.now().plus(Duration::from_secs(days * DAY))
}

pub fn exec(world: &mut World, command: Cmd) -> Outcome {
    match command {
        Cmd::Stage { app, changes } => {
            let (by, via) = (world.actor.name.clone(), world.actor.via);
            variables::stage(world, &app, changes, &by, via)
        }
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

pub fn tick(world: &mut World) {
    forget_deleted_apps(world);
    let now = world.now();
    let data = &mut world.data.config;
    data.revealed = data.revealed.take().filter(|shown| shown.until > now);
    data.rate_limited_until = data.rate_limited_until.filter(|until| *until > now);
    processes::tick(world);
    variables::tick(world);
    dns::tick(world);
    certs::tick(world);
    volumes::tick(world);
}

/// Settings go with their app, which frees its domains for others, and so
/// do its volumes.
pub(crate) fn forget_deleted_apps(world: &mut World) {
    let data = &mut *world.data;
    let known = |name: &str| data.apps.iter().any(|app| app.name == name);
    data.config.keep_apps(known, &world.actor.name);
    let keep = &mut world.config;
    keep.vault.retain(|(app, _, _)| known(app));
    keep.history.retain(|app, _| known(app));
    keep.process_releases.retain(|app, _| known(app));
    keep.live_seen.retain(|app, _| known(app));
    keep.trying.retain(|app, _| app == HAVN || known(app));
}

/// Things this area can make go wrong on request.
pub fn scenarios() -> crate::Switches {
    vec![
        ("Marin changes LOG_LEVEL of booking-api", |world| {
            let change = Change::Set {
                name: "LOG_LEVEL".to_owned(),
                value: "debug".to_owned(),
                secret: false,
            };
            if variables::stage(world, "booking-api", vec![change], "Marin J.", Via::WebUi).is_ok()
            {
                world.audit_as(
                    "Marin J.",
                    Via::WebUi,
                    "stage_variables",
                    "booking-api: LOG_LEVEL",
                    audit::Result::Succeeded,
                    "",
                );
            }
        }),
        ("The next DNS check finds the wrong address", |world| {
            world.config.dns_fails = true
        }),
        ("The DNS provider rejects the next credential", |world| {
            world.config.dns_rejects = true
        }),
        ("Let's Encrypt stops issuing for 37 minutes", |world| {
            world.data.config.rate_limited_until =
                Some(world.now().plus(Duration::from_secs(37 * 60)));
        }),
        ("The CAA record of legacy.booking is corrected", |world| {
            world.config.caa_fixed = true
        }),
        ("The next uploaded certificate has the wrong key", |world| {
            world.config.next_certificate = certs::Fault::KeyDoesNotMatch;
        }),
        (
            "The next uploaded certificate is for another domain",
            |world| {
                world.config.next_certificate = certs::Fault::OtherDomain;
            },
        ),
        ("The next uploaded certificate ends in 12 days", |world| {
            world.config.next_certificate = certs::Fault::ExpiresSoon;
        }),
    ]
}

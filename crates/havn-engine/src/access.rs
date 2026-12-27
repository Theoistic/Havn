//! Who is calling and what they may do: the engine's side of every request
//! that arrives over the network.
//!
//! The interface (`havn-api`) reads the request and asks, in this order:
//!
//! 1. [`Engine::authenticate`]: whose session cookie or token is this?
//!    No answer means the request is not signed in.
//! 2. [`Engine::admit`]: may this caller send this command? A token is
//!    held to its scope and kind; a command from a token that destroys, or
//!    loosens the rules for deploys, waits for a person instead of running,
//!    and so does an agent's that says what runs with an app's secrets or
//!    gives an app the data of another; a person may do everything.
//! 3. Then [`Engine::answer`], [`Engine::deny`] or [`Engine::hold`], as
//!    the admission said. Each writes the audit entry.
//!
//! [`Engine::view`] is what each caller is shown: the shared state, with
//! their own session and nobody else's. A token that may only deploy to
//! certain apps is shown those apps and nothing else.

use havn_ui_contract::data::admin::{Cmd as AdminCmd, Request, RequestState, Scope, TokenKind};
use havn_ui_contract::data::audit::{self, Via};
use havn_ui_contract::data::system::{self, Rule, When};
use havn_ui_contract::data::{
    Command, Describe, Outcome, Receipt, Refusal, Snapshot, Why, alerts, apps, config, databases,
    deploys, nodes, session, storage, volumes, work,
};
use havn_ui_contract::format;

use crate::engine::Engine;
use crate::identity::{self, hash};
use crate::passkeys;
use crate::world::{Actor, Through, World};

/// What a token is told that is wrong, or was revoked.
pub const UNKNOWN_TOKEN: &str = "Havn does not know this token. It may have been revoked.";

/// What the interface saw of a request, besides its proof.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Arrival {
    /// The client's address.
    pub address: String,
    /// The browser and system, in words, from the request's user agent.
    pub device: String,
    /// The request says it comes from the CLI.
    pub cli: bool,
}

/// What a request carried to say who sent it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Proof<'a> {
    /// The session cookie a browser sends by itself.
    Cookie(&'a str),
    /// A bearer token: a machine token, or the bootstrap token.
    Bearer(&'a str),
}

/// Whether a caller may send a command, as [`Engine::admit`] decides.
#[derive(Clone, Debug, PartialEq)]
pub enum Admission {
    /// Carry it out.
    Go,
    /// Outside what the caller may do: refuse, and write it down as denied.
    Deny(Refusal),
    /// A token asked for something only a person may allow: it waits.
    Hold,
}

/// The words for what a request wants, which its target follows:
/// `delete_app` is "delete the app".
fn wants(action: &str) -> String {
    match action {
        // The target that follows is the database and the statement.
        "query_database_writing" => "run this on the database",
        "rule_off" => "switch off the rule",
        // A new window does not wait, only a change to one that is there.
        "save_freeze_window" => "change the freeze window",
        "change_key" => "change the",
        "set_cleaning" => "change when Havn cleans up:",
        "clean_up_node" => "clean up the server",
        "empty_node" => "empty the server",
        "give_up_on_node" => "give up on the server",
        "nightly_backups_off" | "volume_nightly_backups_off" => "switch off the nightly backups of",
        "point_app_at_database" => "point the app",
        "remove_node" => "remove the server",
        "restore_database_over_live" => "restore over the live database",
        // The app and the backup follow.
        "restore_volume_as_new" => "restore to a new volume of",
        "restore_volume_over" => "restore over the volume",
        "rollback" => "roll back",
        // What runs follows, after the app or the container.
        "run_command" => "run a command in a fresh container of",
        "run_in_container" => "run a command in the container",
        "set_command" => "set the command of",
        "set_release_command" => "set the release command of",
        "update_havn" => "update",
        "use_lets_encrypt" => "use Let's Encrypt for",
        _ => {
            return match action.split_once('_') {
                Some((verb, rest)) => format!("{verb} the {}", rest.replace('_', " ")),
                None => action.to_owned(),
            };
        }
    }
    .to_owned()
}

/// What `command` is about, for whoever approves it. They have to see all
/// they allow, by the names and in the time their pages have, while the
/// audit log goes by [`Describe`]: the beginning of a query, a window's id.
fn shown_target(world: &World, command: &Command) -> String {
    let system = &world.data.system;
    let zone = system.installation.zone;
    let window =
        |name: &str, when: &When| format!("{name} ({})", format::lower_first(&when.describe(zone)));
    let current = |id: u32| {
        let freeze = system.freezes.iter().find(|freeze| freeze.id == id)?;
        Some(window(&freeze.name, &freeze.when))
    };
    let shown = match command {
        Command::Databases(databases::Cmd::Query { name, sql, .. }) => {
            Some(format!("{name}: {sql}"))
        }
        Command::Databases(databases::Cmd::Restore {
            name, to, backup, ..
        }) => {
            let stamp = |at| format!("{} {}", world.clock().stamp(at), zone.label());
            match backup {
                Some(id) => {
                    let database = world.data.databases.get(name);
                    let chosen = database.and_then(|database| database.may_download(*id).ok());
                    chosen.map(|backup| format!("{name}, backup {id} from {}", stamp(backup.at)))
                }
                None => Some(format!("{name}, back to {}", stamp(*to))),
            }
        }
        Command::System(system::Cmd::SetRule { rule, .. }) => Some(format!("\"{}\"", rule.label())),
        Command::System(system::Cmd::SaveFreeze {
            id: Some(id),
            name,
            when,
        }) => current(*id).map(|current| format!("{current} to {}", window(name, when))),
        Command::System(system::Cmd::RemoveFreeze { id }) => current(*id),
        Command::Work(work::Cmd::SaveJob { app, spec, .. }) => Some(format!(
            "{app} / {}: {} ({})",
            spec.name, spec.command, spec.cron
        )),
        Command::Config(
            config::Cmd::AddProcess {
                app,
                process,
                command,
            }
            | config::Cmd::SetCommand {
                app,
                process,
                command,
            },
        ) => Some(format!("{app} / {process}: {}", or_the_images(command))),
        Command::Config(config::Cmd::SetReleaseCommand { app, command })
            if !command.trim().is_empty() =>
        {
            Some(format!("{app}: {command}"))
        }
        _ => None,
    };
    shown.unwrap_or_else(|| command.describe().target)
}

/// The command of a process in words: an empty one is the image's.
fn or_the_images(command: &str) -> &str {
    match command.trim() {
        "" => "the image's own command",
        command => command,
    }
}

/// Why `kind` with `scope` may not send `command`, if it may not.
fn outside_scope(
    world: &World,
    name: &str,
    kind: TokenKind,
    scope: &Scope,
    command: &Command,
) -> Option<String> {
    // What no token does, whatever its scope.
    let never = match command {
        Command::Session(session::Cmd::Ping) => None,
        Command::Session(_) => {
            Some("a token has no session to sign in or out of, and no clock of its own")
        }
        Command::System(
            system::Cmd::AddPasskey { .. }
            | system::Cmd::RemovePasskey { .. }
            | system::Cmd::SignOutLogin { .. }
            | system::Cmd::SignOutOthers
            | system::Cmd::SignOutCli
            | system::Cmd::SetNotify { .. }
            | system::Cmd::SetQuietHours { .. }
            | system::Cmd::Attempt,
        ) => Some("passkeys, sessions and notifications belong to a person"),
        Command::System(system::Cmd::TakeOver) => {
            Some("a person sees to it that the old Havn is off before this one takes over")
        }
        // Refused rather than held: what is held is kept as it was sent, and
        // this carries the registry's token.
        Command::System(system::Cmd::AddRegistry { .. })
            if world.data.system.rule_on(Rule::AllowedRegistries) =>
        {
            Some("while images may come only from the registries listed, a person lists them")
        }
        Command::Admin(AdminCmd::LoadOlderAudit | AdminCmd::ExportAudit { .. }) => None,
        Command::Admin(AdminCmd::ApproveRequest { .. } | AdminCmd::DenyRequest { .. })
        | Command::Deploys(deploys::Cmd::Approve { .. } | deploys::Cmd::Deny { .. }) => {
            Some("only a person decides what waits for a person")
        }
        Command::Admin(_) => {
            Some("a token never changes who may sign in, nor makes or revokes tokens")
        }
        // Also because invitations go out through the email server.
        Command::Alerts(alerts::Cmd::SetUpEmail { .. } | alerts::Cmd::SetAddress { .. }) => {
            Some("a person says where alerts go, and gives the secret for it")
        }
        Command::Deploys(deploys::Cmd::Anyway { .. }) => {
            Some("only a person in the web UI deploys an image that a rule stopped")
        }
        Command::Nodes(nodes::Cmd::NewJoinToken) => {
            Some("a person lets a new server in: it gets what the apps on it know")
        }
        Command::Deploys(deploys::Cmd::SetToken { .. } | deploys::Cmd::NewHook { .. }) => {
            Some("a repository's token and a deploy hook's address are given by a person")
        }
        Command::Config(config::Cmd::Reveal { .. })
        | Command::Databases(databases::Cmd::RevealPassword { .. })
        // Both show a key's new secret to whoever sent them.
        | Command::Storage(storage::Cmd::CreateKey { .. } | storage::Cmd::RotateKey { .. })
            if kind == TokenKind::Agent =>
        {
            Some("an agent never reads secret values")
        }
        Command::Databases(databases::Cmd::Download { .. }) if kind == TokenKind::Agent => {
            Some("an agent never gets a copy of a whole database")
        }
        Command::Volumes(volumes::Cmd::Download { .. }) if kind == TokenKind::Agent => {
            Some("an agent never gets a copy of all that is on a volume")
        }
        Command::System(system::Cmd::SetBackupTarget { .. })
        | Command::Databases(databases::Cmd::SetTarget { .. } | databases::Cmd::DropTarget)
            if kind == TokenKind::Agent =>
        {
            Some(
                "where copies of everything go, and what Havn signs in with there, is a person's to say",
            )
        }
        _ => None,
    };
    if let Some(why) = never {
        return Some(why.to_owned());
    }
    match scope {
        Scope::Full => None,
        Scope::ReadOnly => (!command.describe().reads).then(|| format!("{name} may only read")),
        Scope::Deploy(apps) => {
            let app = match command {
                Command::Deploys(deploys::Cmd::Start { app, .. }) => Some(app.as_str()),
                // Which image, branch or Dockerfile is part of deploying.
                // Which repository is not: a person chose it, and Havn
                // reads it with their token.
                Command::Deploys(deploys::Cmd::Configure { setup }) => {
                    let app = &setup.app;
                    if apps.contains(app)
                        && setup.repository != world.data.work.setup(app).repository
                    {
                        return Some(format!(
                            "{name} may deploy {app}, but which repository it comes from is a person's to change"
                        ));
                    }
                    Some(app.as_str())
                }
                Command::Deploys(deploys::Cmd::Cancel { id } | deploys::Cmd::Retry { id }) => {
                    world.deploy(*id).map(|deploy| deploy.app.as_str())
                }
                // Reading, for its own apps too: what it is shown without
                // asking is narrowed the same way (`identity::view`).
                Command::Work(
                    work::Cmd::LoadLogs { app, .. } | work::Cmd::ExportLogs { app, .. },
                )
                | Command::Config(config::Cmd::CheckDomain { app, .. }) => Some(app.as_str()),
                Command::Nodes(nodes::Cmd::LoadSeries { container, .. }) => world
                    .data
                    .container(container)
                    .map(|container| container.app.as_str()),
                _ => return Some(format!("{name} may only deploy to {}", apps.join(", "))),
            };
            match app {
                Some(app) if apps.iter().any(|allowed| allowed == app) => None,
                _ => Some(format!("{name} may only deploy to {}", apps.join(", "))),
            }
        }
    }
}

fn held(id: u32) -> Receipt {
    let note =
        format!("Waiting for a person to approve it, as request {id}. Nothing was done yet.");
    Receipt::held(note, id)
}

/// Whether `command` waits for a person when a token of this `kind` sends
/// it: what destroys, a query that may change data, what loosens the rules
/// for deploys, or a token could take away what stops its own deploy, and how
/// many builds are kept to go back to. The contract calls none of the last
/// three destructive: a person is asked once per visit of the page and not
/// before every query, and the settings lose nothing by themselves.
fn needs_a_person(kind: TokenKind, command: &Command) -> bool {
    command.describe().destructive
        || (kind == TokenKind::Agent && (says_what_runs(command) || hands_data_to_an_app(command)))
        || matches!(
            command,
            Command::Databases(databases::Cmd::Query { write: true, .. })
                | Command::Nodes(nodes::Cmd::SetCleaning(_))
                | Command::System(
                    system::Cmd::SetRule { on: false, .. }
                        // Changing a window can shorten it.
                        | system::Cmd::SaveFreeze { id: Some(_), .. }
                        | system::Cmd::RemoveFreeze { .. }
                )
        )
}

/// The rollback that `command` is, if it runs one again and that can be: who
/// may not roll back may not do that either.
fn rollback_again(world: &World, command: &Command) -> Option<Command> {
    let Command::Deploys(deploys::Cmd::Retry { id }) = command else {
        return None;
    };
    let deploy = world.deploy(*id)?;
    world.data.may_run_again(deploy).ok()?;
    let (app, to) = (deploy.app.clone(), deploys::rollback_to(&deploy.source)?);
    Some(Command::Apps(apps::Cmd::Rollback { app, to }))
}

/// Whether `command` makes a command of the sender's choice run with an app's
/// secrets, which it could print or send away. A deploy does the same with
/// the code or image it brings; that is what agents are for, and the token's
/// page says so.
fn says_what_runs(command: &Command) -> bool {
    matches!(
        command,
        Command::Work(work::Cmd::RunCommand { .. } | work::Cmd::SaveJob { .. })
            | Command::Nodes(nodes::Cmd::Run { .. })
            | Command::Config(
                config::Cmd::AddProcess { .. }
                    | config::Cmd::SetCommand { .. }
                    | config::Cmd::SetReleaseCommand { .. }
            )
    )
}

/// Whether `command` gives an app of the sender's choice data that is there
/// already. An agent could deploy its own image there, which can read and
/// change all of it.
fn hands_data_to_an_app(command: &Command) -> bool {
    matches!(
        command,
        Command::Databases(databases::Cmd::Link { .. })
            | Command::Storage(storage::Cmd::Link { .. })
            | Command::Volumes(volumes::Cmd::RestoreAsNew { .. })
    )
}

/// Why this version of Havn cannot do `command` at all, whoever asks.
pub(crate) fn impossible(command: &Command) -> Option<Refusal> {
    match command {
        Command::Nodes(command) => crate::nodes::impossible(command),
        Command::Config(command) => crate::config::impossible(command),
        _ => None,
    }
}

/// Why approving `command` could only fail, whatever happens meanwhile:
/// nobody is asked for that.
fn pointless(world: &World, command: &Command) -> Option<Refusal> {
    let data = &world.data;
    let checked = match command {
        Command::Nodes(command) => nodes::check(data, command),
        Command::Work(work::Cmd::RunCommand { app, command }) => data
            .known_app(app)
            .and_then(|app| data.work.check_command(app, command.trim()).map(drop)),
        Command::Work(work::Cmd::SaveJob {
            app,
            original,
            spec,
        }) => data
            .known_app(app)
            .and_then(|_| data.work.check_job(app, original.as_deref(), spec)),
        Command::Config(config::Cmd::AddProcess {
            app,
            process,
            command,
        }) => data
            .known_app(app)
            .and_then(|app| app.with_process(process, command.trim()).map(drop)),
        Command::Config(config::Cmd::SetCommand {
            app,
            process,
            command,
        }) => data
            .known_app(app)
            .and_then(|app| app.with_command(process, command.trim()).map(drop)),
        Command::Config(config::Cmd::SetReleaseCommand { app, command }) => data
            .known_app(app)
            .and_then(|_| data.config.get(app).set_release_command(command).map(drop)),
        Command::Databases(databases::Cmd::Link { name, app }) => {
            data.known_app(app).and_then(|_| {
                let database = data.databases.get(name);
                database
                    .ok_or_else(|| databases::missing(name))?
                    .may_link(data, app)
            })
        }
        Command::Storage(storage::Cmd::Link { bucket, app }) => data
            .known_app(app)
            .and_then(|_| data.storage.may_link(bucket, app)),
        Command::Volumes(volumes::Cmd::RestoreAsNew {
            volume,
            backup,
            app,
            process,
            mount,
        }) => data.known_app(app).and_then(|app| {
            data.volume_from_backup(volume, *backup, app, process, mount)
                .map(drop)
        }),
        _ => Ok(()),
    };
    impossible(command).or_else(|| checked.err().filter(Refusal::is_final))
}

/// Whether the token called `name` may send `command`.
pub(crate) fn admit_token(world: &World, name: &str, command: &Command) -> Admission {
    let refuse = |why| Admission::Deny(Refusal::new(Why::Refused, why));
    let Some(token) = world.data.admin.token(name) else {
        return refuse(format!("There is no token called {name}. It was revoked."));
    };
    let again = rollback_again(world, command);
    let command = again.as_ref().unwrap_or(command);
    if let Some(why) = outside_scope(world, name, token.kind, &token.scope, command) {
        return refuse(format!("Outside what its token allows: {why}."));
    }
    if needs_a_person(token.kind, command) {
        Admission::Hold
    } else {
        Admission::Go
    }
}

impl Engine {
    /// Who sent a request with `proof`, as the audit log will name them,
    /// or why they count as not signed in. An ended session is gone from
    /// then on; an expired token says so in its row.
    pub fn authenticate(&self, proof: Proof<'_>, arrival: &Arrival) -> Result<Actor, String> {
        let mut world = self.world();
        let now = self.inner.clock.now();
        world.data.now = now;
        let via = if arrival.cli { Via::Cli } else { Via::Api };
        let actor = |name: &str, via, through| Actor {
            name: name.to_owned(),
            via,
            address: arrival.address.clone(),
            through,
        };
        match proof {
            Proof::Cookie(cookie) => {
                let key = hash(cookie);
                let Some(login) = world
                    .identity
                    .sessions
                    .iter()
                    .find(|login| login.key == key)
                else {
                    return Err("Your session ended. Sign in again.".to_owned());
                };
                let number = login.number;
                if login.ended(now) {
                    identity::end_session(&mut world, number);
                    let _ = self.keep(world);
                    self.changed();
                    return Err("Your session ended after a while without anything being done. Sign in again.".to_owned());
                }
                Ok(actor(
                    &login.person.clone(),
                    Via::WebUi,
                    Through::Session(number),
                ))
            }
            Proof::Bearer(secret) => {
                let key = hash(secret);
                if self.inner.bootstrap.as_deref() == Some(key.as_str()) {
                    return Ok(actor("bootstrap", via, Through::Bootstrap));
                }
                let Some(name) = world
                    .identity
                    .secrets
                    .iter()
                    .find(|(_, kept)| **kept == key)
                    .map(|(name, _)| name.clone())
                else {
                    return Err(UNKNOWN_TOKEN.to_owned());
                };
                let clock = world.clock();
                let Some(token) = world
                    .data
                    .admin
                    .tokens
                    .iter_mut()
                    .find(|token| token.name == name)
                else {
                    return Err(UNKNOWN_TOKEN.to_owned());
                };
                if let Some(expired) = token.expires.filter(|_| token.expired(now)) {
                    let date = clock.date(expired);
                    // Shown from the next tick and saved with the next save,
                    // like `last_used`: what still uses the token may try it
                    // every second.
                    token.trouble = Some(format!(
                        "Used at {} after it expired on {date}, and refused.",
                        clock.short(now, now)
                    ));
                    return Err(format!(
                        "The token {name} expired on {date}. Make a new one."
                    ));
                }
                token.last_used = Some(now);
                let via = if token.kind == TokenKind::Agent {
                    Via::Agent
                } else {
                    via
                };
                Ok(actor(&name, via, Through::Token))
            }
        }
    }

    /// Whether `actor` may send `command`. Called for every command that
    /// arrives over the network, before it is carried out; a person's
    /// command also counts as them doing something, which keeps their
    /// session going.
    pub fn admit(&self, actor: &Actor, command: &Command) -> Admission {
        let mut world = self.world();
        let now = self.inner.clock.now();
        world.data.now = now;
        match actor.through {
            Through::Trusted | Through::Bootstrap => Admission::Go,
            Through::Session(number) => {
                let Some(login) = world
                    .identity
                    .sessions
                    .iter_mut()
                    .find(|login| login.number == number)
                else {
                    return Admission::Deny(Refusal::new(
                        Why::Refused,
                        "Your session ended before this was carried out. Sign in and do it again.",
                    ));
                };
                login.last_active = now;
                login.address.clone_from(&actor.address);
                let person = login.person.clone();
                identity::touch_person(&mut world, &person);
                Admission::Go
            }
            Through::Token => admit_token(&world, &actor.name, command),
        }
    }

    /// Refuses `command` as outside what `actor` may do, and writes it
    /// down as denied.
    pub fn deny(&self, actor: &Actor, command: &Command, refusal: Refusal) -> Outcome {
        let mut world = self.world();
        world.data.now = self.inner.clock.now();
        let described = command.describe();
        identity::write(
            &mut world,
            actor,
            described.action,
            &described.target,
            audit::Result::Denied(refusal.message.clone()),
            "",
        );
        let _ = self.keep(world);
        self.changed();
        Err(refusal)
    }

    /// Holds `command` from a token for a person to approve, with the
    /// reason the token gave. Nothing happens until someone does. A token
    /// that asks again while it waits is pointed to the request it made,
    /// and one that was denied is told so. What could only fail is refused
    /// at once.
    pub fn hold(&self, actor: &Actor, command: Command, reason: Option<&str>) -> Outcome {
        let mut world = self.world();
        let now = self.inner.clock.now();
        world.data.now = now;
        let command = rollback_again(&world, &command).unwrap_or(command);
        if let Some(refusal) = pointless(&world, &command) {
            let refused = world.refuse(actor, &command, refusal);
            let _ = self.keep(world);
            self.changed();
            return refused;
        }
        let described = command.describe();
        let reason = reason
            .map(str::trim)
            .filter(|reason| !reason.is_empty())
            .map_or_else(
                || "It gave no reason.".to_owned(),
                |reason| reason.chars().take(500).collect(),
            );
        let target = shown_target(&world, &command);
        let waiting = world
            .data
            .admin
            .waiting()
            .filter(|request| request.agent == actor.name)
            .find(|request| world.identity.held.get(&request.id) == Some(&command));
        if let Some(request) = waiting {
            return Ok(held(request.id));
        }
        // The newest decision about the same thing, if it was a "no".
        let denied = world
            .data
            .admin
            .requests
            .iter()
            .filter(|request| {
                (&request.agent, request.action.as_str(), &request.target)
                    == (&actor.name, described.action, &target)
            })
            .find(|request| request.state != RequestState::Waiting)
            .and_then(|request| match &request.state {
                RequestState::Denied { by, at } => {
                    Some(format!("{by} denied this on {}.", world.clock().date(*at)))
                }
                _ => None,
            });
        world.identity.next_request += 1;
        let id = world.identity.next_request;
        world.data.admin.requests.insert(
            0,
            Request {
                id,
                agent: actor.name.clone(),
                via: actor.via,
                action: described.action.to_owned(),
                wants: wants(described.action),
                target,
                reason: reason.clone(),
                asked: now,
                state: RequestState::Waiting,
            },
        );
        world.identity.held.insert(id, command);
        identity::write(
            &mut world,
            actor,
            described.action,
            &described.target,
            audit::Result::Waiting,
            &reason,
        );
        let saved = self.keep(world);
        self.changed();
        saved?;
        Ok(match denied {
            Some(denied) => Receipt::held(
                format!("{denied} It was asked again, as request {id}. Nothing was done yet."),
                id,
            ),
            None => held(id),
        })
    }

    /// The address people open Havn at, as it was configured.
    pub fn public_origin(&self) -> &str {
        &self.inner.config.public_origin
    }

    /// The state as `actor` may see it.
    pub fn view(&self, actor: &Actor) -> (u64, Snapshot) {
        let revision = *self.inner.revision.borrow();
        let mut snapshot = identity::view(&mut self.world(), actor);
        if snapshot.capabilities.proxy {
            let routes = self.routes();
            let table = routes.borrow();
            let visible: std::collections::BTreeSet<_> =
                snapshot.apps.iter().map(|a| a.name.as_str()).collect();
            snapshot.capabilities.proxy_targets = table
                .apps
                .iter()
                .filter(|route| visible.contains(route.app.as_str()))
                .map(|route| (route.app.clone(), route.upstreams.len()))
                .collect();
        }
        (revision, snapshot)
    }

    /// The state as someone who has not signed in may see it, from
    /// `address`, with what the setup or invitation link they came with
    /// offers.
    pub fn public_view(&self, address: &str, link: Option<&str>) -> (u64, Snapshot) {
        let revision = *self.inner.revision.borrow();
        let world = self.world();
        let joining = link.map(|link| passkeys::joining(&world, link));
        (revision, identity::public(&world, address, joining))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_request_wants_is_said_in_words() {
        assert_eq!(wants("delete_app"), "delete the app");
        assert_eq!(
            wants("rotate_database_password"),
            "rotate the database password"
        );
        assert_eq!(wants("rollback"), "roll back");
        assert_eq!(wants("rule_off"), "switch off the rule");
        assert_eq!(wants("save_job"), "save the job");
        assert_eq!(wants("set_command"), "set the command of");
    }
}

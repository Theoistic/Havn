//! Client-mode commands: parse arguments, send the UI's own commands to the
//! server, print the answer.
//!
//! The CLI speaks the same contract as the web UI (`havn-ui-contract`), so
//! the two cannot differ in what they allow, refuse or write to the audit
//! log: `havn apps:create shop` is the "Create app" button.

mod databases;
mod market;
mod people;
mod scan;
mod servers;
mod storage;
mod variables;
mod volumes;

use std::time::{Duration, Instant};

use anyhow::{Context as _, bail};
use havn_api_types::{State, VIA_CLI};
use havn_client::{ClientError, HavnClient};
use havn_types::{AppName, ByteSize, ProcessName, Timestamp};
use havn_ui_contract::data::alerts::Cmd as AlertsCmd;
use havn_ui_contract::data::apps::{App, command_text};
use havn_ui_contract::data::cluster::Container;
use havn_ui_contract::data::deploys::DeployState;
use havn_ui_contract::data::{
    Command, Receipt, Snapshot, apps, config, deploys, system, target, work,
};
use havn_ui_contract::{clock, format};
use tokio::time::sleep;

use crate::cli::{ClientCommand, Connection};
use crate::settings::is_web_address;
use crate::table;
use crate::target::login;

mod alerts;
mod dns;

/// How long a wait for a deploy goes on without an answer from Havn, which
/// restarts for an update, and how often it asks meanwhile.
const PATIENCE: Duration = Duration::from_secs(120);
const PAUSE: Duration = Duration::from_secs(1);

pub async fn run(connection: &Connection, command: ClientCommand) -> anyhow::Result<()> {
    // A CI secret that is not set arrives as an empty variable.
    let token = connection.token.as_ref().filter(|token| !token.is_empty());
    let token = token.context("no token was given: set HAVN_TOKEN to one, or use --token")?;
    anyhow::ensure!(
        is_web_address(&connection.url),
        "--url (or HAVN_URL) \"{}\" is not an address of Havn: give one that begins with http:// or https://, such as https://havn.example.com",
        connection.url
    );
    let mut client = HavnClient::new(&connection.url)
        .with_via(VIA_CLI)
        .with_token(token);
    if let Some(reason) = &connection.reason {
        client = client.with_reason(reason);
    }

    match command {
        ClientCommand::AppsList => print_apps(&snapshot(&client).await?),
        ClientCommand::AppsCreate { name } => {
            let name = AppName::parse(&name)?.to_string();
            send(&client, apps::Cmd::Create { name }).await?;
        }
        ClientCommand::AppsDestroy { name, yes } => {
            if !yes {
                let data = snapshot(&client).await?;
                known(&data, &name)?;
                bail!("{}", what_goes_with(&name, &data));
            }
            send(&client, apps::Cmd::Delete { app: name }).await?;
        }
        ClientCommand::Deploy {
            app,
            image,
            git,
            push,
            branch,
            dockerfile,
            context,
            wait,
        } => {
            let state = snapshot(&client).await?;
            // What is not given stays as the app has it.
            let mut known = state.work.setup(&app);
            let mut setup = known.clone();
            if let Some(image) = image {
                setup.source = deploys::Source::Image;
                setup.image = image;
            }
            if let Some(repository) = git {
                setup.source = deploys::Source::Repository;
                setup.repository = repository;
            }
            if push {
                setup.source = deploys::Source::GitPush;
            }
            let given = [
                (branch, &mut setup.branch),
                (dockerfile, &mut setup.dockerfile),
                (context, &mut setup.context),
            ];
            for (value, part) in given {
                if let Some(value) = value {
                    *part = value;
                }
            }
            if push {
                let Some(address) = state.capabilities.push_address(&app) else {
                    bail!("{}", deploys::NO_GIT);
                };
                // An app that this token is not shown is refused by the
                // server, in its own words.
                if setup != known || state.app(&app).is_none() {
                    known = setup.clone();
                    let setup = setup.clone();
                    send(&client, deploys::Cmd::Configure { setup }).await?;
                }
                println!("To push the code, run in its repository:");
                println!("{}", deploys::push_commands(&address, &setup.branch));
                println!("{}", deploys::push_password(&app));
                if nothing_pushed(&client, &app).await? {
                    let nothing = setup.nothing_pushed();
                    // A script that waits for a deploy must not take this for one.
                    anyhow::ensure!(!wait, nothing);
                    println!("{nothing}");
                    return Ok(());
                }
            }
            let commands = match setup.to_deploy(&known) {
                Ok(commands) => commands,
                Err(refusal) => bail!("{}", refusal.message),
            };
            let mut started = None;
            for command in commands {
                started = send(&client, command).await?.deploy.or(started);
            }
            if wait {
                let id = started.context(
                    "the server did not say which deploy it started, it may be an older version",
                )?;
                follow(&client, &app, id).await?;
            }
        }
        ClientCommand::Rollback { app, release } => {
            send(&client, apps::Cmd::Rollback { app, to: release }).await?;
        }
        ClientCommand::ReleaseCommand {
            app,
            command: Some(command),
        } => {
            send(&client, config::Cmd::SetReleaseCommand { app, command }).await?;
        }
        ClientCommand::ReleaseCommand { app, command: None } => {
            let data = snapshot(&client).await?;
            known(&data, &app)?;
            let command = data.config.get(&app).release_command;
            if command.is_empty() {
                println!("No release command is set for {app}.");
            } else {
                println!("{command}");
            }
        }
        ClientCommand::StopFirst { app, on: Some(on) } => {
            send(&client, config::Cmd::SetStopFirst { app, on }).await?;
        }
        ClientCommand::StopFirst { app, on: None } => {
            let data = snapshot(&client).await?;
            known(&data, &app)?;
            if data.config.stops_first(&app) {
                println!(
                    "On: each deploy of {app} stops the old containers before it starts the new ones."
                );
            } else {
                println!("Off: the new containers of {app} start beside the old ones.");
            }
        }
        ClientCommand::ReleaseScan { app, release } => {
            scan::print(&snapshot(&client).await?, &app, release)?;
        }
        ClientCommand::JobsRun { app, job } => {
            send(&client, work::Cmd::RunJob { app, job }).await?;
        }
        ClientCommand::Logs { app } => print_logs(&snapshot(&client).await?, &app)?,
        ClientCommand::PsList { app } => print_processes(&snapshot(&client).await?, &app)?,
        ClientCommand::PsAdd {
            app,
            process,
            command,
        } => {
            let add = config::Cmd::AddProcess {
                app,
                process,
                command,
            };
            send(&client, add).await?;
        }
        ClientCommand::PsCommand {
            app,
            process,
            command,
        } => {
            let set = config::Cmd::SetCommand {
                app,
                process,
                command,
            };
            send(&client, set).await?;
        }
        ClientCommand::PsRemove { app, process, yes } => {
            if !yes {
                bail!("this stops the containers of {process} for good; add --yes to do it");
            }
            send(&client, config::Cmd::RemoveProcess { app, process }).await?;
        }
        ClientCommand::VolumesList { app } => print_volumes(&snapshot(&client).await?, &app)?,
        ClientCommand::VolumesAdd {
            app,
            process,
            mount,
            size,
        } => {
            let add = config::Cmd::AddVolume {
                app,
                process,
                mount,
                size_gib: size,
            };
            send(&client, add).await?;
        }
        ClientCommand::VolumesRemove { app, volume, yes } => {
            if !yes {
                let data = snapshot(&client).await?;
                bail!("{}", what_goes_of(&app, &volume, &data));
            }
            send(&client, config::Cmd::RemoveVolume { app, name: volume }).await?;
        }
        ClientCommand::PsRestart { app, process } => {
            send(&client, apps::Cmd::Restart { app, process }).await?;
        }
        ClientCommand::PsStop { app } => {
            send(&client, apps::Cmd::Stop { app }).await?;
        }
        ClientCommand::PsStart { app } => {
            send(&client, apps::Cmd::Start { app }).await?;
        }
        ClientCommand::PsScale { app, scale } => {
            let (process, replicas) = parse_scale(&scale)?;
            send(
                &client,
                apps::Cmd::Scale {
                    app: app.clone(),
                    process: process.to_string(),
                    replicas,
                },
            )
            .await?;
            println!("Scaled {app} {process} to {replicas}.");
        }
        ClientCommand::Fleet => print_fleet(&snapshot(&client).await?),
        ClientCommand::Update { check } => update(&client, check).await?,
        ClientCommand::BackupTarget {
            address,
            login: args,
        } => {
            let place = target::parse(&address).map_err(anyhow::Error::msg)?;
            let login = login(&args, &place)?;
            send(&client, system::Cmd::SetBackupTarget { address, login }).await?;
        }
        ClientCommand::BackupNow => {
            send(&client, system::Cmd::BackUpNow).await?;
            follow_backup(&client).await?;
        }
        ClientCommand::BackupTakeOver { yes } => {
            if !yes {
                bail!(
                    "from then on this Havn writes to the backup targets of the one it was restored from, and two that do overwrite and delete each other's backups; add --yes once the old one is off for good"
                );
            }
            send(&client, system::Cmd::TakeOver).await?;
        }
        ClientCommand::Variable(command) => variables::run(&client, command).await?,
        ClientCommand::Volume(command) => volumes::run(&client, command).await?,
        ClientCommand::Database(command) => databases::run(&client, command).await?,
        ClientCommand::Storage(command) => storage::run(&client, command).await?,
        ClientCommand::Market(command) => market::run(&client, command).await?,
        ClientCommand::Server(command) => servers::run(&client, command).await?,
        ClientCommand::Person(command) => people::run(&client, command).await?,
        ClientCommand::DnsSet {
            whose,
            provider,
            credential,
        } => dns::set(&client, whose.owner(), provider, credential).await?,
        ClientCommand::DnsRemove { whose, yes } => {
            if !yes {
                bail!(
                    "this makes Havn forget the DNS credential, and wildcard certificates are not renewed without one; add --yes to do it"
                );
            }
            let app = whose.owner();
            send(&client, config::Cmd::RemoveDnsCredential { app }).await?;
        }
        ClientCommand::AlertsChannels => alerts::print_channels(&snapshot(&client).await?),
        ClientCommand::AlertsEmail(email) => {
            alerts::set_up_email(&client, email).await?;
        }
        ClientCommand::AlertsAddress { address, channel } => {
            alerts::set_address(&client, address, channel).await?;
        }
        ClientCommand::AlertsOn { channel } => alerts::switch(&client, channel, true).await?,
        ClientCommand::AlertsOff { channel } => alerts::switch(&client, channel, false).await?,
        ClientCommand::AlertsTest { channel } => alerts::test(&client, channel).await?,
        ClientCommand::AlertsRemove { channel, yes } => {
            let name = channel.label().to_owned();
            if !yes {
                bail!(
                    "this makes Havn forget where {name} goes, with its secret; add --yes to do it"
                );
            }
            send(&client, AlertsCmd::RemoveChannel { name }).await?;
        }
    }
    Ok(())
}

/// Sends one command and prints what the server said. A refusal is an
/// error, with the server's own words. So is a command that waits for a
/// person: a script must not go on as if it was carried out.
async fn send(client: &HavnClient, command: impl Into<Command>) -> anyhow::Result<Receipt> {
    let receipt = match client.command(1, &command.into()).await? {
        Ok(receipt) => receipt,
        Err(refusal) => bail!("{}", refusal.message),
    };
    match &receipt.note {
        Some(note) if receipt.held.is_some() => bail!("{note}"),
        Some(note) => println!("{note}"),
        None => {}
    }
    Ok(receipt)
}

async fn snapshot(client: &HavnClient) -> anyhow::Result<Snapshot> {
    Ok(client.snapshot().await?.snapshot)
}

/// The state after the one at `after`. While Havn cannot be reached it is
/// asked again, for as long as [`PATIENCE`]: a deploy goes on without this
/// command, and through a restart of Havn.
async fn next_state(client: &HavnClient, after: Option<u64>) -> anyhow::Result<State> {
    let mut lost = None;
    loop {
        match client.events(after).await {
            Ok(state) => return Ok(state),
            Err(error)
                if error.may_pass()
                    && lost.get_or_insert_with(Instant::now).elapsed() < PATIENCE =>
            {
                sleep(PAUSE).await;
            }
            Err(error) => return Err(error.into()),
        }
    }
}

/// Whether nothing was pushed to the branch of `app` yet. Havn looks as soon
/// as another branch is chosen.
async fn nothing_pushed(client: &HavnClient, app: &str) -> anyhow::Result<bool> {
    let mut seen = None;
    loop {
        let state = next_state(client, seen).await?;
        let data = &state.snapshot;
        if data.app(app).is_none() {
            bail!("{app} can no longer be seen: it was deleted");
        }
        // Havn looks at nothing that is not to be deployed.
        if data.work.setup(app).source != deploys::Source::GitPush {
            bail!("the source of {app} was changed meanwhile, so nothing was deployed");
        }
        let pushed = data.work.upstream(app);
        if pushed.looked.is_some() {
            return Ok(pushed.nothing_pushed());
        }
        seen = Some(state.cursor);
    }
}

/// Prints the log of deploy `id` of `app` until it ends. Any end but
/// success is an error, so that a script or a CI job stops there.
async fn follow(client: &HavnClient, app: &str, id: u32) -> anyhow::Result<()> {
    let mut seen = None;
    let mut printed_until = None;
    loop {
        let state = next_state(client, seen)
            .await
            .with_context(|| format!("deploy {id} of {app} may still be running"))?;
        seen = Some(state.cursor);
        let deploy = state.snapshot.deploy(app, id).with_context(|| {
            format!("deploy {id} of {app} can no longer be seen: the app was deleted")
        })?;
        for line in deploy.said_since(printed_until) {
            println!("{}", line.text);
        }
        printed_until = printed_until.max(deploy.log.last().map(|line| line.at));
        match &deploy.state {
            DeployState::Succeeded => return Ok(()),
            DeployState::Failed { reason } => bail!("deploy {id} of {app} failed: {reason}"),
            DeployState::Cancelled { by } => bail!("deploy {id} of {app} was cancelled by {by}"),
            DeployState::Denied { by } => bail!("deploy {id} of {app} was denied by {by}"),
            DeployState::Queued | DeployState::Running | DeployState::WaitingForApproval => {}
        }
    }
}

/// Looks for a newer version of Havn and, unless this is only a `check`,
/// updates to it and waits for how that ends.
async fn update(client: &HavnClient, check: bool) -> anyhow::Result<()> {
    send(client, system::Cmd::CheckUpdates).await?;
    let mut state = next_state(client, None).await?;
    while state.snapshot.system.checking {
        state = next_state(client, Some(state.cursor)).await?;
    }
    let found = &state.snapshot.system;
    if found.connected.release_feed {
        if let Some(why) = &found.check_failed {
            bail!("Havn could not look for updates: {why}");
        }
        println!("{}", found.newest());
        if found.available.is_none() {
            return Ok(());
        }
        if check && let Some(refused) = found.update_refused() {
            println!("{refused}");
        }
    }
    if check {
        return Ok(());
    }

    // Where Havn cannot do it, it says what to do instead.
    send(client, system::Cmd::Update).await?;
    let mut seen = None;
    let ended = loop {
        match next_state(client, seen).await {
            Ok(state) if state.snapshot.system.update.is_running() => seen = Some(state.cursor),
            Ok(state) => break state.snapshot.system,
            // This command is the version before, and its server just was too.
            Err(error) if matches!(error.downcast_ref(), Some(ClientError::Unreadable(_))) => {
                println!(
                    "Havn restarted, and another version of Havn answers now, in a way this command is too old to read. In a minute `havn update --check` says which version stayed. So does the page Havn itself, under Admin."
                );
                return Ok(());
            }
            Err(error) => {
                return Err(
                    error.context("Havn may still be updating: the page Havn itself, under Admin, says how it ends")
                );
            }
        }
    };
    if let Some(last) = &ended.last_update
        && let Some(why) = &last.failed
    {
        bail!("the update to {} failed: {why}", last.to);
    }
    println!("Havn runs {} now.", ended.version);
    Ok(())
}

/// Waits for the end of the backup of Havn's own data that was just begun.
/// Any end but success is an error, as with [`follow`].
async fn follow_backup(client: &HavnClient) -> anyhow::Result<()> {
    let (mut seen, mut began) = (None, None);
    loop {
        let state = next_state(client, seen)
            .await
            .context("the backup may still be running")?;
        seen = Some(state.cursor);
        let backup = state.snapshot.system.backup;
        let running = backup.running_since;
        if running.is_some() && (began.is_none() || began == running) {
            began = running;
            continue;
        }
        if let Some((_, why)) = backup.failing {
            bail!("{why}");
        }
        let target = backup.target.unwrap_or_default();
        println!("Backed up to {target}: {}.", format::bytes(backup.size));
        return Ok(());
    }
}

/// Says, if so, that old copies at the backup target cannot be deleted. Not
/// among what a script reads.
fn say_untidy(target: Option<&str>, failing: Option<&(Timestamp, String)>) {
    if let (Some(target), Some((since, why))) = (target, failing) {
        let since = clock::iso(*since);
        eprintln!("Old copies cannot be deleted at {target} since {since}: {why}");
    }
}

/// Parses `web=3`.
fn parse_scale(scale: &str) -> anyhow::Result<(ProcessName, u32)> {
    let Some((process, replicas)) = scale.split_once('=') else {
        bail!("expected <process>=<replicas>, such as web=3");
    };
    let replicas = replicas
        .parse()
        .with_context(|| format!("`{replicas}` is not a number of replicas"))?;
    Ok((ProcessName::parse(process)?, replicas))
}

fn print_apps(data: &Snapshot) {
    let rows: Vec<[String; 4]> = data
        .apps
        .iter()
        .map(|app| {
            let processes: Vec<String> = app
                .processes
                .iter()
                .map(|p| format!("{}={}", p.name, p.replicas))
                .collect();
            let release = app.live_release().map_or_else(
                || "not deployed".to_owned(),
                |r| format!("v{} {}", r.version, r.image),
            );
            [
                app.name.clone(),
                data.app_state(app).label().to_owned(),
                processes.join(" "),
                release,
            ]
        })
        .collect();
    println!(
        "{}",
        table::render(["APP", "STATE", "PROCESSES", "LIVE RELEASE"], &rows)
    );
}

fn print_processes(data: &Snapshot, app: &str) -> anyhow::Result<()> {
    let processes = known(data, app)?.processes.iter();
    let rows: Vec<[String; 4]> = processes
        .map(|process| {
            [
                process.name.clone(),
                command_text(&process.command).to_owned(),
                format!("{} ({} to {})", process.replicas, process.min, process.max),
                format!(
                    "{} cores, {}",
                    format::cores(process.cpu),
                    format::bytes(process.memory)
                ),
            ]
        })
        .collect();
    println!(
        "{}",
        table::render(["PROCESS", "RUNS", "REPLICAS", "EACH REPLICA"], &rows)
    );
    Ok(())
}

/// What deleting the volume `name` of `app` deletes, for who has not said they
/// mean it.
fn what_goes_of(app: &str, name: &str, data: &Snapshot) -> String {
    let config = data.config.get(app);
    let volume = config.volumes.iter().find(|volume| volume.name == name);
    let goes = match volume.and_then(|volume| data.only_on_record(volume)) {
        Some(why) => format!("takes {name} off the record. {why}"),
        None => format!("deletes {name} with everything on it."),
    };
    let kept = volumes::kept(data, name);
    format!("this {goes} {kept} Add --yes to do it")
}

/// What deleting `app` deletes, for who has not said they mean it.
fn what_goes_with(app: &str, data: &Snapshot) -> String {
    let config = data.config.get(app);
    let volumes = config.volumes.iter().map(|volume| {
        let name = &volume.name;
        let goes = match data.only_on_record(volume) {
            Some(why) => format!("Its volume {name} goes off the record. {why}"),
            None => format!("Everything on its volume {name} is deleted too."),
        };
        format!(" {goes} {}", volumes::kept(data, name))
    });
    format!(
        "this stops the containers of {app} and deletes it with its releases, variables, domains, jobs, logs and pushed code.{} Add --yes to do it",
        volumes.collect::<String>()
    )
}

fn print_volumes(data: &Snapshot, app: &str) -> anyhow::Result<()> {
    known(data, app)?;
    let row = |volume: &config::Volume, being_deleted: bool| {
        let used = match volume.used {
            Some(used) => format::bytes(used),
            None => "not measured yet".to_owned(),
        };
        [
            volume.name.clone(),
            volume.process.clone(),
            volume.mount.clone(),
            if being_deleted {
                "being deleted".to_owned()
            } else if volume.lost {
                "lost".to_owned()
            } else {
                format!("{used} of {}", format::bytes(volume.size))
            },
            volume.node.clone(),
            volumes::newest(data, &volume.name),
        ]
    };
    let config = data.config.get(app);
    let kept = config.volumes.iter().map(|volume| row(volume, false));
    let deleted = data.config.deleted_volumes.iter();
    let deleted = deleted.filter(|gone| gone.app == app);
    let rows: Vec<[String; 6]> = kept
        .chain(deleted.map(|gone| row(&gone.volume, true)))
        .collect();
    println!(
        "{}",
        table::render(
            [
                "VOLUME",
                "PROCESS",
                "APPEARS AT",
                "USED",
                "SERVER",
                "NEWEST BACKUP"
            ],
            &rows
        )
    );
    for volume in config.volumes.iter().filter(|volume| volume.lost) {
        eprintln!("{}", volume.lost_words());
    }
    Ok(())
}

/// The app called `name`, or the words the web UI has for one that is not
/// there.
fn known<'a>(data: &'a Snapshot, name: &str) -> anyhow::Result<&'a App> {
    data.app(name)
        .with_context(|| format!("There is no app called {name}."))
}

fn print_logs(data: &Snapshot, app: &str) -> anyhow::Result<()> {
    known(data, app)?;
    let clock = data.session.clock;
    for line in data.work.logs.iter().filter(|line| line.app == app) {
        println!(
            "{} {}  {}",
            clock.time_s(line.at),
            line.container,
            line.text
        );
    }
    Ok(())
}

fn print_fleet(data: &Snapshot) {
    let nodes: Vec<[String; 4]> = data
        .cluster
        .nodes
        .iter()
        .map(|node| {
            [
                node.name.clone(),
                node.os.family().to_owned(),
                node.cores.to_string(),
                format::bytes(node.memory),
            ]
        })
        .collect();
    println!(
        "{}\n",
        table::render(["NODE", "RUNS", "CPUS", "MEMORY"], &nodes)
    );

    let containers: Vec<[String; 6]> = data
        .cluster
        .containers
        .iter()
        .map(|c| {
            [
                c.id.clone(),
                format!("{}/{}", c.app, c.process),
                c.state.label().to_owned(),
                c.cpu
                    .last()
                    .map_or_else(|| format::MISSING.to_owned(), |cores| format!("{cores:.2}")),
                memory(c),
                c.restarts.to_string(),
            ]
        })
        .collect();
    println!(
        "{}",
        table::render(
            [
                "CONTAINER",
                "APP/PROCESS",
                "STATE",
                "CPU (CORES)",
                "MEMORY",
                "RESTARTS"
            ],
            &containers
        )
    );
}

fn memory(container: &Container) -> String {
    let limit = format::bytes(container.memory_limit);
    match container.memory.last() {
        Some(used) => format!("{} / {limit}", format::bytes(ByteSize(used as u64))),
        None => format!("{} / {limit}", format::MISSING),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_process_and_replicas() {
        let (process, replicas) = parse_scale("web=3").unwrap();
        assert_eq!((process.as_str(), replicas), ("web", 3));
    }

    #[test]
    fn rejects_malformed_scale_arguments() {
        for bad in ["web", "web=", "web=many", "=3", "Web=3"] {
            assert!(parse_scale(bad).is_err(), "{bad:?} should be rejected");
        }
    }

    #[test]
    fn what_a_removed_server_keeps_is_not_said_to_be_deleted() {
        let mut data = havn_ui_demo::World::seeded().data;
        data.cluster.nodes.retain(|node| node.name != "tor-2");
        let volume = data.config.get("reports").volumes[0].name.clone();
        let of_volume = what_goes_of("reports", &volume, &data);
        for said in [of_volume, what_goes_with("reports", &data)] {
            assert!(
                said.contains("off the record. Its data stays on the disks of tor-2"),
                "{said}"
            );
            assert!(!said.contains("everything on it") && !said.contains("deleted too"));
        }
    }
}

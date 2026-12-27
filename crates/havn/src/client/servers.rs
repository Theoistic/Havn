//! The commands about the servers that apps run on.

use anyhow::{Context as _, Error, bail};
use havn_client::HavnClient;
use havn_types::ByteSize;
use havn_ui_contract::data::Snapshot;
use havn_ui_contract::data::nodes::{Cleaning, Cmd, Junk, Leftover, check, words};
use havn_ui_contract::{clock, format};

use super::{send, snapshot};
use crate::cli::ServerCommand;
use crate::table;

pub async fn run(client: &HavnClient, command: ServerCommand) -> anyhow::Result<()> {
    let command = match command {
        ServerCommand::List => {
            print_all(&snapshot(client).await?);
            return Ok(());
        }
        ServerCommand::History { server } => {
            return print_history(&snapshot(client).await?, &server);
        }
        ServerCommand::Token => return make_token(client).await,
        ServerCommand::Close { server: node } => Cmd::Close { node },
        ServerCommand::Open { server: node } => Cmd::Open { node },
        ServerCommand::Empty { server: node, yes } => {
            let what = "its containers move to other servers, a few at a time, each once its replacement runs";
            sure(client, Cmd::Empty { node: node.clone() }, &node, what, yes).await?
        }
        ServerCommand::Remove { server: node, yes } => {
            let what = "its containers move to other servers first, and what has nowhere to go stops. If it is silent it is removed at once: Havn cannot tell it to stop then, so shut it down yourself, or two copies of its containers run. Databases and volumes on it stay on its disks, out of Havn's reach, and images Havn built that only it has are gone";
            sure(client, Cmd::Remove { node: node.clone() }, &node, what, yes).await?
        }
        ServerCommand::CleanUp { server, yes } => return clean_up(client, &server, yes).await,
        ServerCommand::AutoClean {
            on: None,
            from: None,
            keep: None,
        } => {
            println!("{}", snapshot(client).await?.nodes.cleaning.says());
            return Ok(());
        }
        ServerCommand::AutoClean { on, from, keep } => {
            let now = snapshot(client).await?.nodes.cleaning;
            Cmd::SetCleaning(Cleaning {
                on: on.unwrap_or(now.on),
                from: from.unwrap_or(now.from),
                keep: keep.unwrap_or(now.keep),
            })
        }
        ServerCommand::GiveUp { server: node, yes } => {
            let what = "its containers start on other servers. If it is alive after all, two copies of each run until it reports again and the new ones are known to work";
            sure(
                client,
                Cmd::GiveUpOn { node: node.clone() },
                &node,
                what,
                yes,
            )
            .await?
        }
    };
    send(client, command).await?;
    Ok(())
}

/// `command` on `node` if the person said `yes`. If not, what it would do is
/// printed container by container, and it is an error that says `what` in
/// short.
async fn sure(
    client: &HavnClient,
    command: Cmd,
    node: &str,
    what: &str,
    yes: bool,
) -> anyhow::Result<Cmd> {
    if yes {
        return Ok(command);
    }
    let data = snapshot(client).await?;
    check(&data, &command).map_err(|refusal| Error::msg(refusal.message))?;
    let moves = data.nodes.detail(node).map(|detail| &detail.moves);
    for one in moves.into_iter().flatten() {
        match &one.to {
            Some(to) => println!("{}: to {to}", one.container),
            None => println!("{}: nowhere to go, {}", one.container, one.why_not),
        }
    }
    if let (Cmd::GiveUpOn { .. }, going_on @ 1..) = (&command, data.work.going_on(node)) {
        println!("{}", words::lost(going_on));
    }
    for stays in data.stays_on(node) {
        println!("{stays}: not moved");
    }
    bail!("{what}. Add --yes to do it")
}

/// Removes what nothing uses on `server` if the person said `yes`. If not, it
/// is listed, and it is an error that says so.
async fn clean_up(client: &HavnClient, server: &str, yes: bool) -> anyhow::Result<()> {
    let data = snapshot(client).await?;
    let known = data.cluster.known_node(server);
    known.map_err(|refusal| Error::msg(refusal.message))?;
    let leftover = |kind| data.nodes.detail(server)?.leftover(kind);
    let found: Vec<&Leftover> = Junk::ALL
        .into_iter()
        .filter_map(leftover)
        .filter(|leftover| !leftover.items.is_empty())
        .collect();
    if found.is_empty() {
        println!("There is nothing to remove on {server}.");
        return Ok(());
    }
    if yes {
        // Each is asked for, also when one is refused or waits for a person.
        let mut ended = Ok(());
        for leftover in found {
            let node = server.to_owned();
            let kind = leftover.kind;
            let sent = send(client, Cmd::CleanUp { node, kind }).await;
            ended = ended.and(sent.map(drop));
        }
        return ended;
    }
    for leftover in found {
        println!(
            "{}: {}",
            leftover.kind.label(),
            format::bytes(leftover.size())
        );
        for (name, size) in &leftover.items {
            println!("  {name}: {}", format::bytes(*size));
        }
    }
    bail!(
        "these are removed for good. No registry has an image that Havn built, so nobody can roll back to its release any more. Add --yes to do it"
    )
}

/// Makes a join token and prints what to do with it on the new server.
async fn make_token(client: &HavnClient) -> anyhow::Result<()> {
    let receipt = send(client, Cmd::NewJoinToken).await?;
    let handed = receipt
        .value
        .context("the server made the token but did not hand it over")?;
    println!("\nOn a Linux server, in the folder of the unpacked Havn archive:");
    println!("{}", words::join_linux(&handed));
    println!("\nOn a Windows server, there too, in PowerShell run as administrator:");
    println!("{}", words::join_windows(&handed));
    Ok(())
}

fn print_history(data: &Snapshot, server: &str) -> anyhow::Result<()> {
    let known = data.cluster.known_node(server);
    known.map_err(|refusal| Error::msg(refusal.message))?;
    let log = data.nodes.detail(server).map(|detail| &detail.log);
    for happened in log.into_iter().flatten() {
        println!("{}  {}", clock::iso(happened.at), happened.text);
    }
    Ok(())
}

fn print_all(data: &Snapshot) {
    let cluster = &data.cluster;
    let rows: Vec<[String; 7]> = cluster
        .nodes
        .iter()
        .map(|node| {
            [
                node.name.clone(),
                node.state.describe(),
                node.os.family().to_owned(),
                cluster.on_node(&node.name).count().to_string(),
                node.cores.to_string(),
                format!(
                    "{} of {}",
                    format::bytes(ByteSize(cluster.free_memory(node, &data.databases))),
                    format::bytes(node.memory)
                ),
                node.agent_version.clone(),
            ]
        })
        .collect();
    println!(
        "{}",
        table::render(
            [
                "SERVER",
                "STATE",
                "RUNS",
                "CONTAINERS",
                "CPUS",
                "MEMORY FREE",
                "AGENT"
            ],
            &rows
        )
    );
}

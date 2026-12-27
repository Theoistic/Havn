//! `havn alerts:…`: where alerts go, set up and tried from a terminal.

use std::time::Duration;

use anyhow::{Context as _, bail, ensure};
use havn_client::HavnClient;
use havn_engine::notify::LONGEST;
use havn_ui_contract::data::alerts::channels::{ChannelKind, MailServer};
use havn_ui_contract::data::alerts::{Channel, Cmd};
use havn_ui_contract::data::{Receipt, Snapshot};
use havn_ui_contract::format;

use super::{next_state, send, snapshot};
use crate::cli::EmailArgs;
use crate::table;

/// How long the result of a test is waited for: a little longer than Havn
/// itself waits. A Havn that restarted meanwhile knows of no test.
const PATIENCE: Duration = LONGEST.saturating_add(Duration::from_secs(10));

pub(super) fn print_channels(data: &Snapshot) {
    let rows: Vec<[String; 4]> = data
        .alerts
        .channels
        .iter()
        .map(|channel| {
            let target = if channel.is_set_up() {
                channel.target.clone()
            } else {
                format::MISSING.to_owned()
            };
            let on = if channel.on { "on" } else { "off" };
            [channel.name.clone(), target, on.to_owned(), state(channel)]
        })
        .collect();
    println!(
        "{}",
        table::render(["CHANNEL", "SENDS TO", "ALERTS", "STATE"], &rows)
    );
}

fn state(channel: &Channel) -> String {
    match channel.tested {
        _ if !channel.is_set_up() => "not set up".to_owned(),
        _ if !channel.failing.is_empty() => channel.failing.clone(),
        Some((_, true)) => "the last test arrived".to_owned(),
        Some((_, false)) => format!("the last test did not arrive: {}", channel.test_failure),
        None => "set up".to_owned(),
    }
}

pub(super) async fn set_up_email(client: &HavnClient, email: EmailArgs) -> anyhow::Result<Receipt> {
    let server = MailServer {
        host: email.host,
        port: email.port.unwrap_or(email.security.usual_port()),
        security: email.security,
        user: email.user,
        from: email.from,
    };
    let password = email.password;
    send(client, Cmd::SetUpEmail { server, password }).await
}

/// Posts alerts to `address` from now on, in the form of `channel`, or of
/// the chat the address is one of.
pub(super) async fn set_address(
    client: &HavnClient,
    address: String,
    channel: Option<ChannelKind>,
) -> anyhow::Result<Receipt> {
    let kind = channel.or_else(|| ChannelKind::of_address(&address)).context(
        "it does not show from the address what reads it: say so with --channel slack, mattermost, teams or webhook",
    )?;
    let name = kind.label().to_owned();
    send(client, Cmd::SetAddress { name, address }).await
}

pub(super) async fn switch(client: &HavnClient, kind: ChannelKind, on: bool) -> anyhow::Result<()> {
    let name = kind.label().to_owned();
    send(client, Cmd::SetChannel { name, on }).await?;
    let state = if on { "on" } else { "off" };
    println!("{} is {state}.", kind.label());
    Ok(())
}

/// Sends a test message, and waits until it is known whether it arrived. An
/// error if it did not, so that a script notices.
pub(super) async fn test(client: &HavnClient, kind: ChannelKind) -> anyhow::Result<()> {
    let before = channel(&snapshot(client).await?, kind)?;
    let name = kind.label().to_owned();
    send(client, Cmd::TestChannel { name }).await?;
    let result = tokio::time::timeout(PATIENCE, result(client, kind, &before));
    result.await.unwrap_or_else(|_| {
        bail!(
            "there was no result within {} seconds, so Havn may have restarted meanwhile. Run it again",
            PATIENCE.as_secs()
        )
    })?;
    println!("It arrived.");
    Ok(())
}

/// Waits until a test that was sent when the channel looked like `before`
/// has a result. An error unless it arrived.
async fn result(client: &HavnClient, kind: ChannelKind, before: &Channel) -> anyhow::Result<()> {
    let mut seen = None;
    loop {
        let state = next_state(client, seen).await?;
        seen = Some(state.cursor);
        let channel = channel(&state.snapshot, kind)?;
        ensure!(
            channel.target == before.target,
            "{} was changed or removed meanwhile, so the test has no result. Run it again",
            kind.label()
        );
        match channel.tested.filter(|_| channel.tested != before.tested) {
            Some((_, true)) => return Ok(()),
            Some((_, false)) => bail!("it did not arrive: {}", channel.test_failure),
            None => {}
        }
    }
}

fn channel(data: &Snapshot, kind: ChannelKind) -> anyhow::Result<Channel> {
    let channel = data.alerts.channel(kind).cloned();
    channel.with_context(|| format!("this server has no channel called {}", kind.label()))
}

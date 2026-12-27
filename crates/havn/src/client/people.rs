//! The commands about who can sign in: for the operator, who has a token on
//! the server also while no passkey works.

use anyhow::{Context as _, bail};
use havn_client::HavnClient;
use havn_ui_contract::clock;
use havn_ui_contract::data::Snapshot;
use havn_ui_contract::data::admin::Cmd;

use super::{send, snapshot};
use crate::cli::PersonCommand;
use crate::table;

pub async fn run(client: &HavnClient, command: PersonCommand) -> anyhow::Result<()> {
    // Havn keeps and compares addresses in lower case.
    let kept = |email: String| email.trim().to_lowercase();
    match command {
        PersonCommand::List => {
            print_all(&snapshot(client).await?);
            Ok(())
        }
        PersonCommand::Invite { email } => {
            hand_over(client, Cmd::Invite { email: kept(email) }).await
        }
        PersonCommand::Link { email } => {
            let email = kept(email);
            let admin = snapshot(client).await?.admin;
            let command = if admin.name_at(&email).is_some() {
                Cmd::LinkPerson { email }
            } else if admin.invitations.iter().any(|sent| sent.email == email) {
                Cmd::ResendInvitation { email }
            } else {
                bail!(
                    "nobody here has the address {email}, and it has no invitation. See havn people:list, or invite them with havn people:invite {email}"
                );
            };
            hand_over(client, command).await
        }
    }
}

/// Has Havn make a link and prints it.
async fn hand_over(client: &HavnClient, command: Cmd) -> anyhow::Result<()> {
    let link = send(client, command).await?.value;
    println!(
        "{}",
        link.context("the server made the link but did not hand it over")?
    );
    Ok(())
}

fn print_all(data: &Snapshot) {
    let admin = &data.admin;
    let people = admin.people.iter().map(|person| {
        [
            person.name.clone(),
            person.email.clone(),
            format!("last active {}", clock::iso(person.last_active)),
        ]
    });
    let invitations = admin.invitations.iter().map(|sent| {
        let state = if sent.expired(data.now) {
            "link expired".to_owned()
        } else {
            let until = clock::iso(sent.expires);
            format!("link from {}, until {until}", sent.by)
        };
        let name = admin.name_at(&sent.email);
        [
            name.unwrap_or_else(|| "-".to_owned()),
            sent.email.clone(),
            state,
        ]
    });
    let rows: Vec<[String; 3]> = people.chain(invitations).collect();
    println!("{}", table::render(["PERSON", "EMAIL", "STATE"], &rows));
}

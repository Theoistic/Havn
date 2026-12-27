//! The commands about the marketplace.

use havn_client::HavnClient;
use havn_ui_contract::data::apps::Cmd;
use havn_ui_contract::data::market::{self, Gives, Install};

use super::{follow, send};
use crate::cli::MarketCommand;
use crate::table;

pub async fn run(client: &HavnClient, command: MarketCommand) -> anyhow::Result<()> {
    match command {
        MarketCommand::List { words } => print_all(&words.join(" ")),
        MarketCommand::Install {
            item,
            name,
            node,
            wait,
        } => {
            let name = name.unwrap_or_else(|| item.clone());
            let install = Install {
                item,
                name: name.clone(),
                node: node.unwrap_or_default(),
            };
            let receipt = send(client, Cmd::Install(install)).await?;
            if let Some(deploy) = receipt.deploy.filter(|_| wait) {
                follow(client, &name, deploy).await?;
            }
        }
    }
    Ok(())
}

fn print_all(typed: &str) {
    let rows: Vec<[String; 4]> = market::find(None, typed)
        .map(|item| {
            let version = match item.gives {
                Gives::App(recipe) => recipe.version(),
                Gives::Database(kind) => kind.versions()[0],
                Gives::Bucket => "part of Havn",
            };
            [item.id, version, item.category.label(), item.says].map(str::to_owned)
        })
        .collect();
    let header = ["NAME", "VERSION", "FOR", "WHAT IT IS"];
    println!("{}", table::render(header, &rows));
}

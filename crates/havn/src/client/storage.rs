//! The commands about buckets, their keys and their copies.

use anyhow::{Context as _, bail};
use havn_client::HavnClient;
use havn_ui_contract::data::Snapshot;
use havn_ui_contract::data::databases::KEEP_DAYS;
use havn_ui_contract::data::storage::{Bucket, Cmd, REGION, missing_bucket};
use havn_ui_contract::{clock, format};

use super::{say_untidy, send, snapshot};
use crate::cli::StorageCommand;
use crate::table;

pub async fn run(client: &HavnClient, command: StorageCommand) -> anyhow::Result<()> {
    let command = match command {
        StorageCommand::List => {
            print_all(&snapshot(client).await?);
            return Ok(());
        }
        StorageCommand::Copies { bucket } => {
            let copies = find(&snapshot(client).await?, &bucket)?.copies.clone();
            if copies.is_empty() {
                // Not among what a script reads.
                eprintln!("{bucket} has no copy yet.");
            }
            for at in copies {
                println!("{}", clock::iso(at));
            }
            return Ok(());
        }
        StorageCommand::Key {
            bucket,
            label,
            read_only,
        } => return make_key(client, bucket, label, read_only).await,
        StorageCommand::Create { name } => Cmd::CreateBucket { name },
        StorageCommand::Expire {
            bucket,
            days,
            yes,
            // Said by having no days.
            never: _,
        } => {
            if let Some(days) = days.filter(|_| !yes) {
                bail!(
                    "every object of {bucket} last written more than {days} days ago is deleted tonight, and every night from then on; add --yes to do it"
                );
            }
            Cmd::SetLifecycle { name: bucket, days }
        }
        StorageCommand::Copy { bucket } => Cmd::CopyNow { name: bucket },
        StorageCommand::CopyStart { bucket } => Cmd::SetCopied {
            name: bucket,
            on: true,
        },
        StorageCommand::CopyStop { bucket, yes } => {
            if !yes {
                bail!(
                    "from then on what is in {bucket} is on this server only, and its copies go {KEEP_DAYS} days after the last one; add --yes to do it"
                );
            }
            Cmd::SetCopied {
                name: bucket,
                on: false,
            }
        }
        StorageCommand::PutBack { bucket, copy, yes } => {
            let data = snapshot(client).await?;
            let known = find(&data, &bucket)?;
            if !yes {
                let warning = known.put_back_warning();
                let warning = warning.map_or_else(String::new, |warning| format!(". {warning}"));
                bail!(
                    "objects of {bucket} that were written over since are as they were then again; add --yes to do it{warning}"
                );
            }
            let mut copies = known.copies.iter();
            let to = *copies
                .find(|at| clock::iso(**at) == copy)
                .with_context(|| {
                    format!("{bucket} has no copy {copy}; see storage:copies {bucket}")
                })?;
            Cmd::PutBack { name: bucket, to }
        }
    };
    send(client, command).await?;
    Ok(())
}

fn find<'a>(data: &'a Snapshot, name: &str) -> anyhow::Result<&'a Bucket> {
    let bucket = data.storage.bucket(name);
    bucket.ok_or_else(|| anyhow::Error::msg(missing_bucket(name).message))
}

/// Makes a key and prints its secret, once.
async fn make_key(
    client: &HavnClient,
    bucket: String,
    label: String,
    read_only: bool,
) -> anyhow::Result<()> {
    let command = Cmd::CreateKey {
        label,
        bucket,
        read_only,
    };
    send(client, command).await?;
    // The secret is in the next state this caller is sent, once.
    let snapshot = snapshot(client).await?;
    let fresh = snapshot
        .storage
        .fresh
        .context("the server made the key but did not hand over its secret")?;
    println!("Access key: {}", fresh.id);
    println!("Secret:     {}", fresh.secret);
    if let Some(endpoint) = &snapshot.storage.endpoint {
        println!("Endpoint:   {endpoint} (region {REGION})");
    }
    println!("The secret is not shown again.");
    send(client, Cmd::ForgetSecret).await?;
    Ok(())
}

fn print_all(data: &Snapshot) {
    let rows: Vec<[String; 5]> = data
        .storage
        .buckets
        .iter()
        .map(|bucket| {
            [
                bucket.name.clone(),
                bucket.objects.to_string(),
                format::bytes(bucket.size),
                bucket
                    .expire_days
                    .map_or_else(|| "never".to_owned(), |days| format!("after {days} days")),
                match (bucket.copies.first(), &bucket.copy_failing) {
                    (_, Some((_, why))) => format!("failing: {why}"),
                    (Some(at), None) => clock::iso(*at),
                    (None, None) => "none".to_owned(),
                },
            ]
        })
        .collect();
    println!(
        "{}",
        table::render(
            ["BUCKET", "OBJECTS", "SIZE", "DELETED BY AGE", "NEWEST COPY"],
            &rows
        )
    );
    let (target, storage) = (data.databases.elsewhere(), &data.storage);
    say_untidy(target, storage.tidying_failing.as_ref());
}

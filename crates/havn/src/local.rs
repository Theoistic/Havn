//! Commands that work on an installation's files on this server, with no
//! server running: bringing one back from a backup, and copying its key.

use std::fs::{self, File, TryLockError};
use std::io::Write as _;
use std::path::Path;

use anyhow::Context as _;
use havn_engine::backup::{self, Restored};
use havn_engine::remote::{Place, Remote as _};
use havn_engine::secrets::{KEY_FILE, Keys};
use havn_engine::{Clock as _, SystemClock};
use havn_remote::Carrier;
use havn_ui_contract::data::system::HOLDS_BACK;
use havn_ui_contract::data::target::{Account, parse};

use crate::cli::{Installation, RestoreArgs};
use crate::settings::Settings;

/// The settings of the installation a local command is about.
pub fn settings(installation: &Installation) -> anyhow::Result<Settings> {
    let settings = Settings::load(installation.config.as_deref())?;
    Ok(settings.with_data_dir(installation.data_dir.clone()))
}

/// Takes the data directory for this server until the file is dropped, or
/// the process ends however it does. Two servers on one directory would
/// overwrite each other's state.
pub fn claim(data_dir: &Path) -> anyhow::Result<File> {
    let path = data_dir.join(backup::LOCK_FILE);
    let file = fs::create_dir_all(data_dir)
        .and_then(|()| {
            File::options()
                .create(true)
                .truncate(false)
                .write(true)
                .open(&path)
        })
        .with_context(|| format!("cannot use the data directory {}", data_dir.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => anyhow::bail!(
            "another Havn runs on the data directory {}: stop it first, or give this one its own with --data-dir",
            data_dir.display()
        ),
        Err(TryLockError::Error(error)) => {
            // Some network shares cannot lock. That is no reason not to run.
            tracing::warn!(%error, "the data directory cannot be locked: make sure that no other Havn runs on it");
            Ok(file)
        }
    }
}

pub async fn restore(args: &RestoreArgs) -> anyhow::Result<()> {
    let settings = settings(&args.installation)?;
    let restored = if args.from.contains("://") {
        fetch_and_restore(args, &settings.data_dir).await?
    } else {
        let from = Path::new(&args.from);
        backup::restore(from, &args.key, &settings.data_dir, SystemClock.now())?
    };
    println!(
        "Restored {} files from {} into {}.",
        restored.files,
        restored.archive.display(),
        settings.data_dir.display()
    );
    println!(
        "What was in buckets is not in Havn's backups. Those that were copied to the backup target can be put back from there once Havn runs: `havn storage:copies` and `havn storage:put-back`, or the page of each bucket."
    );
    println!(
        "What was on apps' volumes is not either: they start empty. Those whose backups were copied to the backup target get their files back from there once their app runs: `havn volumes:backups` and `havn volumes:restore`, or the page of each volume."
    );
    println!("Code pushed to Havn is not either: one git push of each app brings it back.");
    println!("{HOLDS_BACK}");
    println!("What to do next:");
    println!(
        "1. Start Havn: with ./install.sh where it is not installed yet, and with `systemctl start havn` where it is. Without the installer: havn server --data-dir {}",
        settings.data_dir.display()
    );
    println!("2. Bring back the data of your apps, as above.");
    println!(
        "3. See to it that the old Havn is off for good, and have this one take over: `havn backup:take-over --yes`, or the page Havn itself under Admin."
    );
    Ok(())
}

/// Restores from an address on another server.
async fn fetch_and_restore(args: &RestoreArgs, data_dir: &Path) -> anyhow::Result<Restored> {
    let (from, archive) = backup::elsewhere::archive_in(&args.from);
    let address = parse(from).map_err(anyhow::Error::msg)?;
    let login = crate::target::login(&args.login, &address)?.unwrap_or_default();
    let account = Account {
        host_key: args.host_key.clone(),
        ..login.account()
    };
    let place = Place::new(&address, &account, login.secret)
        .with_context(|| format!("{from} is not an address on another server"))?;
    let carrier = Carrier::default();
    let opened = (carrier.open(&place).await)
        .map_err(|why| anyhow::anyhow!("cannot get into {from}: {why}"))?;
    if let (Some(shown), None) = (&opened.host_key, &args.host_key) {
        println!(
            "The server showed the key {shown}. Give it with --host-key to be sure it is yours."
        );
    }
    println!(
        "Fetching {} from {from}.",
        archive.unwrap_or("the newest backup")
    );
    let (files, now) = (&*opened.files, SystemClock.now());
    backup::elsewhere::restore(files, archive, &args.key, data_dir, now)
        .await
        .with_context(|| format!("nothing was restored from {from}"))
}

pub fn export_key(installation: &Installation) -> anyhow::Result<()> {
    let settings = settings(installation)?;
    let path = settings.data_dir.join(KEY_FILE);
    let keys = Keys::read(&path).with_context(|| {
        format!(
            "cannot read {}. Is this the server Havn runs on, and is its data directory {}?",
            path.display(),
            settings.data_dir.display()
        )
    })?;
    std::io::stdout().write_all(keys.render().as_bytes())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn a_data_directory_is_one_servers_at_a_time() {
        let dir = std::env::temp_dir().join(format!("havn-claim-{}", std::process::id()));
        let first = claim(&dir).unwrap();
        let refused = claim(&dir).unwrap_err().to_string();
        assert!(refused.contains("another Havn runs"), "{refused}");
        drop(first);
        drop(claim(&dir).unwrap());
        fs::remove_dir_all(&dir).unwrap();
    }
}

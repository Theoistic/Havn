//! Files in a folder on an SFTP server.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use havn_engine::remote::{Files, Place, Stored};
use havn_types::Timestamp;
use russh::client::{self, AuthResult};
use russh::keys::ssh_key::HashAlg;
use russh::keys::{PrivateKeyWithHashAlg, PublicKeyOrCertificate, decode_secret_key};
use russh_sftp::client::SftpSession;
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::protocol::StatusCode;
use tokio::io::{AsyncWriteExt as _, BufReader};
use tokio::time::timeout;

use crate::retry::{Patience, Trouble};

/// How a private key in a file begins.
const KEY_BEGINS: &str = "-----BEGIN ";
/// A file on its way there, until all of it is.
const PARTIAL: &str = ".partial";
/// How much is read here at a time, and how many pieces of it may be on
/// their way: a server far away is not waited for after each.
const READ_AHEAD: usize = 256 * 1024;
const ON_THEIR_WAY: usize = 64;

/// A folder on an SFTP server, open for as long as this is kept.
pub struct Folder {
    sftp: SftpSession,
    /// Ends the connection when dropped.
    _connection: client::Handle<HostKey>,
    root: String,
    /// Folders known to be there.
    made: tokio::sync::Mutex<BTreeSet<String>>,
}

/// Looks at the key the server shows before anything is sent to it.
struct HostKey {
    /// The fingerprint of the first time.
    expected: Option<String>,
    shown: Arc<Mutex<Option<String>>>,
}

impl client::Handler for HostKey {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let shown = match key {
            PublicKeyOrCertificate::PublicKey { key, .. } => key.fingerprint(HashAlg::Sha256),
            PublicKeyOrCertificate::Certificate(certificate) => {
                certificate.public_key().fingerprint(HashAlg::Sha256)
            }
        }
        .to_string();
        let known = self.expected.as_ref().is_none_or(|key| *key == shown);
        *self.shown.lock().unwrap_or_else(PoisonError::into_inner) = Some(shown);
        Ok(known)
    }
}

/// Signs in at `place`. Answers with the fingerprint of the server's key
/// too, which is the expected one if one was.
pub async fn connect(place: &Place, patience: &Patience) -> Result<(Folder, String), String> {
    patience.retry(|| connect_once(place, patience)).await
}

async fn connect_once(place: &Place, patience: &Patience) -> Result<(Folder, String), Trouble> {
    let Place::Sftp {
        host,
        port,
        folder,
        user,
        secret,
        host_key,
    } = place
    else {
        return Err(Trouble::lasting("it is not an SFTP server"));
    };
    let shown = Arc::new(Mutex::new(None));
    let config = client::Config {
        // Notices a server that went away while a file is on its way.
        keepalive_interval: Some(Duration::from_secs(15)),
        ..client::Config::default()
    };
    let handler = HostKey {
        expected: host_key.clone(),
        shown: Arc::clone(&shown),
    };
    let connecting = client::connect(Arc::new(config), (host.as_str(), *port), handler);
    let connected = timeout(patience.answer, connecting).await;
    let shown = shown.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let mut connection = match (connected, host_key, shown.as_ref()) {
        (Ok(Ok(connection)), ..) => connection,
        (Ok(Err(_)), Some(expected), Some(shown)) if expected != shown => {
            return Err(Trouble::lasting(changed(expected, shown)));
        }
        (Ok(Err(error)), ..) => return Err(cannot_connect(&error)),
        (Err(_), ..) => return Err(silent(patience)),
    };
    let signing_in = sign_in(&mut connection, user, &secret.0);
    timeout(patience.answer, signing_in)
        .await
        .map_err(|_| silent(patience))??;
    let opening = async {
        let channel = connection.channel_open_session().await?;
        channel.request_subsystem(true, "sftp").await?;
        Ok(channel.into_stream())
    };
    let stream = timeout(patience.answer, opening)
        .await
        .map_err(|_| silent(patience))?
        .map_err(|error: russh::Error| {
            Trouble::lasting(format!("it let {user} in, but offers no SFTP: {error}"))
        })?;
    let config = russh_sftp::client::Config {
        request_timeout_secs: patience.answer.as_secs().max(1),
        max_concurrent_writes: ON_THEIR_WAY,
        ..russh_sftp::client::Config::default()
    };
    let sftp = SftpSession::new_with_config(stream, config)
        .await
        .map_err(|error| {
            Trouble::lasting(format!(
                "it let {user} in, but offers no SFTP: {}",
                words(&error)
            ))
        })?;
    let folder = Folder {
        sftp,
        _connection: connection,
        root: folder.clone(),
        made: tokio::sync::Mutex::default(),
    };
    Ok((folder, shown.unwrap_or_default()))
}

/// Said when the server is not the one of the first time, as far as its key
/// says. Nothing was sent to it.
fn changed(expected: &str, shown: &str) -> String {
    format!(
        "it showed another host key than the first time ({shown}, not {expected}), so Havn did not sign in: another machine may be answering in its place. If the server was set up again, set the backup target again, and its new key counts"
    )
}

async fn sign_in(
    connection: &mut client::Handle<HostKey>,
    user: &str,
    secret: &str,
) -> Result<(), Trouble> {
    let lost = |error: russh::Error| Trouble::passing(format!("signing in broke off: {error}"));
    let (result, what) = if secret.trim_start().starts_with(KEY_BEGINS) {
        let key = decode_secret_key(secret.trim(), None).map_err(|_| {
            Trouble::lasting(
                "the private key cannot be read: it has a passphrase, or is not a whole OpenSSH or PEM key",
            )
        })?;
        let hash = connection.best_supported_rsa_hash().await.map_err(lost)?;
        let key = PrivateKeyWithHashAlg::new(Arc::new(key), hash.flatten());
        let result = connection.authenticate_publickey(user, key).await;
        (result, "the private key")
    } else {
        let result = connection.authenticate_password(user, secret).await;
        (result, "the password")
    };
    match result.map_err(lost)? {
        AuthResult::Success => Ok(()),
        AuthResult::Failure { .. } => Err(Trouble::lasting(format!(
            "it refused {what} of the user {user}"
        ))),
    }
}

fn silent(patience: &Patience) -> Trouble {
    let seconds = patience.answer.as_secs();
    Trouble::passing(format!("it did not answer within {seconds} seconds"))
}

fn cannot_connect(error: &russh::Error) -> Trouble {
    Trouble::passing(match error {
        russh::Error::IO(error) => format!("it cannot be connected to: {error}"),
        other => format!("it cannot be spoken to over SSH: {other}"),
    })
}

/// What an SFTP server said, without the library's own words around it.
fn words(error: &SftpError) -> String {
    match error {
        SftpError::Status(status) => match status.status_code {
            StatusCode::NoSuchFile => "it is not there".to_owned(),
            StatusCode::PermissionDenied => "the server does not allow it".to_owned(),
            StatusCode::ConnectionLost | StatusCode::NoConnection => {
                "the connection broke off".to_owned()
            }
            _ if status.error_message.is_empty() => {
                format!("the server said {}", status.status_code)
            }
            _ => format!(
                "the server said: {}",
                status.error_message.trim_end_matches('.')
            ),
        },
        SftpError::Timeout => "the server did not answer in time".to_owned(),
        other => format!("the connection broke off ({other})"),
    }
}

fn is_missing(error: &SftpError) -> bool {
    matches!(error, SftpError::Status(status) if status.status_code == StatusCode::NoSuchFile)
}

impl Folder {
    fn path(&self, name: &str) -> String {
        match name {
            "" => self.root.clone(),
            _ => format!("{}/{name}", self.root),
        }
    }

    /// Makes `folder` and those above it, as far as they are missing. One
    /// call at a time: a server refuses to make what another just made.
    async fn make(&self, folder: &str) -> Result<(), SftpError> {
        let mut made = self.made.lock().await;
        if made.contains(folder) {
            return Ok(());
        }
        let (mut missing, mut at) = (Vec::new(), folder);
        while !at.is_empty() && !self.sftp.try_exists(at).await? {
            missing.push(at);
            at = at.rsplit_once('/').map_or("", |(above, _)| above);
        }
        while let Some(outermost) = missing.pop() {
            self.sftp.create_dir(outermost).await?;
        }
        made.insert(folder.to_owned());
        Ok(())
    }

    /// Gives `from` the name `to`, over what has it.
    async fn rename(&self, from: &str, to: &str) -> Result<(), SftpError> {
        if !self.sftp.posix_rename(from, to).await? {
            // A server without that refuses a name that is taken.
            self.remove(to).await?;
            self.sftp.rename(from, to).await?;
        }
        Ok(())
    }

    async fn remove(&self, path: &str) -> Result<(), SftpError> {
        match self.sftp.remove_file(path).await {
            Err(error) if is_missing(&error) => Ok(()),
            other => other,
        }
    }
}

#[async_trait]
impl Files for Folder {
    async fn put(&self, file: &Path, name: &str) -> Result<(), String> {
        let path = self.path(name);
        let partial = format!("{path}{PARTIAL}");
        let failed = |error: SftpError| format!("{path} cannot be written: {}", words(&error));
        let from = tokio::fs::File::open(file)
            .await
            .map_err(|error| format!("the file to send cannot be read: {error}"))?;
        let mut from = BufReader::with_capacity(READ_AHEAD, from);
        let folder = path.rsplit_once('/').map_or("", |(folder, _)| folder);
        self.make(folder)
            .await
            .map_err(|error| format!("the folder {folder} cannot be made: {}", words(&error)))?;
        let mut to = self.sftp.create(partial.as_str()).await.map_err(failed)?;
        let copied = async {
            let copied = tokio::io::copy_buf(&mut from, &mut to).await?;
            to.shutdown().await.map(|()| copied)
        };
        let copied = copied.await;
        let whole = match copied {
            Ok(copied) => self
                .sftp
                .metadata(partial.as_str())
                .await
                .map(|there| there.size.is_none_or(|size| size == copied))
                .map_err(failed),
            Err(error) => Err(failed(error.into())),
        };
        let placed = match whole {
            Ok(true) => self.rename(&partial, &path).await.map_err(failed),
            Ok(false) => Err(format!(
                "{path} did not arrive whole: is the disk there full?"
            )),
            Err(why) => Err(why),
        };
        if placed.is_err() {
            // Not left behind where the server is still there to ask.
            let _ = self.remove(&partial).await;
        }
        placed
    }

    async fn get(&self, name: &str, file: &Path) -> Result<(), String> {
        let path = self.path(name);
        let failed = |error: SftpError| format!("{path} cannot be read: {}", words(&error));
        let mut from = self.sftp.open(path.as_str()).await.map_err(failed)?;
        let size = from.metadata().await.map_err(failed)?.size;
        let mut to = tokio::fs::File::create(file)
            .await
            .map_err(|error| format!("{} cannot be written: {error}", file.display()))?;
        let copied = tokio::io::copy(&mut from, &mut to)
            .await
            .map_err(|error| failed(error.into()))?;
        to.flush()
            .await
            .map_err(|error| format!("{} cannot be written: {error}", file.display()))?;
        if size.is_some_and(|size| size != copied) {
            return Err(format!("{path} was sent only in part"));
        }
        Ok(())
    }

    async fn list(&self, folder: &str) -> Result<Vec<Stored>, String> {
        let path = self.path(folder);
        let entries = match self.sftp.read_dir(path.as_str()).await {
            Err(error) if is_missing(&error) => return Ok(Vec::new()),
            other => other.map_err(|error| format!("{path} cannot be read: {}", words(&error)))?,
        };
        let files = entries.filter(|entry| !entry.file_type().is_dir());
        Ok(files
            .map(|entry| {
                let about = entry.metadata();
                let modified = about.mtime.map(|secs| i64::from(secs) * 1_000);
                Stored {
                    name: entry.file_name().to_string(),
                    size: about.size.unwrap_or_default(),
                    modified: modified.map(Timestamp::from_millis),
                }
            })
            .collect())
    }

    async fn delete(&self, name: &str) -> Result<(), String> {
        let path = self.path(name);
        self.remove(&path)
            .await
            .map_err(|error| format!("{path} cannot be deleted: {}", words(&error)))
    }

    async fn clear_unfinished(&self, start: &str) -> Result<(), String> {
        let (folder, begins) = start.rsplit_once('/').unwrap_or(("", start));
        for file in self.list(folder).await? {
            if file.name.starts_with(begins) && file.name.ends_with(PARTIAL) {
                let name = format!("{folder}/{}", file.name);
                self.delete(name.trim_start_matches('/')).await?;
            }
        }
        Ok(())
    }
}

//! Everything that has to do with Git: the code people push to Havn, and the
//! code in repositories elsewhere. Both are worked on by this server's own
//! `git`.
//!
//! It is started without a shell and with none of the settings and little of
//! the environment it would find here. A repository that is not whole, or
//! not wanted any more, has a name that begins with a dot, and is deleted at
//! the next start if need be.

mod remote;
mod repositories;

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::{fs, io};

use futures_util::stream::{self, StreamExt as _, TryStreamExt as _};
use havn_engine::builds::{PUSH_LIMIT_BYTES, Pieces};
use havn_ui_contract::data::deploys::short_commit;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio_util::task::AbortOnDropHandle;

pub use self::remote::GitRemotes;
pub use self::repositories::GitRepositories;

/// What Git finds of Havn's own environment: where programs are, what they
/// need to start on Windows, and how to reach other servers from here.
const ENVIRONMENT: [&str; 11] = [
    "PATH",
    "SystemRoot",
    "TEMP",
    "TMP",
    "ALL_PROXY",
    "HTTPS_PROXY",
    "https_proxy",
    "NO_PROXY",
    "no_proxy",
    "SSL_CERT_DIR",
    "SSL_CERT_FILE",
];

/// How much of Git's answer is passed on at a time.
const PIECE: usize = 64 * 1024;
/// The most that is read of what Git complains about.
const COMPLAINT: u64 = 16 * 1024;

/// `git`, with Havn's settings and nobody else's. It ends when nobody waits
/// for it any more.
fn git() -> Command {
    let mut git = Command::new("git");
    git.env_clear();
    for name in ENVIRONMENT {
        if let Some(value) = std::env::var_os(name) {
            git.env(name, value);
        }
    }
    git.env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    for setting in [
        // The folder is Havn's, whichever user the files say they are of.
        "safe.directory=*",
        // What every Git can push to, whatever this one would choose.
        "init.defaultObjectFormat=sha1",
        "init.defaultRefFormat=files",
        // What a clone checks out while the app is deployed from elsewhere.
        "init.defaultBranch=main",
        // A build gets the same files from a server on Windows as from one
        // on Linux: a script with Windows line endings does not start.
        "core.eol=lf",
        "core.autocrlf=false",
        // Only the owner of a file may change it, as after a checkout.
        "tar.umask=0022",
        // What was pushed outlives a power cut.
        "core.fsync=all",
        // Without a lesson in how to allow it.
        "receive.denyDeleteCurrent=refuse",
        // Tidying up is over when the push is, so nothing is left running.
        "gc.autoDetach=false",
        "maintenance.autoDetach=false",
        &format!("receive.maxInputSize={PUSH_LIMIT_BYTES}"),
    ] {
        git.args(["-c", setting]);
    }
    git
}

/// Makes an empty repository at `path`.
async fn init(path: &Path) -> Result<(), String> {
    let mut init = git();
    init.args(["init", "--quiet", "--bare", "--template="])
        .arg(path);
    printed(init).await.map(drop)
}

/// The command that writes `folder` of `commit` in `repository` as a tar;
/// empty for the top.
async fn archive(repository: PathBuf, commit: String, folder: String) -> io::Result<Command> {
    let git_in = || {
        let mut git = git();
        git.arg("--git-dir").arg(&repository);
        git
    };
    let mut archive = git_in();
    archive.args(["archive", "--format=tar"]);
    if folder.is_empty() {
        archive.arg(commit);
        return Ok(archive);
    }
    let tree = format!("{commit}:{folder}");
    let mut look = git_in();
    look.args(["cat-file", "tree", &tree]);
    if output(look).await.is_err() {
        let commit = short_commit(&commit);
        let missing = format!("commit {commit} has no folder {folder}");
        return Err(io::Error::other(missing));
    }
    archive.arg(tree);
    Ok(archive)
}

/// A name in `root` for a repository that is not whole.
fn half(root: &Path) -> PathBuf {
    root.join(format!(".{}", havn_engine::secret()))
}

/// What `command` prints, or why it failed.
async fn output(mut command: Command) -> Result<Vec<u8>, String> {
    let ended = command.output().await;
    let ended = ended.map_err(|error| match error.kind() {
        io::ErrorKind::NotFound => "git is not installed on Havn's server".to_owned(),
        _ => format!("git could not be started: {error}"),
    })?;
    if ended.status.success() {
        Ok(ended.stdout)
    } else {
        Err(reason(&ended.stderr))
    }
}

async fn printed(command: Command) -> Result<String, String> {
    let output = output(command).await?;
    Ok(String::from_utf8_lossy(&output).into_owned())
}

/// The last thing Git complained about, as part of a sentence.
fn reason(complaints: &[u8]) -> String {
    let complaints = String::from_utf8_lossy(complaints);
    let last = complaints.lines().rfind(|line| !line.trim().is_empty());
    let last = last.unwrap_or("git failed without saying why");
    let last = last.strip_prefix("fatal: ").unwrap_or(last);
    last.trim().trim_end_matches('.').to_owned()
}

/// Deletes the folder at `path` in the background. One that is not deleted
/// is tried again at the next start.
fn delete(path: PathBuf) {
    std::thread::spawn(move || {
        if let Err(error) = fs::remove_dir_all(&path) {
            tracing::warn!(path = %path.display(), %error, "an old repository could not be deleted");
        }
    });
}

/// What the command that `prepare` gives prints while it is fed `request`.
/// It is started when the first piece is asked for.
fn piped(
    request: Pieces,
    prepare: impl Future<Output = io::Result<Command>> + Send + 'static,
) -> Pieces {
    stream::once(async move { Running::start(prepare.await?, request) })
        .map_ok(|running| {
            stream::try_unfold(running, |mut running| async move {
                let piece = running.next().await?;
                Ok(piece.map(|piece| (piece, running)))
            })
        })
        .try_flatten()
        .boxed()
}

/// A Git that is fed and listened to at the same time. It ends when this is
/// dropped.
struct Running {
    child: Child,
    answer: ChildStdout,
    feeding: AbortOnDropHandle<io::Result<()>>,
    complaints: AbortOnDropHandle<Vec<u8>>,
}

impl Running {
    fn start(mut command: Command, request: Pieces) -> io::Result<Self> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let (Some(stdin), Some(answer), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            return Err(io::Error::other("git was started without its pipes"));
        };
        Ok(Self {
            child,
            answer,
            feeding: AbortOnDropHandle::new(tokio::spawn(feed(request, stdin))),
            complaints: AbortOnDropHandle::new(tokio::spawn(complaints(stderr))),
        })
    }

    async fn next(&mut self) -> io::Result<Option<Vec<u8>>> {
        let mut piece = vec![0; PIECE];
        let read = self.answer.read(&mut piece).await?;
        if read > 0 {
            piece.truncate(read);
            return Ok(Some(piece));
        }
        // A request that broke off says more than Git's surprise at it.
        (&mut self.feeding).await??;
        if self.child.wait().await?.success() {
            return Ok(None);
        }
        let complaints = (&mut self.complaints).await?;
        Err(io::Error::other(reason(&complaints)))
    }
}

/// Gives `request` to Git. What Git does not want to read is thrown away,
/// for the client hears why only when it has sent everything. If the
/// request breaks off, so does Git's input, at which Git undoes what it
/// began.
async fn feed(mut request: Pieces, mut stdin: ChildStdin) -> io::Result<()> {
    let mut wanted = true;
    while let Some(piece) = request.try_next().await? {
        wanted = wanted && stdin.write_all(&piece).await.is_ok();
    }
    Ok(())
}

async fn complaints(mut stderr: impl AsyncRead + Unpin) -> Vec<u8> {
    let mut read = Vec::new();
    let _ = (&mut stderr).take(COMPLAINT).read_to_end(&mut read).await;
    let _ = tokio::io::copy(&mut stderr, &mut tokio::io::sink()).await;
    read
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_s_last_complaint_is_the_reason() {
        assert_eq!(
            reason(b"error: object 4f2c\nfatal: not a tree object: web.\n\n"),
            "not a tree object: web"
        );
        assert_eq!(reason(b""), "git failed without saying why");
    }
}

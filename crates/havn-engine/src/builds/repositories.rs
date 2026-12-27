//! The repositories people push their code to, one for each app.
//!
//! The engine knows no Git, so working on them is a trait: the binary gives
//! one that runs the server's own `git`, tests give one that answers as
//! told.

use std::collections::BTreeMap;
use std::fmt;

use async_trait::async_trait;
use futures_util::stream::BoxStream;
use havn_types::AppName;

/// Where people push to on Havn's own address, before the app's name. The
/// same as in `havn_api_types::paths`, which the server answers at.
pub const PUSH_PATH: &str = "/git";

/// The folder of the data directory the repositories are in.
pub const REPOSITORIES_DIR: &str = "git";

/// The most one push may hold, as it is sent: 2 GiB.
pub const PUSH_LIMIT_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Bytes, a piece at a time.
pub type Pieces = BoxStream<'static, std::io::Result<Vec<u8>>>;

/// The commit each branch of a repository points at, by the branch's name.
pub type Branches = BTreeMap<String, String>;

/// What a Git client wants of a repository.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Service {
    /// `git push`.
    Receive,
    /// `git clone` and `git fetch`.
    Upload,
}

/// What goes wrong is said in words for a person, without a full stop.
#[async_trait]
pub trait Repositories: Send + Sync + fmt::Debug {
    /// Makes sure `app` has a repository, whose main branch is `branch` if
    /// one is given.
    async fn prepare(&self, app: &AppName, branch: Option<&str>) -> Result<(), String>;

    /// Git's answer to a client that asks what `app`'s repository has.
    async fn advertise(&self, app: &AppName, service: Service) -> Result<Vec<u8>, String>;

    /// Git's answer to `request`, which ends with an error if the request
    /// was cut off or Git failed. Letting go of it ends Git. One push of an
    /// app is received at a time, and what one that was cut off left behind
    /// goes first.
    fn answer(&self, app: &AppName, service: Service, request: Pieces) -> Pieces;

    /// The branches of `app`'s repository: none if it has no repository.
    async fn branches(&self, app: &AppName) -> Result<Branches, String>;

    /// `folder` of `commit` as a tar; empty for the top.
    fn archive(&self, app: &AppName, commit: &str, folder: &str) -> Pieces;

    /// From now on `app` has no repository. Quick, so commands may call it:
    /// the files are deleted in the background.
    fn remove(&self, app: &AppName) -> Result<(), String>;
}

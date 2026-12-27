//! Whether an image registry can be reached, and takes the account Havn
//! holds for it.
//!
//! The engine knows no HTTP, so the check is a trait: the binary gives one
//! that asks the registry over HTTPS, tests give one that answers as told.

use async_trait::async_trait;
use havn_runtime_api::RegistryAuth;

#[async_trait]
pub trait RegistryProbe: Send + Sync + std::fmt::Debug {
    /// Asks the registry at `address` (`ghcr.io/acme`: host, optional port,
    /// optional path) whether it answers and, with `auth`, whether it
    /// accepts the account. Says what went wrong, in words for a person,
    /// such as `it did not answer` or `it refused the user and token`.
    async fn check(&self, address: &str, auth: Option<&RegistryAuth>) -> Result<(), String>;
}

/// Asks a container itself, without following redirects.
#[async_trait]
pub trait WebProbe: Send + Sync + std::fmt::Debug {
    /// The status a GET of `path` is answered with. `None` without an answer
    /// within `timeout`.
    async fn status(
        &self,
        endpoint: std::net::SocketAddr,
        path: &str,
        timeout: std::time::Duration,
    ) -> Option<u16>;
}

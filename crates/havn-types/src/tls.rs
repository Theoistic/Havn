//! Certificates, as the engine and the TLS code that serves and fetches
//! them pass them to each other.
//!
//! The engine keeps certificates (their private keys locked with the
//! installation's key) and decides when to ask a certificate authority for
//! one; the reverse proxy serves them and holds the code that reads them
//! and speaks ACME. These types are what crosses between the two, here so
//! that neither side depends on the other.

use std::fmt;

use crate::Timestamp;

/// A certificate the proxy serves, by the name a client asks for. The
/// private key is in clear, so this is kept in memory only: it is never
/// serialized and never printed.
#[derive(Clone, PartialEq, Eq)]
pub struct Certificate {
    /// The host it is served for. A wildcard host (`*.example.com`) is
    /// served for one label in place of the `*`.
    pub host: String,
    /// The chain in PEM, the server's own certificate first.
    pub chain: String,
    /// The private key in PEM.
    pub key: String,
}

impl fmt::Debug for Certificate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Certificate")
            .field("host", &self.host)
            .finish_non_exhaustive()
    }
}

/// What reading a certificate found out about it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CertFacts {
    /// Every DNS name it covers, in lower case.
    pub names: Vec<String>,
    /// Who signed it, as a person would name them.
    pub issuer: String,
    pub not_before: Timestamp,
    pub expires: Timestamp,
}

/// A certificate as a certificate authority handed it over, with the key
/// made for it, both in PEM. Never printed.
#[derive(Clone, PartialEq, Eq)]
pub struct Issued {
    /// The chain, the server's own certificate first.
    pub chain: String,
    pub key: String,
}

impl fmt::Debug for Issued {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Issued(kept)")
    }
}

/// Why a certificate authority gave no certificate, or no account.
/// Displayed, each is the reason a person is shown.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum IssueError {
    /// The authority will not issue to this installation for a while.
    /// `until` is when it said to ask again, if it said.
    #[error("Let's Encrypt is limiting how many certificates it issues")]
    RateLimited { until: Option<Timestamp> },
    /// The authority knows no account of Havn's, or not this one any more.
    #[error("Let's Encrypt has no account for Havn")]
    NoAccount,
    /// Any other refusal: the name did not prove, the authority could not
    /// be reached, it refused the order. In words for a person.
    #[error("{0}")]
    Refused(String),
}

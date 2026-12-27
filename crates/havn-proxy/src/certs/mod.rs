//! Certificates: read and checked here ([`read`]), served by the name a
//! client asks for, and fetched from an ACME authority ([`acme`]).
//!
//! The proxy keeps no certificate on disk. The engine keeps them, their
//! private keys locked with the installation's key, and hands the whole
//! set over whenever it changes ([`crate::Proxy::set_certificates`]); the
//! store swaps it in at once, so a new or renewed certificate is served
//! from the next handshake without a restart.

pub mod acme;
mod validate;

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, PoisonError, RwLock};

use havn_types::Timestamp;
use havn_types::tls::Certificate;
use rustls::crypto::CryptoProvider;
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;

pub use validate::{CertError, read};

/// A certificate ready for handshakes.
struct Entry {
    not_before: Timestamp,
    expires: Timestamp,
    key: Arc<CertifiedKey>,
}

/// The certificates being served, by host, in memory.
pub(crate) struct CertStore {
    provider: Arc<CryptoProvider>,
    entries: RwLock<HashMap<String, Entry>>,
}

impl fmt::Debug for CertStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CertStore").finish_non_exhaustive()
    }
}

impl CertStore {
    pub fn new() -> Self {
        Self {
            provider: Arc::new(validate::provider()),
            entries: RwLock::default(),
        }
    }

    /// Serves `certificates` from now on, in place of what was served. One
    /// that cannot be read is logged and left out; the rest are served.
    pub fn replace(&self, certificates: &[Certificate]) {
        let mut entries = HashMap::new();
        for certificate in certificates {
            match validate::parse(
                &certificate.host,
                &certificate.chain,
                &certificate.key,
                &self.provider,
            ) {
                Ok(parsed) => {
                    entries.insert(
                        certificate.host.clone(),
                        Entry {
                            not_before: parsed.facts.not_before,
                            expires: parsed.facts.expires,
                            key: parsed.key,
                        },
                    );
                }
                Err(error) => {
                    tracing::warn!(host = %certificate.host, %error, "a certificate cannot be served");
                }
            }
        }
        *self.entries.write().unwrap_or_else(PoisonError::into_inner) = entries;
    }

    /// The entry a handshake for `name` uses: the host's own, else the
    /// wildcard host's.
    fn find<T>(&self, name: &str, read: impl Fn(&Entry) -> T) -> Option<T> {
        let entries = self.entries.read().unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = entries.get(name) {
            return Some(read(entry));
        }
        let (_, rest) = name.split_once('.')?;
        entries.get(&format!("*.{rest}")).map(read)
    }

    /// Whether a handshake for `host` would get a certificate that is
    /// valid at `now`.
    pub fn serves(&self, host: &str, now: Timestamp) -> bool {
        self.find(host, |entry| entry.not_before <= now && now < entry.expires)
            .unwrap_or(false)
    }

    /// The TLS settings for serving from this store: HTTP/2 and HTTP/1.1,
    /// the certificate picked by SNI.
    pub fn server_config(self: &Arc<Self>) -> Result<rustls::ServerConfig, rustls::Error> {
        let mut config = rustls::ServerConfig::builder_with_provider(Arc::clone(&self.provider))
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(BySni(Arc::clone(self))));
        config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        Ok(config)
    }
}

/// Picks the certificate by the name in the client's hello. A name
/// without one fails its handshake.
#[derive(Debug)]
struct BySni(Arc<CertStore>);

impl ResolvesServerCert for BySni {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let name = hello.server_name()?.to_ascii_lowercase();
        self.0.find(&name, |entry| Arc::clone(&entry.key))
    }
}

#[cfg(test)]
mod tests;

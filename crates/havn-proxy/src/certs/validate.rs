//! Reading a certificate and its key, and checking that they belong
//! together and to the host. The refusals are the UI's words.

use std::sync::Arc;

use havn_types::Timestamp;
use havn_types::tls::CertFacts;
use rustls::crypto::CryptoProvider;
use rustls::sign::CertifiedKey;
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, PrivateKeyDer};
use x509_parser::certificate::X509Certificate;
use x509_parser::extensions::GeneralName;

/// Why a certificate cannot be used. Displayed, each is the sentence a
/// person is shown.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum CertError {
    #[error(
        "That is not a certificate in PEM form: it starts with -----BEGIN CERTIFICATE-----. Nothing was changed."
    )]
    NotACertificate,
    #[error(
        "That is not a private key in PEM form: it starts with -----BEGIN PRIVATE KEY-----. Nothing was changed."
    )]
    NotAKey,
    #[error("The private key does not belong to this certificate. Nothing was changed.")]
    KeyMismatch,
    #[error("The certificate is for {covers} and does not cover {host}. Nothing was changed.")]
    OtherHost { covers: String, host: String },
    #[error(
        "The certificates are out of order: the one for the domain comes first, then the one that signed it, and so on. Certificate {position} was not signed by the one after it. Nothing was changed."
    )]
    OutOfOrder { position: usize },
    #[error("The certificate ended on {}. Nothing was changed.", iso_date(*.ended))]
    Expired { ended: Timestamp },
    #[error("The certificate is only valid from {}. Nothing was changed.", iso_date(*.from))]
    NotYetValid { from: Timestamp },
    #[error("The certificate could not be read: {0}. Nothing was changed.")]
    Unreadable(String),
}

/// The cryptography every certificate is read and served with.
pub(crate) fn provider() -> CryptoProvider {
    rustls::crypto::aws_lc_rs::default_provider()
}

/// A certificate that has been read, ready for handshakes.
pub(crate) struct Parsed {
    pub key: Arc<CertifiedKey>,
    pub facts: CertFacts,
}

/// Reads `certificate` (the chain, leaf first) and `key`, both PEM, for
/// `host`, and checks everything a person can get wrong when uploading
/// one: the form, the order of the chain, that the key belongs to it,
/// that it covers the host, and that it is valid at `now`.
pub fn read(
    host: &str,
    certificate: &str,
    key: &str,
    now: Timestamp,
) -> Result<CertFacts, CertError> {
    let facts = parse(host, certificate, key, &provider())?.facts;
    if facts.expires <= now {
        return Err(CertError::Expired {
            ended: facts.expires,
        });
    }
    if facts.not_before > now {
        return Err(CertError::NotYetValid {
            from: facts.not_before,
        });
    }
    Ok(facts)
}

/// [`read`] without the dates, for serving: a certificate that has since
/// expired is still offered, so that visitors read what is wrong in their
/// browser's warning and can go on. Nobody is sent to https with it.
pub(crate) fn parse(
    host: &str,
    certificate: &str,
    key: &str,
    provider: &CryptoProvider,
) -> Result<Parsed, CertError> {
    let chain: Vec<CertificateDer<'static>> =
        CertificateDer::pem_slice_iter(certificate.as_bytes())
            .collect::<Result<_, _>>()
            .map_err(|_| CertError::NotACertificate)?;
    if chain.is_empty() {
        return Err(CertError::NotACertificate);
    }
    let key = PrivateKeyDer::from_pem_slice(key.as_bytes()).map_err(|_| CertError::NotAKey)?;
    let parsed: Vec<X509Certificate<'_>> = chain
        .iter()
        .map(|der| {
            x509_parser::parse_x509_certificate(der.as_ref())
                .map(|(_, parsed)| parsed)
                .map_err(|error| CertError::Unreadable(error.to_string()))
        })
        .collect::<Result<_, _>>()?;
    if let Some(position) = parsed
        .windows(2)
        .position(|pair| pair[0].issuer().as_raw() != pair[1].subject().as_raw())
    {
        return Err(CertError::OutOfOrder {
            position: position + 1,
        });
    }
    let leaf = &parsed[0];
    let names = dns_names(leaf);
    let issuer = leaf
        .issuer()
        .iter_organization()
        .chain(leaf.issuer().iter_common_name())
        .find_map(|name| name.as_str().ok())
        .unwrap_or("an unnamed issuer")
        .to_owned();
    let validity = leaf.validity();
    let not_before = Timestamp::from_millis(validity.not_before.timestamp() * 1_000);
    let expires = Timestamp::from_millis(validity.not_after.timestamp() * 1_000);

    let signing = provider
        .key_provider
        .load_private_key(key)
        .map_err(|error| {
            CertError::Unreadable(format!("the private key cannot be used ({error})"))
        })?;
    let certified = CertifiedKey::new(chain, signing);
    if certified.keys_match().is_err() {
        return Err(CertError::KeyMismatch);
    }
    if !names.iter().any(|name| covers(name, host)) {
        return Err(CertError::OtherHost {
            covers: if names.is_empty() {
                "no host name".to_owned()
            } else {
                names.join(", ")
            },
            host: host.to_owned(),
        });
    }
    Ok(Parsed {
        key: Arc::new(certified),
        facts: CertFacts {
            names,
            issuer,
            not_before,
            expires,
        },
    })
}

/// The DNS names of the subject alternative names, or else the subject's
/// common name, as browsers did before SANs.
fn dns_names(certificate: &X509Certificate<'_>) -> Vec<String> {
    let mut names: Vec<String> = match certificate.subject_alternative_name() {
        Ok(Some(san)) => san
            .value
            .general_names
            .iter()
            .filter_map(|name| match name {
                GeneralName::DNSName(dns) => Some(dns.to_ascii_lowercase()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    if names.is_empty() {
        names = certificate
            .subject()
            .iter_common_name()
            .filter_map(|name| name.as_str().ok())
            .map(str::to_ascii_lowercase)
            .collect();
    }
    names
}

/// Whether a certificate for `name` may be shown for `host`. A wildcard
/// name covers exactly one label; a wildcard host is covered only by the
/// same wildcard.
fn covers(name: &str, host: &str) -> bool {
    if name == host {
        return true;
    }
    match (name.strip_prefix("*."), host.split_once('.')) {
        (Some(rest), Some((label, host_rest))) => {
            label != "*" && !label.is_empty() && host_rest == rest
        }
        _ => false,
    }
}

/// `2027-03-14`, in UTC.
pub(super) fn iso_date(at: Timestamp) -> String {
    // Days to a civil date, after Howard Hinnant's `civil_from_days`.
    let days = at.as_millis().div_euclid(86_400_000);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcards_cover_one_label() {
        assert!(covers("shop.example.com", "shop.example.com"));
        assert!(covers("*.example.com", "shop.example.com"));
        assert!(covers("*.example.com", "*.example.com"));
        assert!(!covers("*.example.com", "example.com"));
        assert!(!covers("*.example.com", "a.shop.example.com"));
        assert!(!covers("shop.example.com", "*.example.com"));
        assert!(!covers("shop.example.com", "blog.example.com"));
    }

    #[test]
    fn dates_are_written_in_utc() {
        assert_eq!(iso_date(Timestamp::from_millis(0)), "1970-01-01");
        assert_eq!(
            iso_date(Timestamp::from_millis(1_798_675_200_000)),
            "2026-12-31"
        );
        assert_eq!(
            iso_date(Timestamp::from_millis(951_782_400_000)),
            "2000-02-29"
        );
    }
}

use rcgen::{CertificateParams, CertifiedIssuer, DnType, IsCa, KeyPair, date_time_ymd};

use super::*;

/// 19 December 2026, noon UTC.
const NOW: Timestamp = Timestamp::from_millis(1_797_681_600_000);

struct Pem {
    cert: String,
    key: String,
}

fn params(names: &[&str], from: (i32, u8, u8), until: (i32, u8, u8)) -> CertificateParams {
    let mut params = CertificateParams::new(
        names
            .iter()
            .map(|name| (*name).to_owned())
            .collect::<Vec<_>>(),
    )
    .expect("parameters");
    params.not_before = date_time_ymd(from.0, from.1, from.2);
    params.not_after = date_time_ymd(until.0, until.1, until.2);
    params
}

fn certificate(names: &[&str], from: (i32, u8, u8), until: (i32, u8, u8)) -> Pem {
    let key = KeyPair::generate().expect("a key");
    let mut params = params(names, from, until);
    params
        .distinguished_name
        .push(DnType::OrganizationName, "Example Trust CA");
    let cert = params.self_signed(&key).expect("a certificate");
    Pem {
        cert: cert.pem(),
        key: key.serialize_pem(),
    }
}

fn valid(names: &[&str]) -> Pem {
    certificate(names, (2026, 1, 1), (2027, 6, 1))
}

/// A certificate for `name` signed by an authority of its own, and the
/// authority's certificate.
fn signed(name: &str) -> (Pem, String) {
    let mut authority = params(&[], (2025, 1, 1), (2030, 1, 1));
    authority.is_ca = IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    authority
        .distinguished_name
        .push(DnType::CommonName, "Example Issuing CA");
    let authority = CertifiedIssuer::self_signed(authority, KeyPair::generate().expect("a key"))
        .expect("an authority");
    let key = KeyPair::generate().expect("a key");
    let leaf = params(&[name], (2026, 1, 1), (2027, 6, 1))
        .signed_by(&key, &authority)
        .expect("a certificate");
    (
        Pem {
            cert: leaf.pem(),
            key: key.serialize_pem(),
        },
        authority.pem(),
    )
}

#[test]
fn a_good_certificate_is_read_and_described() {
    let pem = valid(&["shop.example.com", "www.shop.example.com"]);
    let facts = read("shop.example.com", &pem.cert, &pem.key, NOW).expect("accepted");
    assert_eq!(facts.issuer, "Example Trust CA");
    assert_eq!(facts.names, ["shop.example.com", "www.shop.example.com"]);
    assert_eq!(validate::iso_date(facts.expires), "2027-06-01");
}

#[test]
fn refusals_use_the_words_of_the_ui() {
    let pem = valid(&["shop.example.com"]);
    let other = valid(&["shop.example.com"]);
    let cases = [
        ("garbage", pem.key.as_str(), CertError::NotACertificate),
        (pem.cert.as_str(), "garbage", CertError::NotAKey),
        (
            pem.cert.as_str(),
            other.key.as_str(),
            CertError::KeyMismatch,
        ),
    ];
    for (cert, key, refusal) in cases {
        assert_eq!(read("shop.example.com", cert, key, NOW), Err(refusal));
    }
    let elsewhere = valid(&["shop.example.org"]);
    let refusal =
        read("shop.example.com", &elsewhere.cert, &elsewhere.key, NOW).expect_err("refused");
    assert_eq!(
        refusal.to_string(),
        "The certificate is for shop.example.org and does not cover shop.example.com. Nothing was changed."
    );
    assert_eq!(
        CertError::NotACertificate.to_string(),
        "That is not a certificate in PEM form: it starts with -----BEGIN CERTIFICATE-----. Nothing was changed."
    );
}

#[test]
fn expired_and_future_certificates_are_refused() {
    let old = certificate(&["shop.example.com"], (2020, 1, 1), (2021, 1, 1));
    let refusal = read("shop.example.com", &old.cert, &old.key, NOW).expect_err("refused");
    assert_eq!(
        refusal.to_string(),
        "The certificate ended on 2021-01-01. Nothing was changed."
    );
    let early = certificate(&["shop.example.com"], (2030, 1, 1), (2031, 1, 1));
    assert!(matches!(
        read("shop.example.com", &early.cert, &early.key, NOW),
        Err(CertError::NotYetValid { .. })
    ));
}

#[test]
fn a_chain_is_read_leaf_first_and_refused_out_of_order() {
    let (leaf, authority) = signed("shop.example.com");
    let chain = format!("{}{authority}", leaf.cert);
    let facts = read("shop.example.com", &chain, &leaf.key, NOW).expect("in order");
    assert_eq!(facts.issuer, "Example Issuing CA");

    let reversed = format!("{authority}{}", leaf.cert);
    assert_eq!(
        read("shop.example.com", &reversed, &leaf.key, NOW),
        Err(CertError::OutOfOrder { position: 1 })
    );
    let unrelated = valid(&["other.example.com"]);
    let stray = format!("{}{}", leaf.cert, unrelated.cert);
    assert_eq!(
        read("shop.example.com", &stray, &leaf.key, NOW),
        Err(CertError::OutOfOrder { position: 1 })
    );
}

#[test]
fn a_wildcard_certificate_covers_one_label_below_it() {
    let pem = valid(&["*.example.com"]);
    read("*.example.com", &pem.cert, &pem.key, NOW).expect("for the wildcard itself");
    read("blog.example.com", &pem.cert, &pem.key, NOW).expect("for a host under it");
    assert!(matches!(
        read("a.blog.example.com", &pem.cert, &pem.key, NOW),
        Err(CertError::OtherHost { .. })
    ));

    let store = CertStore::new();
    store.replace(&[Certificate {
        host: "*.example.com".to_owned(),
        chain: pem.cert,
        key: pem.key,
    }]);
    assert!(store.serves("shop.example.com", NOW));
    assert!(!store.serves("a.shop.example.com", NOW));
}

#[test]
fn the_store_serves_what_it_was_last_given_and_skips_what_it_cannot_read() {
    let shop = valid(&["shop.example.com"]);
    let blog = valid(&["blog.example.com"]);
    let store = CertStore::new();
    store.replace(&[
        Certificate {
            host: "shop.example.com".to_owned(),
            chain: shop.cert.clone(),
            key: shop.key.clone(),
        },
        Certificate {
            host: "blog.example.com".to_owned(),
            chain: blog.cert,
            key: "broken".to_owned(),
        },
    ]);
    assert!(store.serves("shop.example.com", NOW));
    assert!(!store.serves("blog.example.com", NOW), "unreadable");
    assert!(
        !store.serves(
            "shop.example.com",
            Timestamp::from_millis(1_900_000_000_000)
        ),
        "not once it has ended"
    );

    store.replace(&[]);
    assert!(!store.serves("shop.example.com", NOW), "taken away");
}

#[test]
fn a_certificate_never_prints_its_key() {
    let pem = valid(&["shop.example.com"]);
    let certificate = Certificate {
        host: "shop.example.com".to_owned(),
        chain: pem.cert,
        key: pem.key.clone(),
    };
    let printed = format!("{certificate:?}");
    assert!(printed.contains("shop.example.com"));
    assert!(!printed.contains("PRIVATE KEY"));
}

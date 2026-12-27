//! Certificates for the engine's tests: the proxy's real reading, a
//! certificate authority, a resolver and DNS providers that answer as the
//! test tells them, and certificates made on the spot.

#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv6Addr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use havn_engine::tls::{
    Authority, CertificateReader, DnsAccount, DnsError, DnsProviders, Resolver, ShowRecord, Tls,
    TxtRecord,
};
use havn_types::Timestamp;
use havn_types::tls::{CertFacts, IssueError, Issued};
use rcgen::{CertificateParams, DnType, KeyPair, date_time_ymd};

/// A certificate and its key in PEM.
pub struct Pem {
    pub chain: String,
    pub key: String,
}

/// A certificate for `names` from `issuer`, valid from 1 December 2026
/// until `until`.
pub fn certificate(names: &[&str], issuer: &str, until: (i32, u8, u8)) -> Pem {
    let key = KeyPair::generate().unwrap();
    let mut params = CertificateParams::new(
        names
            .iter()
            .map(|name| (*name).to_owned())
            .collect::<Vec<_>>(),
    )
    .unwrap();
    params.not_before = date_time_ymd(2026, 12, 1);
    params.not_after = date_time_ymd(until.0, until.1, until.2);
    params
        .distinguished_name
        .push(DnType::OrganizationName, issuer);
    Pem {
        chain: params.self_signed(&key).unwrap().pem(),
        key: key.serialize_pem(),
    }
}

/// Reads certificates exactly as the server does.
#[derive(Debug)]
pub struct ProxyReader;

impl CertificateReader for ProxyReader {
    fn read(
        &self,
        host: &str,
        chain: &str,
        key: &str,
        now: Timestamp,
    ) -> Result<CertFacts, String> {
        havn_proxy::certs::read(host, chain, key, now).map_err(|error| error.to_string())
    }
}

/// What the fake authority does with the next requests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    /// Issues a certificate valid until this date.
    Issue((i32, u8, u8)),
    Refuse(String),
    RateLimit,
}

/// A certificate authority that answers as told, and remembers what it
/// was asked.
#[derive(Debug)]
pub struct FakeAuthority {
    pub answer: Mutex<Answer>,
    /// Every host a certificate was asked for, in order.
    pub asked: Mutex<Vec<String>>,
    /// How many accounts were opened.
    pub accounts: Mutex<u32>,
}

/// The account the fake authority opens: a secret that must never be
/// written anywhere in clear.
pub const ACCOUNT: &str = "fake-acme-account-key-5f3c9a";

impl FakeAuthority {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            answer: Mutex::new(Answer::Issue((2027, 3, 19))),
            asked: Mutex::new(Vec::new()),
            accounts: Mutex::new(0),
        })
    }

    pub fn answers(&self, answer: Answer) {
        *self.answer.lock().unwrap() = answer;
    }

    pub fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }
}

#[async_trait]
impl Authority for FakeAuthority {
    fn directory(&self) -> &str {
        "https://acme.test/directory"
    }

    async fn register(&self) -> Result<String, IssueError> {
        *self.accounts.lock().unwrap() += 1;
        Ok(ACCOUNT.to_owned())
    }

    async fn issue(
        &self,
        account: &str,
        host: &str,
        dns: Option<&dyn ShowRecord>,
    ) -> Result<Issued, IssueError> {
        assert_eq!(account, ACCOUNT, "issued with the account it opened");
        self.asked.lock().unwrap().push(host.to_owned());
        assert_eq!(
            dns.is_some(),
            host.starts_with("*."),
            "how {host} is proven"
        );
        if let Some(dns) = dns {
            let name = format!("_acme-challenge.{}", host.trim_start_matches("*."));
            let value = format!("proof of {host}");
            let shown = dns.show(TxtRecord { name, value }).await;
            shown.map_err(IssueError::Refused)?;
        }
        match self.answer.lock().unwrap().clone() {
            Answer::Issue(until) => {
                let pem = certificate(&[host], "Fake Encrypt", until);
                Ok(Issued {
                    chain: pem.chain,
                    key: pem.key,
                })
            }
            Answer::Refuse(reason) => Err(IssueError::Refused(reason)),
            Answer::RateLimit => Err(IssueError::RateLimited { until: None }),
        }
    }
}

/// A DNS that answers as told, and the providers whose records it shows; a
/// name it was not told about does not resolve.
#[derive(Debug, Default)]
pub struct FakeDns {
    pub names: Mutex<BTreeMap<String, Vec<IpAddr>>>,
    /// The addresses this server has over IPv6.
    pub own: Mutex<Vec<Ipv6Addr>>,
    /// The TXT records that stand now, by the provider they are at.
    pub records: Mutex<Vec<(String, TxtRecord)>>,
    /// Every record that was ever put.
    pub put: Mutex<Vec<TxtRecord>>,
    /// What the providers say to everything they are asked, instead of
    /// doing it. A token is taken when it begins with "good".
    pub trouble: Mutex<Option<DnsError>>,
    /// What the providers say to a new record alone.
    pub refuses: Mutex<Option<DnsError>>,
    /// Why a record that is taken away stays.
    pub sticks: Mutex<Option<String>>,
    /// How often a provider was asked to take a record away.
    pub taking_away: Mutex<usize>,
    /// Why a record that was put does not appear.
    pub hides: Mutex<Option<String>>,
    /// Copies the first folder to the second while a record stands: what
    /// the disk holds if Havn is killed then.
    pub copies: Mutex<Option<(PathBuf, PathBuf)>>,
}

impl FakeDns {
    pub fn standing(&self) -> Vec<TxtRecord> {
        let records = self.records.lock().unwrap();
        records.iter().map(|(_, record)| record.clone()).collect()
    }

    fn answer(&self, account: &DnsAccount) -> Result<(), DnsError> {
        if let Some(trouble) = self.trouble.lock().unwrap().clone() {
            return Err(trouble);
        }
        if account.token.starts_with("good") {
            Ok(())
        } else {
            Err(DnsError::Rejected("the token is not valid".to_owned()))
        }
    }

    /// An account whose token has "elsewhere" in it has no zone for any of
    /// the records.
    fn zone(&self, account: &DnsAccount) -> Result<(), DnsError> {
        if account.token.contains("elsewhere") {
            return Err(DnsError::NoZone("the account has no such zone".to_owned()));
        }
        Ok(())
    }

    pub fn points(&self, name: &str, address: &str) {
        self.points_to(name, &[address]);
    }

    pub fn points_to(&self, name: &str, addresses: &[&str]) {
        let addresses = addresses.iter().map(|address| address.parse().unwrap());
        self.names
            .lock()
            .unwrap()
            .insert(name.to_owned(), addresses.collect());
    }
}

#[async_trait]
impl Resolver for FakeDns {
    async fn resolve(&self, name: &str) -> Result<Vec<IpAddr>, String> {
        self.names
            .lock()
            .unwrap()
            .get(name)
            .cloned()
            .ok_or_else(|| "no such name".to_owned())
    }

    fn is_own(&self, address: Ipv6Addr) -> bool {
        self.own.lock().unwrap().contains(&address)
    }

    async fn appears(&self, record: &TxtRecord) -> Result<(), String> {
        assert!(self.standing().contains(record), "it was put before");
        if let Some((from, to)) = &*self.copies.lock().unwrap() {
            std::fs::create_dir_all(to).unwrap();
            for file in std::fs::read_dir(from).unwrap() {
                let file = file.unwrap();
                if file.file_type().unwrap().is_file() {
                    std::fs::copy(file.path(), to.join(file.file_name())).unwrap();
                }
            }
        }
        match self.hides.lock().unwrap().clone() {
            Some(reason) => Err(reason),
            None => Ok(()),
        }
    }
}

#[async_trait]
impl DnsProviders for FakeDns {
    async fn check(&self, account: &DnsAccount) -> Result<(), DnsError> {
        self.answer(account)
    }

    async fn put(&self, account: &DnsAccount, record: &TxtRecord) -> Result<(), DnsError> {
        self.answer(account)?;
        self.zone(account)?;
        if let Some(refused) = self.refuses.lock().unwrap().clone() {
            return Err(refused);
        }
        self.put.lock().unwrap().push(record.clone());
        let mut records = self.records.lock().unwrap();
        records.push((account.provider.clone(), record.clone()));
        Ok(())
    }

    async fn take_away(&self, account: &DnsAccount, record: &TxtRecord) -> Result<(), DnsError> {
        *self.taking_away.lock().unwrap() += 1;
        self.answer(account)?;
        self.zone(account)?;
        if let Some(reason) = self.sticks.lock().unwrap().clone() {
            return Err(DnsError::Failed(reason));
        }
        let stood = (account.provider.clone(), record.clone());
        self.records
            .lock()
            .unwrap()
            .retain(|record| *record != stood);
        Ok(())
    }
}

/// The real reader with `authority` and `dns`.
pub fn tls(authority: &Arc<FakeAuthority>, dns: &Arc<FakeDns>) -> Tls {
    Tls {
        reader: Some(Arc::new(ProxyReader)),
        authority: Some(Arc::clone(authority) as Arc<dyn Authority>),
        resolver: Some(Arc::clone(dns) as Arc<dyn Resolver>),
        dns: Some(Arc::clone(dns) as Arc<dyn DnsProviders>),
    }
}

//! What the engine needs from code it does not contain to look after
//! certificates: reading one, asking a certificate authority for one,
//! looking names up, and changing records at a DNS provider.
//!
//! The engine knows no TLS and no network, so these are traits: the binary
//! gives the real ones (the proxy's certificate reading and ACME client,
//! the system's resolver, a client for each provider), tests give ones that
//! answer as told. All but the reading takes time, so it never runs in
//! `exec` or `tick`: the domains area writes down a [`Job`], the engine
//! carries it out off the tick, and what it learnt comes back as [`News`]
//! with the next tick.
//!
//! The one thing that cannot wait for the next tick is a DNS record: it is
//! written down and saved before it is put, so that whatever happens to
//! Havn then, it is taken away again.

use std::fmt;
use std::future::Future;
use std::net::{IpAddr, Ipv6Addr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use havn_types::Timestamp;
use havn_types::tls::{CertFacts, IssueError, Issued};
use serde::{Deserialize, Serialize};

/// How long an authority gets to open an account, and then to issue. One
/// certificate is asked for at a time, so a request that never ends would
/// hold up all the others.
const ANSWER_WITHIN: Duration = Duration::from_secs(5 * 60);
/// The same when a DNS record proves the name: it has to reach the zone's
/// name servers first, which the resolver waits for in between.
const ANSWER_WITHIN_OVER_DNS: Duration = Duration::from_secs(20 * 60);
/// How long a DNS provider gets to say whether a credential is good, or to
/// take a record away.
const PROVIDER_WITHIN: Duration = Duration::from_secs(2 * 60);

/// Reads certificates.
pub trait CertificateReader: Send + Sync + fmt::Debug {
    /// Reads `chain` (PEM, the domain's own certificate first) and `key`
    /// for `host`, and checks that they can be served for it at `now`.
    /// Says what is wrong in a sentence for a person.
    fn read(&self, host: &str, chain: &str, key: &str, now: Timestamp)
    -> Result<CertFacts, String>;
}

/// An ACME certificate authority, such as Let's Encrypt.
#[async_trait]
pub trait Authority: Send + Sync + fmt::Debug {
    /// The directory it speaks to. An account belongs to one directory.
    fn directory(&self) -> &str;

    /// Opens an account. What comes back proves it later and holds its
    /// private key: a secret to keep locked.
    async fn register(&self) -> Result<String, IssueError>;

    /// Gets a certificate for `host` with `account`, proving the name: by
    /// the record that `dns` shows, or by a web request without it.
    async fn issue(
        &self,
        account: &str,
        host: &str,
        dns: Option<&dyn ShowRecord>,
    ) -> Result<Issued, IssueError>;
}

/// Shows an authority a DNS record.
#[async_trait]
pub trait ShowRecord: Send + Sync {
    /// Puts `record` and returns once the zone's name servers answer with
    /// it, or says why they do not.
    async fn show(&self, record: TxtRecord) -> Result<(), String>;
}

/// A TXT record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TxtRecord {
    /// In full, without a dot at the end.
    pub name: String,
    pub value: String,
}

/// The DNS providers Havn can put a record at.
#[async_trait]
pub trait DnsProviders: Send + Sync + fmt::Debug {
    /// Whether the provider takes the credential.
    async fn check(&self, account: &DnsAccount) -> Result<(), DnsError>;

    /// Puts `record`, beside others of the same name.
    async fn put(&self, account: &DnsAccount, record: &TxtRecord) -> Result<(), DnsError>;

    /// Takes `record` away and leaves others of the same name. One that is
    /// not there is no failure.
    async fn take_away(&self, account: &DnsAccount, record: &TxtRecord) -> Result<(), DnsError>;
}

/// The credential for one DNS provider in clear, on its way there or to
/// being locked. Never printed.
#[derive(Clone, PartialEq, Eq)]
pub struct DnsAccount {
    pub provider: String,
    pub token: String,
}

impl fmt::Debug for DnsAccount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DnsAccount({}, kept)", self.provider)
    }
}

/// Why a DNS provider did not do what it was asked, in words that follow
/// its name and a colon.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DnsError {
    /// It does not take the credential, or not for this. Nothing changed.
    Rejected(String),
    /// It takes the credential, which reaches no zone that the record could
    /// be in. Nothing changed.
    NoZone(String),
    /// Anything else, as when it is down or slow. What was asked may have
    /// been done all the same.
    Failed(String),
}

impl DnsError {
    pub fn reason(&self) -> &str {
        match self {
            DnsError::Rejected(reason) | DnsError::NoZone(reason) | DnsError::Failed(reason) => {
                reason
            }
        }
    }
}

/// A record that was put, or is about to be, with whose credential.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Put {
    /// An app, or Havn itself.
    pub owner: String,
    pub provider: String,
    pub record: TxtRecord,
}

/// Looks names up in the DNS.
#[async_trait]
pub trait Resolver: Send + Sync + fmt::Debug {
    /// The addresses `name` resolves to, or why it resolves to none.
    async fn resolve(&self, name: &str) -> Result<Vec<IpAddr>, String>;

    /// Whether visitors reach this server at `address`, because it is one of
    /// its own: `public_address` is most often the one over IPv4 alone.
    fn is_own(&self, _address: Ipv6Addr) -> bool {
        false
    }

    /// Waits until the zone's own name servers answer with `record`, for
    /// as long as that may take; or says why they do not.
    async fn appears(&self, record: &TxtRecord) -> Result<(), String>;
}

/// What the engine is given to look after certificates. Without a reader
/// uploads are refused; without an authority nothing is asked of Let's
/// Encrypt (the proxy that proves names is off); without a resolver no
/// name is looked up; without DNS providers no credential is taken. Each
/// says so where it matters.
#[derive(Clone, Debug, Default)]
pub struct Tls {
    pub reader: Option<Arc<dyn CertificateReader>>,
    pub authority: Option<Arc<dyn Authority>>,
    pub resolver: Option<Arc<dyn Resolver>>,
    pub dns: Option<Arc<dyn DnsProviders>>,
}

/// An ACME account in clear, on its way to the authority or to being
/// locked. Never printed.
#[derive(Clone, PartialEq, Eq)]
pub struct Account(pub String);

impl fmt::Debug for Account {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Account(kept)")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Job {
    /// Where does `host` point, and is it at `address` (this server's
    /// public address, or a name that resolves to it)?
    Look { host: String, address: String },
    /// Get a certificate for `host`, opening an account first when
    /// `account` is `None`. A wildcard is proven with the DNS credential
    /// in `dns`, any other name by a web request.
    Issue {
        host: String,
        account: Option<Account>,
        dns: Option<Credential>,
    },
    /// Does its provider take this credential?
    Try(Credential),
    /// Take away a record that stood when an earlier job ended.
    TakeAway { put: Put, credential: Credential },
}

/// A DNS credential and whose it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Credential {
    /// An app, or Havn itself.
    pub owner: String,
    pub account: DnsAccount,
}

/// Where a name was found to point.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pointing {
    Here,
    /// At these addresses, or at none, and not at this server.
    Elsewhere(String),
}

/// What a job learnt, for the next tick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum News {
    Looked {
        host: String,
        pointing: Pointing,
    },
    /// An account was opened at `directory`.
    Registered {
        directory: String,
        account: Account,
    },
    Issued {
        host: String,
        issued: Issued,
    },
    Failed {
        host: String,
        error: IssueError,
    },
    Tried {
        credential: Credential,
        answer: Result<(), DnsError>,
    },
    /// The provider does not take a credential any more that it accepted.
    NotTaken {
        credential: Credential,
        reason: String,
    },
    /// The provider said no to the record before anything changed.
    NotPut(Put),
    TookAway(Put),
    /// The record still stands, or may.
    LeftBehind {
        put: Put,
        error: DnsError,
    },
}

impl Job {
    /// Carries the job out with what `tls` holds, saying what it learnt.
    /// `remember` writes a DNS record down for good before it is put, or
    /// says why it cannot.
    pub async fn perform(
        self,
        tls: &Tls,
        remember: impl Fn(&Put) -> Result<(), String> + Send + Sync,
    ) -> Vec<News> {
        match self {
            Job::Look { host, address } => {
                let pointing = match &tls.resolver {
                    Some(resolver) => look(resolver.as_ref(), &host, &address).await,
                    None => Pointing::Elsewhere("nothing: Havn cannot look names up".to_owned()),
                };
                vec![News::Looked { host, pointing }]
            }
            Job::Issue { host, account, dns } => {
                let failed = |host, reason: &str| {
                    let error = IssueError::Refused(reason.to_owned());
                    vec![News::Failed { host, error }]
                };
                let Some(authority) = &tls.authority else {
                    return failed(
                        host,
                        "the reverse proxy is off, so Havn cannot prove the name",
                    );
                };
                if !host.starts_with("*.") {
                    return issue(authority.as_ref(), host, account, None, ANSWER_WITHIN).await;
                }
                let (Some(credential), Some(providers), Some(resolver)) =
                    (&dns, &tls.dns, &tls.resolver)
                else {
                    return failed(host, "Havn cannot open its DNS credential: set it again");
                };
                let showing = Showing {
                    providers: providers.as_ref(),
                    resolver: resolver.as_ref(),
                    credential,
                    remember: &remember,
                    shown: Mutex::default(),
                };
                let mut news = issue(
                    authority.as_ref(),
                    host,
                    account,
                    Some(&showing),
                    ANSWER_WITHIN_OVER_DNS,
                )
                .await;
                news.extend(showing.clean_up().await);
                news
            }
            Job::Try(credential) => {
                let answer = match &tls.dns {
                    Some(providers) => {
                        in_time(PROVIDER_WITHIN, providers.check(&credential.account)).await
                    }
                    None => Err(DnsError::Failed("Havn cannot reach it".to_owned())),
                };
                vec![News::Tried { credential, answer }]
            }
            Job::TakeAway { put, credential } => match &tls.dns {
                Some(providers) => take_away(providers.as_ref(), &credential, put).await,
                None => Vec::new(),
            },
        }
    }
}

/// Shows records to an authority, and remembers which.
struct Showing<'a> {
    providers: &'a dyn DnsProviders,
    resolver: &'a dyn Resolver,
    credential: &'a Credential,
    remember: &'a (dyn Fn(&Put) -> Result<(), String> + Send + Sync),
    shown: Mutex<Vec<Shown>>,
}

struct Shown {
    put: Put,
    /// Why the provider did not take it.
    failed: Option<DnsError>,
}

#[async_trait]
impl ShowRecord for Showing<'_> {
    async fn show(&self, record: TxtRecord) -> Result<(), String> {
        let account = &self.credential.account;
        let put = Put {
            owner: self.credential.owner.clone(),
            provider: account.provider.clone(),
            record,
        };
        (self.remember)(&put)?;
        // Noted first: whoever asked may give up at any moment.
        self.shown().push(Shown {
            put: put.clone(),
            failed: None,
        });
        if let Err(error) = self.providers.put(account, &put.record).await {
            let reason = format!(
                "{} did not take the DNS record: {}",
                put.provider,
                error.reason()
            );
            for shown in self.shown().iter_mut().filter(|shown| shown.put == put) {
                shown.failed = Some(error.clone());
            }
            return Err(reason);
        }
        self.resolver.appears(&put.record).await
    }
}

impl Showing<'_> {
    fn shown(&self) -> MutexGuard<'_, Vec<Shown>> {
        self.shown.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes away every record that was put, or may have been, whatever
    /// came of it.
    async fn clean_up(self) -> Vec<News> {
        let shown = std::mem::take(&mut *self.shown());
        let mut news = Vec::new();
        for Shown { put, failed } in shown {
            match failed {
                Some(error @ (DnsError::Rejected(_) | DnsError::NoZone(_))) => {
                    news.push(News::NotPut(put));
                    news.extend(doubt(self.providers, self.credential, &error).await);
                }
                Some(DnsError::Failed(_)) | None => {
                    news.extend(take_away(self.providers, self.credential, put).await);
                }
            }
        }
        news
    }
}

async fn take_away(providers: &dyn DnsProviders, credential: &Credential, put: Put) -> Vec<News> {
    let asked = providers.take_away(&credential.account, &put.record);
    match in_time(PROVIDER_WITHIN, asked).await {
        Ok(()) => vec![News::TookAway(put)],
        Err(error) => {
            let doubted = doubt(providers, credential, &error).await;
            let left = News::LeftBehind { put, error };
            std::iter::once(left).chain(doubted).collect()
        }
    }
}

/// A provider that rejected `credential` for one record is asked whether it
/// still takes it at all: it may only not be good for that record.
async fn doubt(
    providers: &dyn DnsProviders,
    credential: &Credential,
    error: &DnsError,
) -> Option<News> {
    if !matches!(error, DnsError::Rejected(_)) {
        return None;
    }
    match in_time(PROVIDER_WITHIN, providers.check(&credential.account)).await {
        Err(DnsError::Rejected(reason)) => Some(News::NotTaken {
            credential: credential.clone(),
            reason,
        }),
        _ => None,
    }
}

/// What a provider answers, or that it took longer than `limit`.
async fn in_time(
    limit: Duration,
    asked: impl Future<Output = Result<(), DnsError>>,
) -> Result<(), DnsError> {
    tokio::time::timeout(limit, asked)
        .await
        .unwrap_or_else(|_| Err(DnsError::Failed("it did not answer in time".to_owned())))
}

/// `host` points here when each of its addresses is this server's. One that
/// is not takes some visitors elsewhere, and Let's Encrypt as well: it goes
/// by the AAAA record where there is one.
async fn look(resolver: &dyn Resolver, host: &str, address: &str) -> Pointing {
    let ours = match address.parse::<IpAddr>() {
        Ok(ip) => vec![ip],
        Err(_) => resolver.resolve(address).await.unwrap_or_default(),
    };
    let is_ours =
        |ip: &IpAddr| ours.contains(ip) || matches!(ip, IpAddr::V6(ip) if resolver.is_own(*ip));
    let found = match resolver.resolve(host).await {
        Ok(found) if found.is_empty() => return Pointing::Elsewhere("no address".to_owned()),
        Ok(found) => found,
        Err(reason) => return Pointing::Elsewhere(format!("no address ({reason})")),
    };
    let others: Vec<String> = found
        .iter()
        .filter(|ip| !is_ours(ip))
        .map(|ip| match ip {
            IpAddr::V4(ip) => ip.to_string(),
            IpAddr::V6(ip) => format!("{ip} (AAAA record)"),
        })
        .collect();
    if others.is_empty() {
        Pointing::Here
    } else {
        Pointing::Elsewhere(others.join(", "))
    }
}

async fn issue(
    authority: &dyn Authority,
    host: String,
    account: Option<Account>,
    dns: Option<&dyn ShowRecord>,
    limit: Duration,
) -> Vec<News> {
    let mut news = Vec::new();
    let mut issued = match account {
        Some(account) => answer(limit, authority.issue(&account.0, &host, dns)).await,
        None => Err(IssueError::NoAccount),
    };
    // Also when the authority has forgotten the one Havn had.
    if issued == Err(IssueError::NoAccount) {
        issued = match answer(ANSWER_WITHIN.min(limit), authority.register()).await {
            Ok(opened) => {
                let issued = answer(limit, authority.issue(&opened, &host, dns)).await;
                news.push(News::Registered {
                    directory: authority.directory().to_owned(),
                    account: Account(opened),
                });
                issued
            }
            Err(error) => Err(error),
        };
    }
    news.push(match issued {
        Ok(issued) => News::Issued { host, issued },
        Err(error) => News::Failed { host, error },
    });
    news
}

/// What the authority answers, or that it took longer than `limit`.
async fn answer<T>(
    limit: Duration,
    asked: impl Future<Output = Result<T, IssueError>>,
) -> Result<T, IssueError> {
    tokio::time::timeout(limit, asked)
        .await
        .unwrap_or_else(|_| {
            Err(IssueError::Refused(
                "Let's Encrypt did not answer in time".to_owned(),
            ))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Opens an account, and then says nothing more.
    #[derive(Debug)]
    struct GoesSilent;

    #[async_trait]
    impl Authority for GoesSilent {
        fn directory(&self) -> &str {
            "https://acme.test/directory"
        }

        async fn register(&self) -> Result<String, IssueError> {
            Ok("account".to_owned())
        }

        async fn issue(
            &self,
            _account: &str,
            _host: &str,
            dns: Option<&dyn ShowRecord>,
        ) -> Result<Issued, IssueError> {
            if let Some(dns) = dns {
                let record = TxtRecord {
                    name: "_acme-challenge.example.com".to_owned(),
                    value: "digest".to_owned(),
                };
                dns.show(record).await.map_err(IssueError::Refused)?;
            }
            std::future::pending().await
        }
    }

    #[tokio::test]
    async fn an_authority_that_goes_silent_is_given_up_and_the_account_it_opened_kept() {
        let asked = issue(
            &GoesSilent,
            "shop.example.com".to_owned(),
            None,
            None,
            Duration::from_millis(50),
        );
        let news = tokio::time::timeout(Duration::from_secs(10), asked)
            .await
            .expect("it does not wait for ever");
        assert_eq!(
            news,
            [
                News::Registered {
                    directory: "https://acme.test/directory".to_owned(),
                    account: Account("account".to_owned()),
                },
                News::Failed {
                    host: "shop.example.com".to_owned(),
                    error: IssueError::Refused("Let's Encrypt did not answer in time".to_owned()),
                },
            ]
        );
    }

    /// Knows no account but the ones it opened itself.
    #[derive(Debug)]
    struct Forgot;

    #[async_trait]
    impl Authority for Forgot {
        fn directory(&self) -> &str {
            "https://acme.test/directory"
        }

        async fn register(&self) -> Result<String, IssueError> {
            Ok("new".to_owned())
        }

        async fn issue(
            &self,
            account: &str,
            _host: &str,
            _dns: Option<&dyn ShowRecord>,
        ) -> Result<Issued, IssueError> {
            if account != "new" {
                return Err(IssueError::NoAccount);
            }
            Ok(Issued {
                chain: "chain".to_owned(),
                key: "key".to_owned(),
            })
        }
    }

    #[tokio::test]
    async fn an_account_the_authority_forgot_is_replaced_by_a_new_one() {
        let old = Some(Account("old".to_owned()));
        let host = "shop.example.com".to_owned();
        let news = issue(&Forgot, host, old, None, Duration::from_secs(10)).await;
        let [
            News::Registered { account, .. },
            News::Issued { host, issued },
        ] = &news[..]
        else {
            panic!("{news:?}");
        };
        assert_eq!(account.0, "new");
        assert_eq!(host, "shop.example.com");
        assert_eq!(issued.chain, "chain");
    }

    /// Does as it is told, and notes what that was.
    #[derive(Debug, Default)]
    struct Notes {
        noted: Mutex<Vec<&'static str>>,
        /// What the provider says to a record, instead of putting it.
        refuses: Option<DnsError>,
    }

    impl Notes {
        fn add(&self, what: &'static str) {
            self.noted.lock().unwrap().push(what);
        }
    }

    #[async_trait]
    impl DnsProviders for Notes {
        async fn check(&self, _: &DnsAccount) -> Result<(), DnsError> {
            self.add("tried");
            Ok(())
        }

        async fn put(&self, _: &DnsAccount, _: &TxtRecord) -> Result<(), DnsError> {
            self.add("put");
            self.refuses.clone().map_or(Ok(()), Err)
        }

        async fn take_away(&self, _: &DnsAccount, _: &TxtRecord) -> Result<(), DnsError> {
            self.add("taken away");
            Ok(())
        }
    }

    #[async_trait]
    impl Resolver for Notes {
        async fn resolve(&self, _: &str) -> Result<Vec<IpAddr>, String> {
            Ok(Vec::new())
        }

        async fn appears(&self, _: &TxtRecord) -> Result<(), String> {
            self.add("seen");
            Ok(())
        }
    }

    /// What is done about the record of a wildcard, given what comes of
    /// writing it down and of putting it.
    async fn done_about_a_record(
        written_down: Result<(), String>,
        refuses: Option<DnsError>,
    ) -> (Vec<&'static str>, Vec<News>) {
        let notes = Notes {
            refuses,
            ..Notes::default()
        };
        let credential = Credential {
            owner: "shop".to_owned(),
            account: DnsAccount {
                provider: "deSEC".to_owned(),
                token: "token".to_owned(),
            },
        };
        let remember = |_: &Put| {
            notes.add("written down");
            written_down.clone()
        };
        let showing = Showing {
            providers: &notes,
            resolver: &notes,
            credential: &credential,
            remember: &remember,
            shown: Mutex::default(),
        };
        let host = "*.example.com".to_owned();
        let account = Some(Account("account".to_owned()));
        let limit = Duration::from_millis(50);
        issue(&GoesSilent, host, account, Some(&showing), limit).await;
        let news = showing.clean_up().await;
        let noted = notes.noted.lock().unwrap().clone();
        (noted, news)
    }

    #[tokio::test]
    async fn a_record_is_written_down_first_and_taken_away_also_when_the_authority_goes_silent() {
        let (done, news) = done_about_a_record(Ok(()), None).await;
        assert_eq!(done, ["written down", "put", "seen", "taken away"]);
        assert!(matches!(news[..], [News::TookAway(_)]), "{news:?}");

        let full = Err("the disk is full".to_owned());
        let (done, news) = done_about_a_record(full, None).await;
        assert_eq!(
            (done, news),
            (vec!["written down"], Vec::new()),
            "what could not be written down is not put"
        );
    }

    #[tokio::test]
    async fn a_record_that_may_stand_is_taken_away_and_one_that_was_refused_is_not() {
        let slow = DnsError::Failed("it did not answer in time".to_owned());
        let (done, news) = done_about_a_record(Ok(()), Some(slow)).await;
        assert_eq!(done, ["written down", "put", "taken away"]);
        assert!(matches!(news[..], [News::TookAway(_)]), "{news:?}");

        let elsewhere = DnsError::NoZone("it is in no zone".to_owned());
        let (done, news) = done_about_a_record(Ok(()), Some(elsewhere)).await;
        assert_eq!(done, ["written down", "put"]);
        assert!(matches!(news[..], [News::NotPut(_)]), "{news:?}");

        // Good for other things: it stays in use.
        let read_only = DnsError::Rejected("it may only read".to_owned());
        let (done, news) = done_about_a_record(Ok(()), Some(read_only)).await;
        assert_eq!(done, ["written down", "put", "tried"]);
        assert!(matches!(news[..], [News::NotPut(_)]), "{news:?}");
    }
}

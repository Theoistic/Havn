//! A wildcard from a real ACME authority: Pebble, Let's Encrypt's test
//! server, with the DNS server that comes with it as the provider. The
//! engine's own job, the proxy's ACME client and the lookup of the record
//! are all as on a server.
//!
//! Start both, tell Pebble to ask that DNS server
//! (`pebble -dnsserver 127.0.0.1:8053`), and let this system trust Pebble's
//! own certificate, on Linux with `SSL_CERT_FILE` naming its
//! `pebble.minica.pem`. Then:
//! `cargo test -p havn -- --ignored pebble`

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use havn_engine::tls::{
    Credential, DnsAccount, DnsError, DnsProviders, Job, News, Resolver, Tls, TxtRecord,
};
use havn_engine::{Clock as _, SystemClock};
use havn_proxy::certs::acme::{AcmeClient, Http01Challenges};

use super::*;
use crate::dns::lookup::{Server, Timing, appears_at};

const WILDCARD: &str = "*.wildcard.example.com";
const TIMING: Timing = Timing {
    limit: Duration::from_secs(5),
    pause: Duration::from_millis(200),
    settle: Duration::ZERO,
    answer: Duration::from_secs(2),
};

/// `pebble-challtestsrv`: records are put over HTTP at `control`, and
/// answered at `dns`.
#[derive(Debug)]
struct ChallTestSrv {
    control: String,
    dns: SocketAddr,
}

impl ChallTestSrv {
    async fn tell(&self, path: &str, body: serde_json::Value) -> Result<(), DnsError> {
        let request = reqwest::Client::new().post(format!("{}{path}", self.control));
        let answer = request.body(body.to_string()).send().await;
        answer
            .and_then(reqwest::Response::error_for_status)
            .map(|_| ())
            .map_err(|error| DnsError::Failed(error.to_string()))
    }
}

#[async_trait]
impl DnsProviders for ChallTestSrv {
    async fn check(&self, _: &DnsAccount) -> Result<(), DnsError> {
        Ok(())
    }

    async fn put(&self, _: &DnsAccount, record: &TxtRecord) -> Result<(), DnsError> {
        let host = format!("{}.", record.name);
        let body = serde_json::json!({ "host": host, "value": record.value });
        self.tell("/set-txt", body).await
    }

    async fn take_away(&self, _: &DnsAccount, record: &TxtRecord) -> Result<(), DnsError> {
        let host = format!("{}.", record.name);
        self.tell("/clear-txt", serde_json::json!({ "host": host }))
            .await
    }
}

#[async_trait]
impl Resolver for ChallTestSrv {
    async fn resolve(&self, name: &str) -> Result<Vec<IpAddr>, String> {
        Err(format!("nobody looks {name} up to prove a wildcard"))
    }

    /// It has no zones to find name servers of, so it is asked itself.
    async fn appears(&self, record: &TxtRecord) -> Result<(), String> {
        let (address, port) = (self.dns.ip(), self.dns.port());
        let server = Server::at("challtestsrv", &[address], port, TIMING.answer)?;
        appears_at(&[server], record, TIMING).await
    }
}

fn setting(name: &str, otherwise: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| otherwise.to_owned())
}

#[tokio::test]
#[ignore = "needs Pebble"]
async fn a_wildcard_is_ordered_from_pebble_and_its_record_taken_away() {
    let directory = setting("PEBBLE_DIRECTORY", "https://localhost:14000/dir");
    let dns = Arc::new(ChallTestSrv {
        control: setting("PEBBLE_CHALLTESTSRV", "http://localhost:8055"),
        dns: setting("PEBBLE_DNS", "127.0.0.1:8053").parse().unwrap(),
    });
    let tls = Tls {
        reader: None,
        authority: Some(Arc::new(Acme(AcmeClient::new(
            &directory,
            Arc::new(Http01Challenges::default()),
        )))),
        resolver: Some(Arc::clone(&dns) as Arc<dyn Resolver>),
        dns: Some(Arc::clone(&dns) as Arc<dyn DnsProviders>),
    };
    let order = |account| Job::Issue {
        host: WILDCARD.to_owned(),
        account,
        dns: Some(Credential {
            owner: "shop".to_owned(),
            account: DnsAccount {
                provider: "challtestsrv".to_owned(),
                token: String::new(),
            },
        }),
    };

    let news = order(None).perform(&tls, |_| Ok(())).await;
    let [
        News::Registered { account, .. },
        News::Issued { issued, .. },
        News::TookAway(put),
    ] = &news[..]
    else {
        panic!("{news:?}");
    };
    let read =
        |issued: &Issued| Reader.read(WILDCARD, &issued.chain, &issued.key, SystemClock.now());
    let facts = read(issued).expect("the proxy can serve it");
    assert!(facts.issuer.contains("Pebble"), "{facts:?}");
    assert_eq!(put.record.name, "_acme-challenge.wildcard.example.com");
    assert!(dns.appears(&put.record).await.is_err(), "it is gone");

    // Renewed with the account that was opened for the first. Pebble may
    // remember that the name was proven a moment ago, and want no record.
    let news = order(Some(account.clone())).perform(&tls, |_| Ok(())).await;
    let Some(News::Issued { issued, .. }) = news.first() else {
        panic!("{news:?}");
    };
    read(issued).expect("the proxy can serve it");
    assert!(dns.appears(&put.record).await.is_err(), "nothing stands");
}

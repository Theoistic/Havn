//! What the engine is given to look after certificates
//! (`havn_engine::tls`): the proxy's certificate reading and ACME client,
//! the system's resolver, and the clients of the DNS providers.

use std::net::{IpAddr, Ipv6Addr};
use std::sync::Arc;

use async_trait::async_trait;
use havn_engine::tls::{Authority, CertificateReader, Resolver, ShowRecord, Tls, TxtRecord};
use havn_proxy::Proxy;
use havn_proxy::certs::acme::AcmeClient;
use havn_types::Timestamp;
use havn_types::tls::{CertFacts, IssueError, Issued};
use tokio::net::TcpSocket;

use crate::cli::ProxyArgs;
use crate::dns::Providers;
use crate::dns::lookup::NameServers;

/// Everything real: certificates read as the proxy reads them, issued by
/// the ACME authority at `directory` with challenges answered by `proxy`
/// or by a record at a DNS provider. Without a proxy nothing would serve a
/// certificate, so nothing is asked.
pub fn tls(proxy: Option<&Proxy>, args: &ProxyArgs, directory: &str) -> anyhow::Result<Tls> {
    Ok(Tls {
        reader: Some(Arc::new(Reader)),
        authority: proxy.map(|proxy| {
            Arc::new(Acme(AcmeClient::new(directory, proxy.challenges()))) as Arc<dyn Authority>
        }),
        resolver: Some(Arc::new(SystemResolver {
            name_servers: NameServers::new(),
            proxy: [args.proxy_http.ip(), args.proxy_https.ip()],
        })),
        dns: Some(Arc::new(Providers::new()?)),
    })
}

#[derive(Debug)]
struct Reader;

impl CertificateReader for Reader {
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

#[derive(Debug)]
struct Acme(AcmeClient);

#[async_trait]
impl Authority for Acme {
    fn directory(&self) -> &str {
        self.0.directory()
    }

    async fn register(&self) -> Result<String, IssueError> {
        self.0.register().await
    }

    async fn issue(
        &self,
        account: &str,
        host: &str,
        dns: Option<&dyn ShowRecord>,
    ) -> Result<Issued, IssueError> {
        match dns {
            Some(dns) => {
                let show = |name, value| dns.show(TxtRecord { name, value });
                self.0.issue_over_dns(account, host, &show).await
            }
            None => self.0.issue(account, host).await,
        }
    }
}

/// Looks names up the way every other program on this server does, and a
/// record that was just put at the name servers themselves.
#[derive(Debug)]
struct SystemResolver {
    name_servers: NameServers,
    /// Where the proxy listens for http and for https.
    proxy: [IpAddr; 2],
}

#[async_trait]
impl Resolver for SystemResolver {
    async fn resolve(&self, name: &str) -> Result<Vec<IpAddr>, String> {
        let found = tokio::net::lookup_host((name, 80))
            .await
            .map_err(|error| format!("the name does not resolve: {error}"))?;
        let mut addresses: Vec<IpAddr> = found.map(|address| address.ip()).collect();
        addresses.sort();
        addresses.dedup();
        Ok(addresses)
    }

    fn is_own(&self, address: Ipv6Addr) -> bool {
        is_global(address)
            && self.proxy.iter().all(|at| listens(*at, address))
            && is_of_this_server(address)
    }

    async fn appears(&self, record: &TxtRecord) -> Result<(), String> {
        self.name_servers.appears(record).await
    }
}

/// Whether what listens at `at` is reached at `address`.
fn listens(at: IpAddr, address: Ipv6Addr) -> bool {
    at == address || at == Ipv6Addr::UNSPECIFIED
}

/// Whether this server has `address`: the system lets a socket have no other,
/// unless it was told to (`ip_nonlocal_bind` on Linux). A server can have many
/// addresses, and call others from another one than its DNS records name.
fn is_of_this_server(address: Ipv6Addr) -> bool {
    // It never listens, and is gone at once.
    let taken = TcpSocket::new_v6().and_then(|socket| socket.bind((address, 0).into()));
    taken.is_ok()
}

/// Whether `ip` is of the internet, and not of the local network alone:
/// all that was given out so far begins with 2 or 3.
fn is_global(ip: Ipv6Addr) -> bool {
    ip.segments()[0] & 0xe000 == 0x2000
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_address_of_the_internet_can_be_in_a_dns_record() {
        for ours in ["2001:db8::10", "2a01:4f8::1", "3fff::1"] {
            assert!(is_global(ours.parse().unwrap()), "{ours}");
        }
        for local in [
            "::1",
            "::",
            "fe80::1",
            "fd00::1",
            "ff02::1",
            "::ffff:203.0.113.10",
        ] {
            assert!(!is_global(local.parse().unwrap()), "{local}");
        }
    }

    #[tokio::test]
    async fn an_address_is_this_servers_when_the_system_has_it() {
        assert!(is_of_this_server(Ipv6Addr::LOCALHOST));
        // For documentation: nobody has it.
        assert!(!is_of_this_server("2001:db8::1".parse().unwrap()));
    }

    #[test]
    fn an_address_counts_only_where_the_proxy_listens() {
        let own: Ipv6Addr = "2001:db8::1".parse().unwrap();
        for (at, reached) in [
            ("::", true),
            ("2001:db8::1", true),
            ("2001:db8::2", false),
            ("0.0.0.0", false),
            ("203.0.113.10", false),
        ] {
            assert_eq!(listens(at.parse().unwrap(), own), reached, "{at}");
        }
    }
}

#[cfg(test)]
mod pebble;

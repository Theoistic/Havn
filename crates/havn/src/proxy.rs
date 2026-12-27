//! The reverse proxy in front of the apps: its listeners, and the routing
//! table and certificates it is fed from the engine whenever they change.

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};

use anyhow::Context as _;
use havn_engine::Engine;
use havn_proxy::{Proxy, ProxyConfig};
use tokio::net::{TcpListener, TcpSocket};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::cli::ProxyArgs;

/// How often the proxy's figures are handed to the engine.
const TRAFFIC_EVERY: std::time::Duration = std::time::Duration::from_secs(15);

/// The proxy's tasks, or nothing when it is off.
pub struct Running {
    tasks: Vec<JoinHandle<()>>,
}

impl Running {
    /// Waits for the proxy to finish once shutdown was asked for.
    pub async fn stopped(self) {
        for task in self.tasks {
            if let Err(error) = task.await {
                tracing::error!(%error, "a proxy task failed");
            }
        }
    }
}

/// The proxy, if `args` turn it on, before it listens: the engine is
/// given its ACME challenges to answer.
pub fn prepare(args: &ProxyArgs) -> Option<Proxy> {
    if !args.enabled {
        tracing::info!(
            "the reverse proxy is off (--proxy turns it on): apps are not reachable through Havn, deploys skip the traffic step, and no certificates are asked for"
        );
        return None;
    }
    Some(Proxy::new(ProxyConfig::default()))
}

/// Starts `proxy` listening, fed by `engine`. It runs until `shutdown`.
pub async fn start(
    proxy: Option<Proxy>,
    args: &ProxyArgs,
    engine: &Engine,
    shutdown: CancellationToken,
) -> anyhow::Result<Running> {
    let Some(proxy) = proxy else {
        return Ok(Running { tasks: Vec::new() });
    };
    let wanted = [args.proxy_http, args.proxy_https];
    let [http, https] = as_this_server_can(wanted, TcpSocket::new_v6().is_ok());
    let http = bind(http, "HTTP")?;
    let https = bind(https, "HTTPS")?;
    if args.dev_upstream.is_some() {
        tracing::warn!(upstream = ?args.dev_upstream, "development: every web container is taken to listen at this address");
    }

    let mut routes = engine.routes();
    let feeding = {
        let proxy = proxy.clone();
        let shutdown = shutdown.clone();
        tokio::spawn(async move {
            loop {
                let table = routes.borrow_and_update().clone();
                proxy.set_table(&table);
                tokio::select! {
                    () = shutdown.cancelled() => break,
                    changed = routes.changed() => if changed.is_err() { break },
                }
            }
        })
    };
    // Certificates are swapped in as they change, without a restart.
    let mut certificates = engine.certificates();
    let securing = {
        let proxy = proxy.clone();
        let shutdown = shutdown.clone();
        tokio::spawn(async move {
            loop {
                let served = certificates.borrow_and_update().clone();
                proxy.set_certificates(&served);
                tokio::select! {
                    () = shutdown.cancelled() => break,
                    changed = certificates.changed() => if changed.is_err() { break },
                }
            }
        })
    };
    // What the proxy measured reaches the engine's analytics.
    let metering = {
        let (proxy, engine, shutdown) = (proxy.clone(), engine.clone(), shutdown.clone());
        tokio::spawn(async move {
            let mut every = tokio::time::interval(TRAFFIC_EVERY);
            loop {
                tokio::select! {
                    () = shutdown.cancelled() => break,
                    _ = every.tick() => engine.record_traffic(proxy.traffic()),
                }
            }
        })
    };
    let serving_http = {
        let (proxy, shutdown) = (proxy.clone(), shutdown.clone());
        tokio::spawn(async move {
            if let Err(error) = proxy.serve_http(http, shutdown.cancelled_owned()).await {
                tracing::error!(%error, "the proxy stopped serving HTTP");
            }
        })
    };
    let serving_https = tokio::spawn(async move {
        if let Err(error) = proxy.serve_https(https, shutdown.cancelled_owned()).await {
            tracing::error!(%error, "the proxy stopped serving HTTPS");
        }
    });
    Ok(Running {
        tasks: vec![feeding, securing, metering, serving_http, serving_https],
    })
}

/// The addresses to listen on instead of `wanted`: on a server without IPv6
/// every address of it, `[::]`, is `0.0.0.0`.
fn as_this_server_can(wanted: [SocketAddr; 2], has_ipv6: bool) -> [SocketAddr; 2] {
    let is_every = |address: &SocketAddr| address.ip() == Ipv6Addr::UNSPECIFIED;
    if has_ipv6 || !wanted.iter().any(is_every) {
        return wanted;
    }
    tracing::info!("this server has no IPv6: the proxy answers over IPv4 only");
    wanted.map(|address| {
        if is_every(&address) {
            (Ipv4Addr::UNSPECIFIED, address.port()).into()
        } else {
            address
        }
    })
}

fn bind(address: SocketAddr, what: &str) -> anyhow::Result<TcpListener> {
    let listener = havn_proxy::listen(address)
        .with_context(|| format!("the proxy cannot listen for {what} on {address}"))?;
    tracing::info!("the proxy serves {what} on {address}");
    Ok(listener)
}

#[cfg(test)]
mod tests {
    use clap::Parser as _;

    use super::*;
    use crate::cli::{Cli, Command};

    #[test]
    fn the_proxy_answers_over_both_families_where_the_server_has_them() {
        let Command::Server(args) = Cli::parse_from(["havn", "server"]).command else {
            panic!("not the server's options");
        };
        let wanted = [args.proxy.proxy_http, args.proxy.proxy_https];
        let shown = |has_ipv6| as_this_server_can(wanted, has_ipv6).map(|at| at.to_string());
        assert_eq!(shown(true), ["[::]:80", "[::]:443"]);
        assert_eq!(shown(false), ["0.0.0.0:80", "0.0.0.0:443"]);

        // What was asked for by its address is not something else.
        let chosen = ["127.0.0.1:80", "[::1]:443"].map(|at| at.parse().expect("an address"));
        assert_eq!(as_this_server_can(chosen, false), chosen);
    }
}

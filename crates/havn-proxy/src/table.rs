//! The routing table as the proxy uses it: hosts looked up in a map, each
//! app with its balancer, and every upstream with a count of the requests
//! it is serving, kept across tables so that draining can be seen.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use havn_types::routing::RoutingTable;

/// What a host leads to.
#[derive(Clone)]
pub(crate) enum Target {
    App {
        app: Arc<App>,
        /// Plain HTTP visitors are sent to HTTPS.
        to_https: bool,
    },
    /// Visitors are sent on to `to`.
    Redirect { to: String },
}

/// One app, ready to take requests.
pub(crate) struct App {
    pub name: String,
    /// Nothing of it is served over plain HTTP.
    pub only_https: bool,
    pub maintenance: bool,
    balancer: Balancer,
}

impl App {
    /// The upstream the next request goes to, or `None` when nothing may
    /// take one.
    pub fn pick(&self) -> Option<InFlight> {
        self.balancer.pick().map(InFlight::enter)
    }
}

/// The routing table, compiled for lookups.
#[derive(Default)]
pub(crate) struct Table {
    exact: HashMap<String, Target>,
    /// By what follows `*.`.
    wildcard: HashMap<String, Target>,
}

impl Table {
    /// Compiles `table`, taking each upstream's counter from `upstreams`
    /// so that requests under way are still counted after the swap.
    pub fn build(table: &RoutingTable, upstreams: &Upstreams) -> Self {
        let mut compiled = Self::default();
        let mut routed = Vec::new();
        for routes in &table.apps {
            let mut weights: Vec<(Arc<Tracked>, i64)> = Vec::new();
            for upstream in &routes.upstreams {
                let tracked = upstreams.get(upstream.address);
                routed.push(Arc::clone(&tracked));
                // The same address twice is one upstream with both weights.
                match weights
                    .iter_mut()
                    .find(|(known, _)| known.address == upstream.address)
                {
                    Some((_, weight)) => *weight += i64::from(upstream.weight),
                    None => weights.push((tracked, i64::from(upstream.weight))),
                }
            }
            let app = Arc::new(App {
                name: routes.app.clone(),
                only_https: routes.only_https,
                maintenance: routes.maintenance,
                balancer: Balancer::new(weights),
            });
            for host in &routes.hosts {
                let target = Target::App {
                    app: Arc::clone(&app),
                    to_https: routes
                        .to_https
                        .iter()
                        .any(|listed| listed.eq_ignore_ascii_case(host)),
                };
                compiled.insert(host, target, &routes.app);
            }
            for redirect in &routes.redirects {
                compiled.insert(
                    &redirect.from,
                    Target::Redirect {
                        to: redirect.to.clone(),
                    },
                    &routes.app,
                );
            }
        }
        upstreams.mark_routed(&routed);
        compiled
    }

    fn insert(&mut self, host: &str, target: Target, app: &str) {
        let host = host.to_ascii_lowercase();
        let (map, key) = match host.strip_prefix("*.") {
            Some(rest) => (&mut self.wildcard, rest.to_owned()),
            None => (&mut self.exact, host),
        };
        if map.contains_key(&key) {
            // The engine never gives one host to two apps; if it ever
            // did, the first keeps it rather than flapping between them.
            tracing::warn!(host = %key, app, "a host is in the routing table twice; the first app keeps it");
            return;
        }
        map.insert(key, target);
    }

    /// What `host` (already normalised by [`normalize_host`]) leads to.
    pub fn lookup(&self, host: &str) -> Option<&Target> {
        if let Some(target) = self.exact.get(host) {
            return Some(target);
        }
        // A wildcard stands for exactly one label.
        let (_, rest) = host.split_once('.')?;
        self.wildcard.get(rest)
    }
}

/// The host name of a `Host` header or URI authority: without the port or
/// a trailing dot, in lower case. `None` if nothing is left.
pub(crate) fn normalize_host(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let host = if let Some(bracketed) = raw.strip_prefix('[') {
        // An IPv6 address: `[::1]:8080`.
        bracketed.split(']').next().unwrap_or_default()
    } else {
        raw.rsplit_once(':').map_or(raw, |(host, _port)| host)
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    (!host.is_empty()).then_some(host)
}

/// Smooth weighted round-robin (as in nginx): over any window of
/// `sum(weights)` picks each upstream is chosen exactly `weight` times, and
/// the picks are spread out rather than bunched.
struct Balancer {
    upstreams: Vec<(Arc<Tracked>, i64)>,
    total: i64,
    current: Mutex<Vec<i64>>,
}

impl Balancer {
    fn new(upstreams: Vec<(Arc<Tracked>, i64)>) -> Self {
        let total = upstreams.iter().map(|(_, weight)| weight).sum();
        let current = Mutex::new(vec![0; upstreams.len()]);
        Self {
            upstreams,
            total,
            current,
        }
    }

    fn pick(&self) -> Option<Arc<Tracked>> {
        if self.total == 0 {
            return None;
        }
        let mut current = self.current.lock().unwrap_or_else(PoisonError::into_inner);
        let mut best: Option<usize> = None;
        for (index, (_, weight)) in self.upstreams.iter().enumerate() {
            if *weight == 0 {
                continue;
            }
            current[index] += weight;
            if best.is_none_or(|best| current[index] > current[best]) {
                best = Some(index);
            }
        }
        let best = best?;
        current[best] -= self.total;
        Some(Arc::clone(&self.upstreams[best].0))
    }
}

/// One upstream address and what it is doing, across table swaps.
pub(crate) struct Tracked {
    pub address: SocketAddr,
    in_flight: AtomicUsize,
    /// Whether the current table names it.
    routed: AtomicBool,
}

/// A request under way to an upstream. Counted from when the upstream is
/// picked until the guard is dropped, which is when the response body (or
/// the upgraded connection) has ended.
pub(crate) struct InFlight(Arc<Tracked>);

impl InFlight {
    fn enter(tracked: Arc<Tracked>) -> Self {
        tracked.in_flight.fetch_add(1, Ordering::SeqCst);
        Self(tracked)
    }

    pub fn address(&self) -> SocketAddr {
        self.0.address
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        self.0.in_flight.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Every upstream the proxy knows: those in the table, and those that
/// left it with requests still under way.
#[derive(Default)]
pub(crate) struct Upstreams {
    known: Mutex<HashMap<SocketAddr, Arc<Tracked>>>,
}

impl Upstreams {
    fn known(&self) -> std::sync::MutexGuard<'_, HashMap<SocketAddr, Arc<Tracked>>> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn get(&self, address: SocketAddr) -> Arc<Tracked> {
        let mut known = self.known();
        Arc::clone(known.entry(address).or_insert_with(|| {
            Arc::new(Tracked {
                address,
                in_flight: AtomicUsize::new(0),
                routed: AtomicBool::new(false),
            })
        }))
    }

    /// Marks `routed` as the upstreams of the current table, and forgets
    /// those that left it and have nothing under way.
    fn mark_routed(&self, routed: &[Arc<Tracked>]) {
        let mut known = self.known();
        for tracked in known.values() {
            let in_table = routed.iter().any(|r| r.address == tracked.address);
            tracked.routed.store(in_table, Ordering::SeqCst);
        }
        known.retain(|_, tracked| {
            tracked.routed.load(Ordering::SeqCst) || tracked.in_flight.load(Ordering::SeqCst) > 0
        });
    }

    /// Upstreams no longer in the table that still have requests under
    /// way, with how many.
    pub fn draining(&self) -> Vec<(SocketAddr, usize)> {
        let mut known = self.known();
        known.retain(|_, tracked| {
            tracked.routed.load(Ordering::SeqCst) || tracked.in_flight.load(Ordering::SeqCst) > 0
        });
        let mut draining: Vec<(SocketAddr, usize)> = known
            .values()
            .filter(|tracked| !tracked.routed.load(Ordering::SeqCst))
            .map(|tracked| (tracked.address, tracked.in_flight.load(Ordering::SeqCst)))
            .collect();
        draining.sort();
        draining
    }

    /// Requests under way to `address`.
    #[cfg(test)]
    pub fn in_flight(&self, address: SocketAddr) -> usize {
        self.known()
            .get(&address)
            .map_or(0, |tracked| tracked.in_flight.load(Ordering::SeqCst))
    }
}

#[cfg(test)]
mod tests {
    use havn_types::routing::{AppRoutes, Redirect, Upstream};

    use super::*;

    fn addr(port: u16) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], port))
    }

    fn app(name: &str, hosts: &[&str], upstreams: &[(u16, u32)]) -> AppRoutes {
        AppRoutes {
            hosts: hosts.iter().map(|host| (*host).to_owned()).collect(),
            upstreams: upstreams
                .iter()
                .map(|&(port, weight)| Upstream {
                    address: addr(port),
                    weight,
                })
                .collect(),
            ..AppRoutes::new(name)
        }
    }

    fn table(apps: Vec<AppRoutes>) -> (Table, Upstreams) {
        let upstreams = Upstreams::default();
        let table = Table::build(&RoutingTable { apps }, &upstreams);
        (table, upstreams)
    }

    fn app_of<'a>(table: &'a Table, host: &str) -> &'a App {
        match table.lookup(host) {
            Some(Target::App { app, .. }) => app,
            _ => panic!("{host} does not lead to an app"),
        }
    }

    fn picks(app: &App, count: usize) -> Vec<u16> {
        (0..count)
            .map(|_| app.pick().expect("an upstream").address().port())
            .collect()
    }

    #[test]
    fn hosts_are_normalised() {
        assert_eq!(
            normalize_host("Shop.Example.COM"),
            Some("shop.example.com".into())
        );
        assert_eq!(
            normalize_host("shop.example.com:8080"),
            Some("shop.example.com".into())
        );
        assert_eq!(
            normalize_host("shop.example.com."),
            Some("shop.example.com".into())
        );
        assert_eq!(normalize_host("[::1]:8080"), Some("::1".into()));
        assert_eq!(normalize_host(""), None);
        assert_eq!(normalize_host(":80"), None);
    }

    #[test]
    fn exact_hosts_win_over_wildcards_which_cover_one_label() {
        let (table, _) = table(vec![
            app("wild", &["*.example.com"], &[(1, 1)]),
            app("shop", &["shop.example.com"], &[(2, 1)]),
        ]);
        assert_eq!(app_of(&table, "shop.example.com").name, "shop");
        assert_eq!(app_of(&table, "blog.example.com").name, "wild");
        assert!(table.lookup("a.b.example.com").is_none());
        assert!(table.lookup("example.com").is_none());
        assert!(table.lookup("other.org").is_none());
    }

    #[test]
    fn a_host_given_twice_stays_with_the_first_app() {
        let (table, _) = table(vec![
            app("one", &["x.example.com"], &[]),
            app("two", &["x.example.com"], &[]),
        ]);
        assert_eq!(app_of(&table, "x.example.com").name, "one");
    }

    #[test]
    fn redirects_are_targets_of_their_own() {
        let mut shop = app("shop", &["shop.example.com"], &[(1, 1)]);
        shop.redirects.push(Redirect {
            from: "www.shop.example.com".into(),
            to: "shop.example.com".into(),
        });
        let (table, _) = table(vec![shop]);
        assert!(matches!(
            table.lookup("www.shop.example.com"),
            Some(Target::Redirect { to }) if to == "shop.example.com"
        ));
    }

    #[test]
    fn a_name_without_https_is_not_sent_there_by_its_wildcard() {
        let mut shop = app("shop", &["*.example.com", "shop.example.com"], &[(1, 1)]);
        shop.to_https.push("*.example.com".into());
        let (table, _) = table(vec![shop]);
        let to_https =
            |host: &str| matches!(table.lookup(host), Some(Target::App { to_https: true, .. }));
        assert!(to_https("blog.example.com"));
        assert!(!to_https("shop.example.com"));
    }

    #[test]
    fn equal_weights_take_turns() {
        let (table, _) = table(vec![app("shop", &["s"], &[(1, 1), (2, 1), (3, 1)])]);
        assert_eq!(picks(app_of(&table, "s"), 6), [1, 2, 3, 1, 2, 3]);
    }

    #[test]
    fn weights_split_requests_exactly_and_evenly() {
        // A deploy a quarter of the way: old release 75, new release 25.
        let (table, _) = table(vec![app("shop", &["s"], &[(1, 75), (2, 25)])]);
        let all = picks(app_of(&table, "s"), 400);
        assert_eq!(all.iter().filter(|port| **port == 2).count(), 100);
        // Spread out: never more than three old ones in a row.
        let longest = all
            .split(|port| *port == 2)
            .map(<[u16]>::len)
            .max()
            .unwrap_or(0);
        assert!(longest <= 3, "{longest} old picks in a row");
    }

    #[test]
    fn zero_weight_takes_nothing_and_all_zero_means_nothing_healthy() {
        let (table, _) = table(vec![
            app("shop", &["s"], &[(1, 0), (2, 5)]),
            app("idle", &["i"], &[(3, 0)]),
            app("empty", &["e"], &[]),
        ]);
        assert!(picks(app_of(&table, "s"), 10).iter().all(|port| *port == 2));
        assert!(app_of(&table, "i").pick().is_none());
        assert!(app_of(&table, "e").pick().is_none());
    }

    #[test]
    fn the_same_address_twice_adds_its_weights() {
        let (table, _) = table(vec![app("shop", &["s"], &[(1, 1), (1, 1), (2, 2)])]);
        let all = picks(app_of(&table, "s"), 4);
        assert_eq!(all.iter().filter(|port| **port == 1).count(), 2);
    }

    #[test]
    fn requests_are_counted_until_their_guard_is_dropped() {
        let (table, upstreams) = table(vec![app("shop", &["s"], &[(1, 1)])]);
        let first = app_of(&table, "s").pick().expect("an upstream");
        let second = app_of(&table, "s").pick().expect("an upstream");
        assert_eq!(upstreams.in_flight(addr(1)), 2);
        drop(first);
        assert_eq!(upstreams.in_flight(addr(1)), 1);
        drop(second);
        assert_eq!(upstreams.in_flight(addr(1)), 0);
    }

    #[test]
    fn an_upstream_that_leaves_the_table_drains() {
        let upstreams = Upstreams::default();
        let before = Table::build(
            &RoutingTable {
                apps: vec![app("shop", &["s"], &[(1, 1), (2, 1)])],
            },
            &upstreams,
        );
        // Two requests under way to the old container.
        let old: Vec<InFlight> = (0..4)
            .filter_map(|_| app_of(&before, "s").pick())
            .filter(|request| request.address() == addr(1))
            .collect();
        assert_eq!(old.len(), 2);

        let after = Table::build(
            &RoutingTable {
                apps: vec![app("shop", &["s"], &[(2, 1)])],
            },
            &upstreams,
        );
        // No new requests go to it...
        assert!(picks(app_of(&after, "s"), 10).iter().all(|port| *port == 2));
        // ...and the two under way are still counted.
        assert_eq!(upstreams.draining(), [(addr(1), 2)]);
        drop(old);
        assert!(upstreams.draining().is_empty());
    }

    #[test]
    fn an_upstream_that_comes_back_is_not_draining() {
        let upstreams = Upstreams::default();
        let one = RoutingTable {
            apps: vec![app("shop", &["s"], &[(1, 1)])],
        };
        let built = Table::build(&one, &upstreams);
        let request = app_of(&built, "s").pick();
        Table::build(&RoutingTable::default(), &upstreams);
        assert_eq!(upstreams.draining(), [(addr(1), 1)]);
        Table::build(&one, &upstreams);
        assert!(upstreams.draining().is_empty());
        assert_eq!(upstreams.in_flight(addr(1)), 1);
        drop(request);
    }
}

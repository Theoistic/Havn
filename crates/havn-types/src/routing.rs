//! What the engine tells the reverse proxy, and what it reads back.
//!
//! The engine decides; the proxy carries out. The engine builds a
//! [`RoutingTable`] from its state (which hosts belong to which app, which
//! containers of it may take requests and in what proportion, whether it is
//! in maintenance) and hands the whole table over whenever it changes. The
//! proxy swaps it in at once and never works anything out for itself. In
//! the other direction the proxy counts what it served, per app and minute
//! ([`TrafficMinute`]), for the engine's analytics.
//!
//! Both are plain data, here so that neither side depends on the other.
//! "App" is only a label to the proxy: it names the pages it shows and the
//! figures it keeps, nothing more.

use std::net::SocketAddr;

use serde::{Deserialize, Serialize};

use crate::Timestamp;

/// Everything the proxy serves. A host belongs to at most one app.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutingTable {
    pub apps: Vec<AppRoutes>,
}

/// How the requests for one app are served.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppRoutes {
    /// The app's name: a label for pages and figures.
    pub app: String,
    /// The host names it answers, in lower case: its default address and
    /// its domains. A wildcard (`*.example.com`) stands for one label. A
    /// host that redirects is not among them, only in `redirects`.
    pub hosts: Vec<String>,
    /// Hosts whose visitors are sent on to another host of the app.
    pub redirects: Vec<Redirect>,
    /// Hosts whose plain HTTP visitors are sent on to HTTPS, which the
    /// proxy does only while it has a valid certificate for the host.
    pub to_https: Vec<String>,
    /// Nothing is served over plain HTTP: its visitors are sent on to
    /// HTTPS, or told that there is no certificate yet. For Havn's own
    /// addresses, whose sessions must not travel in clear.
    pub only_https: bool,
    /// Every request gets the maintenance page; the containers are left alone.
    pub maintenance: bool,
    /// Where requests go. A weight of zero takes no new requests; an
    /// empty list means nothing healthy is there.
    pub upstreams: Vec<Upstream>,
}

impl AppRoutes {
    /// An app with no hosts, no redirects and nothing to send requests to.
    pub fn new(app: impl Into<String>) -> Self {
        Self {
            app: app.into(),
            hosts: Vec::new(),
            redirects: Vec::new(),
            to_https: Vec::new(),
            only_https: false,
            maintenance: false,
            upstreams: Vec::new(),
        }
    }
}

/// Visitors of `from` are sent on to `to`, keeping the path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Redirect {
    pub from: String,
    pub to: String,
}

/// One container that takes requests.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Upstream {
    pub address: SocketAddr,
    /// Its share of the app's requests, relative to the other upstreams.
    pub weight: u32,
}

/// What the proxy served for one app in one minute.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrafficMinute {
    pub app: String,
    /// When the minute began.
    pub minute: Timestamp,
    /// Requests answered, the proxy's own error pages included and the
    /// maintenance page left out.
    pub requests: u64,
    /// Requests answered with a status of 500 or more.
    pub errors: u64,
    /// Time until the response began, in milliseconds. Each figure is the
    /// upper bound of a bucket, at most a tenth above the true value.
    pub p50_ms: u32,
    pub p95_ms: u32,
    pub p99_ms: u32,
}

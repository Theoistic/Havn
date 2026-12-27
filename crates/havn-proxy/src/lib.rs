//! The reverse proxy that puts apps on the network.
//!
//! It listens for HTTP (and HTTPS, for the hosts it has certificates for),
//! finds the app that owns the request's host name, and passes the request
//! to one of that app's containers. What belongs to whom, and which
//! containers may take requests in what proportion, it is told: the engine
//! builds a [`RoutingTable`] from its state and hands it over whole with
//! [`Proxy::set_table`], which swaps it in atomically. The proxy knows
//! nothing of apps, releases or deploys; "app" is a label on its pages and
//! figures.
//!
//! What it does on its own:
//!
//! - **Balancing**: smooth weighted round-robin over an app's upstreams, so
//!   a deploy moves traffic by changing weights (90/10, 50/50, 0/100).
//! - **Draining**: an upstream that leaves the table gets no new requests;
//!   those under way run to the end. [`Proxy::draining`] says how many are
//!   left, so the caller can wait before it stops the container.
//! - **Pages**: the maintenance page for an app in maintenance, and a clear
//!   502, 503, 504 or 404 page when nothing can answer.
//! - **WebSockets and streaming**: upgrades are passed through as raw
//!   byte streams; bodies are streamed both ways, never buffered.
//! - **Forwarding headers**: `X-Forwarded-For`, `-Proto`, `-Host` and
//!   `X-Real-IP` are set by the proxy, and whatever the client sent as one
//!   of these, as `Forwarded` or as any other `X-Forwarded-` header is
//!   dropped, since the proxy is the edge and an app must be able to trust
//!   them.
//! - **Figures**: requests, errors and response-time percentiles per app
//!   per minute, for the last hour ([`Proxy::traffic`]).
//! - **Certificates**: HTTPS by SNI for the hosts the engine hands
//!   certificates for ([`Proxy::set_certificates`]), swapped in at run
//!   time; plain HTTP visitors sent to HTTPS only where the table asks and
//!   a valid certificate is served; HTTP-01 answers and the ACME client
//!   for Let's Encrypt; the checks an uploaded certificate goes through
//!   ([`certs::read`]).
//!
//! # Why hyper directly
//!
//! The proxy is about four hundred lines over `hyper` 1 and `hyper-util`,
//! which the workspace already builds (axum and reqwest sit on them), with
//! `tokio-rustls` for TLS. The alternatives were Pingora, which brings its
//! own runtime, configuration model and a large dependency tree, and the
//! smaller hyper-based proxy crates, which are thin, sparsely maintained
//! wrappers that would still leave weights, draining, the pages and the
//! figures to be written here. Owning those four hundred lines keeps every
//! behaviour that matters to a deploy (weights, draining, what a failure
//! looks like) in plain sight and under test.
//!
//! TLS uses rustls with its default provider, `aws-lc-rs`, named explicitly
//! rather than left to feature unification. It offers post-quantum key
//! exchange, which rustls no longer supports with `ring`.
//!
//! Rules for this crate (checked by `tools/arch-check`): it reaches neither
//! the engine nor a container runtime nor a UI framework. Its only Havn
//! dependency is `havn-types`, where the table it is given is defined.

pub mod certs;
mod forward;
mod meter;
mod pages;
mod sending;
mod server;
mod table;

pub use havn_types::routing::{AppRoutes, Redirect, RoutingTable, TrafficMinute, Upstream};
pub use server::{Draining, Proxy, ProxyConfig, Timeouts, keep_queue_short, listen};

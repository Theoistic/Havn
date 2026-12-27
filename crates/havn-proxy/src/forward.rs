//! One request, from the client to a container and back.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Instant, SystemTime};

use bytes::Bytes;
use havn_types::Timestamp;
use http::header::{
    CONNECTION, CONTENT_TYPE, COOKIE, HOST, HeaderMap, HeaderName, HeaderValue, LOCATION,
    PROXY_AUTHENTICATE, PROXY_AUTHORIZATION, TE, TRAILER, TRANSFER_ENCODING, UPGRADE,
};
use http::{Request, Response, StatusCode, Uri, Version};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::upgrade::OnUpgrade;
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;

use crate::certs::acme::CHALLENGE_PATH;
use crate::pages::Page;
use crate::sending::answer_to;
use crate::server::Shared;
use crate::table::{InFlight, Target, normalize_host};

/// Every response body: streamed from the container, or one of the proxy's
/// own pages.
pub(crate) type Body = BoxBody<Bytes, hyper::Error>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Scheme {
    Http,
    Https,
}

impl Scheme {
    fn as_str(self) -> &'static str {
        match self {
            Scheme::Http => "http",
            Scheme::Https => "https",
        }
    }
}

static X_FORWARDED_FOR: HeaderName = HeaderName::from_static("x-forwarded-for");
static X_FORWARDED_PROTO: HeaderName = HeaderName::from_static("x-forwarded-proto");
static X_FORWARDED_HOST: HeaderName = HeaderName::from_static("x-forwarded-host");
static X_REAL_IP: HeaderName = HeaderName::from_static("x-real-ip");
static KEEP_ALIVE: HeaderName = HeaderName::from_static("keep-alive");
static PROXY_CONNECTION: HeaderName = HeaderName::from_static("proxy-connection");

/// Answers `request`, which came from `peer` over `scheme`.
pub(crate) async fn handle(
    shared: Arc<Shared>,
    request: Request<Incoming>,
    peer: SocketAddr,
    scheme: Scheme,
) -> Response<Body> {
    let Some(host) = host_of(&request) else {
        return Page::NoHost.response("");
    };
    // ACME proves a name over plain HTTP before any app may own it.
    if let Some(token) = request.uri().path().strip_prefix(CHALLENGE_PATH) {
        return challenge(&shared, token);
    }
    let target = shared.table().lookup(&host).cloned();
    // Never into a broken HTTPS: only to a host that has a certificate.
    let (app, to_https) = match target {
        None => return Page::UnknownHost.response(""),
        Some(Target::Redirect { to }) => {
            let scheme = if shared.serves_tls(&to) {
                Scheme::Https
            } else {
                Scheme::Http
            };
            return redirect(scheme, &to, request.uri());
        }
        Some(Target::App { app, to_https }) => (app, to_https),
    };
    if scheme == Scheme::Http && (to_https || app.only_https) {
        if shared.serves_tls(&host) {
            return redirect(Scheme::Https, &host, request.uri());
        }
        if app.only_https {
            return Page::NoCertificate.response(&app.name);
        }
    }
    if app.maintenance {
        // Not counted: the app is not serving, on purpose.
        return Page::Maintenance.response(&app.name);
    }
    let started = Instant::now();
    let response = match app.pick() {
        None => Page::NothingHealthy.response(&app.name),
        Some(flight) => {
            let forwarding = Forwarding {
                host: &host,
                peer,
                scheme,
                app: &app.name,
            };
            forward(&shared, request, flight, &forwarding).await
        }
    };
    shared.meter.record(
        &app.name,
        Timestamp::from_system_time(SystemTime::now()),
        response.status().as_u16(),
        started.elapsed(),
    );
    response
}

/// The request's host name: the URI's authority (HTTP/2) or the `Host`
/// header (HTTP/1.1).
fn host_of(request: &Request<Incoming>) -> Option<String> {
    let raw = match request.uri().authority() {
        Some(authority) => authority.as_str(),
        None => request.headers().get(HOST)?.to_str().ok()?,
    };
    normalize_host(raw)
}

fn challenge(shared: &Shared, token: &str) -> Response<Body> {
    match shared.challenges.answer(token) {
        Some(proof) => {
            let mut response = Response::new(full(proof));
            response.headers_mut().insert(
                CONTENT_TYPE,
                HeaderValue::from_static("application/octet-stream"),
            );
            response
        }
        None => {
            let mut response = Response::new(full("No such challenge.\n".to_owned()));
            *response.status_mut() = StatusCode::NOT_FOUND;
            response
        }
    }
}

fn redirect(scheme: Scheme, host: &str, uri: &Uri) -> Response<Body> {
    let path = uri.path_and_query().map_or("/", |path| path.as_str());
    let location = format!("{}://{host}{path}", scheme.as_str());
    let mut response = Response::new(full(String::new()));
    // 308 keeps the method and body, so a POST is not turned into a GET.
    *response.status_mut() = StatusCode::PERMANENT_REDIRECT;
    match HeaderValue::from_str(&location) {
        Ok(location) => {
            response.headers_mut().insert(LOCATION, location);
            response
        }
        Err(_) => Page::NoHost.response(""),
    }
}

fn full(text: String) -> Body {
    Full::new(Bytes::from(text))
        .map_err(|never| match never {})
        .boxed()
}

/// What the container is told about the original request.
struct Forwarding<'a> {
    host: &'a str,
    peer: SocketAddr,
    scheme: Scheme,
    app: &'a str,
}

async fn forward(
    shared: &Shared,
    mut request: Request<Incoming>,
    flight: InFlight,
    forwarding: &Forwarding<'_>,
) -> Response<Body> {
    let upgrade = request.headers().get(UPGRADE).cloned().filter(|_| {
        // An upgrade is only asked for with `Connection: upgrade`.
        connection_names(request.headers()).any(|name| name == "upgrade")
    });
    let on_client = upgrade.is_some().then(|| hyper::upgrade::on(&mut request));
    let request = match to_upstream(request, flight.address(), forwarding, upgrade.as_ref()) {
        Ok(request) => request,
        Err(error) => {
            tracing::warn!(%error, "a request could not be passed on");
            return Page::BadGateway.response(forwarding.app);
        }
    };
    if let (Some(on_client), Some(upgrade)) = (on_client, upgrade) {
        return tunnel(shared, request, on_client, upgrade, flight, forwarding.app).await;
    }
    let limit = shared.config.timeouts.response;
    match answer_to(request, limit, |request| shared.client.request(request)).await {
        None => Page::Timeout.response(forwarding.app),
        Some(Err(error)) => {
            tracing::debug!(app = forwarding.app, upstream = %flight.address(), %error, "an upstream failed");
            Page::BadGateway.response(forwarding.app)
        }
        Some(Ok(response)) => from_upstream(response, flight),
    }
}

/// The container's response as the client gets it: its own HTTP version
/// (the container's may be older), no hop-by-hop headers, and the body
/// counted until it ends.
fn from_upstream(response: Response<Incoming>, flight: InFlight) -> Response<Body> {
    let (mut parts, body) = response.into_parts();
    parts.version = Version::default();
    strip_hop_by_hop(&mut parts.headers);
    Response::from_parts(parts, counted(body, flight))
}

/// The body, holding `flight` until it has been passed on to the end, so
/// that a draining container is counted busy while it still streams.
fn counted(body: Incoming, flight: InFlight) -> Body {
    body.map_frame(move |frame| {
        let _held = &flight;
        frame
    })
    .boxed()
}

/// The request as the container gets it: aimed at `address`, without the
/// client's hop-by-hop headers, with the forwarding headers set.
fn to_upstream(
    request: Request<Incoming>,
    address: SocketAddr,
    forwarding: &Forwarding<'_>,
    upgrade: Option<&HeaderValue>,
) -> Result<Request<Incoming>, http::Error> {
    let (mut parts, body) = request.into_parts();
    let path = parts
        .uri
        .path_and_query()
        .map_or("/", |path| path.as_str())
        .to_owned();
    let original_host = match parts.headers.get(HOST) {
        Some(host) => host.clone(),
        None => HeaderValue::from_str(forwarding.host)?,
    };
    parts.uri = Uri::builder()
        .scheme("http")
        .authority(address.to_string())
        .path_and_query(path)
        .build()?;
    // Containers are spoken to in HTTP/1.1, whatever the client used.
    parts.version = Version::HTTP_11;
    let headers = &mut parts.headers;
    strip_hop_by_hop(headers);
    join_cookies(headers);
    if let Some(upgrade) = upgrade {
        headers.insert(CONNECTION, HeaderValue::from_static("upgrade"));
        headers.insert(UPGRADE, upgrade.clone());
    }
    headers.insert(HOST, original_host);
    // The proxy is the edge: what a client says about earlier hops cannot
    // be trusted, so it is replaced, never appended to.
    let claimed: Vec<HeaderName> = headers
        .keys()
        .filter(|name| tells_of_hops(name))
        .cloned()
        .collect();
    for name in claimed {
        headers.remove(name);
    }
    let peer = HeaderValue::from_str(&forwarding.peer.ip().to_string())?;
    headers.insert(X_FORWARDED_FOR.clone(), peer.clone());
    headers.insert(X_REAL_IP.clone(), peer);
    headers.insert(
        X_FORWARDED_PROTO.clone(),
        HeaderValue::from_static(forwarding.scheme.as_str()),
    );
    headers.insert(
        X_FORWARDED_HOST.clone(),
        HeaderValue::from_str(forwarding.host)?,
    );
    Ok(Request::from_parts(parts, body))
}

/// Whether header `name` tells of earlier hops. Many an app reads
/// `X_Real_IP` as `X-Real-IP`, so the two are taken for the same.
fn tells_of_hops(name: &HeaderName) -> bool {
    let name = name.as_str().replace('_', "-");
    name == "forwarded" || name == "x-real-ip" || name.starts_with("x-forwarded-")
}

/// The names listed in `Connection`, in lower case.
fn connection_names(headers: &HeaderMap) -> impl Iterator<Item = String> + '_ {
    headers
        .get_all(CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(|name| name.trim().to_ascii_lowercase())
        .filter(|name| !name.is_empty())
}

/// Removes the headers that describe one connection, not the message
/// (RFC 9110, section 7.6.1), and any that `Connection` names.
fn strip_hop_by_hop(headers: &mut HeaderMap) {
    let named: Vec<String> = connection_names(headers).collect();
    for name in named {
        headers.remove(name.as_str());
    }
    for name in [
        &CONNECTION,
        &KEEP_ALIVE,
        &PROXY_CONNECTION,
        &PROXY_AUTHENTICATE,
        &PROXY_AUTHORIZATION,
        &TE,
        &TRAILER,
        &TRANSFER_ENCODING,
        &UPGRADE,
    ] {
        headers.remove(name);
    }
}

/// Puts the cookies in one header. HTTP/2 clients may send each in a header
/// of its own, which HTTP/1.1 does not allow (RFC 9113, section 8.2.3): some
/// servers read two such headers as one broken cookie.
fn join_cookies(headers: &mut HeaderMap) {
    let cookies: Vec<&[u8]> = headers
        .get_all(COOKIE)
        .iter()
        .map(HeaderValue::as_bytes)
        .collect();
    if cookies.len() > 1
        && let Ok(joined) = HeaderValue::from_bytes(&cookies.join(&b"; "[..]))
    {
        headers.insert(COOKIE, joined);
    }
}

/// An upgrade (a WebSocket, usually): sent on its own connection, and if
/// the container agrees, the two connections are joined byte for byte
/// until either side closes.
async fn tunnel(
    shared: &Shared,
    mut request: Request<Incoming>,
    on_client: OnUpgrade,
    upgrade: HeaderValue,
    flight: InFlight,
    app: &str,
) -> Response<Body> {
    let timeouts = &shared.config.timeouts;
    let address = flight.address();
    let stream = match tokio::time::timeout(timeouts.connect, TcpStream::connect(address)).await {
        Ok(Ok(stream)) => stream,
        Ok(Err(error)) => {
            tracing::debug!(app, upstream = %address, %error, "an upstream refused an upgrade");
            return Page::BadGateway.response(app);
        }
        Err(_) => return Page::BadGateway.response(app),
    };
    let (mut sender, connection) =
        match hyper::client::conn::http1::handshake(TokioIo::new(stream)).await {
            Ok(handshake) => handshake,
            Err(error) => {
                tracing::debug!(app, upstream = %address, %error, "an upgrade handshake failed");
                return Page::BadGateway.response(app);
            }
        };
    tokio::spawn(async move {
        if let Err(error) = connection.with_upgrades().await {
            tracing::debug!(%error, "an upgraded upstream connection ended with an error");
        }
    });
    // This connection sends the address as it is given. The shared client
    // makes a path of it, which is all that many servers understand.
    if let Some(path) = request.uri().path_and_query().cloned() {
        *request.uri_mut() = path.into();
    }
    let answer = answer_to(request, timeouts.response, |request| {
        sender.send_request(request)
    });
    let mut response = match answer.await {
        Some(Ok(response)) => response,
        Some(Err(_)) => return Page::BadGateway.response(app),
        None => return Page::Timeout.response(app),
    };
    if response.status() != StatusCode::SWITCHING_PROTOCOLS {
        return from_upstream(response, flight);
    }
    let on_upstream = hyper::upgrade::on(&mut response);
    tokio::spawn(async move {
        // Counted busy for as long as the tunnel is open.
        let _flight = flight;
        match tokio::try_join!(on_client, on_upstream) {
            Ok((client, upstream)) => {
                let mut client = TokioIo::new(client);
                let mut upstream = TokioIo::new(upstream);
                if let Err(error) = tokio::io::copy_bidirectional(&mut client, &mut upstream).await
                {
                    tracing::debug!(%error, "a tunnel ended with an error");
                }
            }
            Err(error) => tracing::debug!(%error, "an upgrade did not complete"),
        }
    });
    let (mut parts, body) = response.into_parts();
    strip_hop_by_hop(&mut parts.headers);
    parts
        .headers
        .insert(CONNECTION, HeaderValue::from_static("upgrade"));
    let agreed = parts.headers.get(UPGRADE).cloned().unwrap_or(upgrade);
    parts.headers.insert(UPGRADE, agreed);
    Response::from_parts(parts, body.boxed())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hop_by_hop_headers_and_those_connection_names_go() {
        let mut headers = HeaderMap::new();
        headers.insert(CONNECTION, HeaderValue::from_static("keep-alive, X-Secret"));
        headers.insert("x-secret", HeaderValue::from_static("1"));
        headers.insert("keep-alive", HeaderValue::from_static("timeout=5"));
        headers.insert(TRANSFER_ENCODING, HeaderValue::from_static("chunked"));
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("text/plain"));
        strip_hop_by_hop(&mut headers);
        let left: Vec<&str> = headers.keys().map(HeaderName::as_str).collect();
        assert_eq!(left, ["content-type"]);
    }

    #[test]
    fn redirects_keep_the_path_and_query() {
        let uri: Uri = "/cart?item=3".parse().expect("a uri");
        let response = redirect(Scheme::Https, "shop.example.com", &uri);
        assert_eq!(response.status(), StatusCode::PERMANENT_REDIRECT);
        assert_eq!(
            response.headers()[LOCATION],
            "https://shop.example.com/cart?item=3"
        );
    }
}

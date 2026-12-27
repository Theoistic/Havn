//! The proxy on a local port, in front of local upstream servers.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use bytes::Bytes;
use havn_proxy::{AppRoutes, Draining, Proxy, ProxyConfig, Redirect, RoutingTable, Upstream};
use havn_types::tls::Certificate;
use http::header::{COOKIE, HOST, LOCATION};
use http::{Request, Response, StatusCode};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Empty, Full};
use hyper::body::{Body, Frame, Incoming};
use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

type UpstreamBody = BoxBody<Bytes, Infallible>;

// ---- upstream servers ----

/// A body fed from a channel, a chunk at a time.
struct Chunks(mpsc::Receiver<Bytes>);

impl Body for Chunks {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        self.0
            .poll_recv(cx)
            .map(|chunk| chunk.map(|chunk| Ok(Frame::data(chunk))))
    }
}

fn text(body: impl Into<String>) -> Response<UpstreamBody> {
    Response::new(Full::new(Bytes::from(body.into())).boxed())
}

/// What an upstream named `name` answers on each path.
async fn respond(name: &'static str, mut request: Request<Incoming>) -> Response<UpstreamBody> {
    let header = |key: &str| {
        request
            .headers()
            .get(key)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("-")
            .to_owned()
    };
    match request.uri().path() {
        "/slow" => {
            tokio::time::sleep(Duration::from_millis(800)).await;
            text(format!("{name} slow"))
        }
        "/stream" => {
            let (sender, receiver) = mpsc::channel(4);
            tokio::spawn(async move {
                let _ = sender.send(Bytes::from_static(b"first ")).await;
                tokio::time::sleep(Duration::from_millis(400)).await;
                let _ = sender.send(Bytes::from_static(b"second")).await;
            });
            Response::new(Chunks(receiver).boxed())
        }
        "/upload" => {
            let read = request.into_body().collect().await;
            text(format!("{} bytes", read.expect("all").to_bytes().len()))
        }
        "/cookies" => {
            let lines = request.headers().get_all(COOKIE).iter();
            let lines: Vec<_> = lines
                .map(|line| String::from_utf8_lossy(line.as_bytes()))
                .collect();
            text(lines.join(" | "))
        }
        "/fail" => {
            let mut response = text("broken");
            *response.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
            response
        }
        "/upgrade" => {
            let target = request.uri().to_string();
            let on_upgrade = hyper::upgrade::on(&mut request);
            tokio::spawn(async move {
                let Ok(upgraded) = on_upgrade.await else {
                    return;
                };
                let mut io = TokioIo::new(upgraded);
                let mut buffer = [0; 64];
                while let Ok(read) = io.read(&mut buffer).await {
                    if read == 0 || io.write_all(&buffer[..read]).await.is_err() {
                        break;
                    }
                }
            });
            Response::builder()
                .status(StatusCode::SWITCHING_PROTOCOLS)
                .header("connection", "upgrade")
                .header("upgrade", "echo")
                .header("x-target", target)
                .body(Empty::new().boxed())
                .expect("a response")
        }
        path => text(format!(
            "{name} host={} for={} real-ip={} {} proto={} fwd-host={} fwd-prefix={} path={path}",
            header("host"),
            header("x-forwarded-for"),
            header("x-real-ip"),
            header("x_real_ip"),
            header("x-forwarded-proto"),
            header("x-forwarded-host"),
            header("x-forwarded-prefix"),
        )),
    }
}

async fn upstream(name: &'static str) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let address = listener.local_addr().expect("an address");
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let service = service_fn(move |request| async move {
                    Ok::<_, Infallible>(respond(name, request).await)
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .with_upgrades()
                    .await;
            });
        }
    });
    address
}

/// An address nothing listens on.
async fn nothing_there() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    listener.local_addr().expect("an address")
}

// ---- the proxy ----

fn app(name: &str, hosts: &[&str], upstreams: &[(SocketAddr, u32)]) -> AppRoutes {
    AppRoutes {
        hosts: hosts.iter().map(|host| (*host).to_owned()).collect(),
        upstreams: upstreams
            .iter()
            .map(|&(address, weight)| Upstream { address, weight })
            .collect(),
        ..AppRoutes::new(name)
    }
}

async fn start(config: ProxyConfig) -> (Proxy, SocketAddr) {
    let proxy = Proxy::new(config);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let address = listener.local_addr().expect("an address");
    let serving = proxy.clone();
    tokio::spawn(async move { serving.serve_http(listener, std::future::pending()).await });
    (proxy, address)
}

async fn proxy_with(table: RoutingTable) -> (Proxy, SocketAddr) {
    let (proxy, address) = start(ProxyConfig::default()).await;
    proxy.set_table(&table);
    (proxy, address)
}

struct Answer {
    status: StatusCode,
    location: Option<String>,
    body: String,
}

async fn send<S>(io: S, host: &str, path: &str, headers: &[(&str, &str)]) -> Answer
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(io))
        .await
        .expect("a handshake");
    tokio::spawn(connection);
    let mut request = Request::get(path).header(HOST, host);
    for (key, value) in headers {
        request = request.header(*key, *value);
    }
    let response = sender
        .send_request(request.body(Empty::<Bytes>::new()).expect("a request"))
        .await
        .expect("a response");
    let status = response.status();
    let location = response
        .headers()
        .get(LOCATION)
        .map(|value| value.to_str().expect("text").to_owned());
    let body = response
        .into_body()
        .collect()
        .await
        .expect("a body")
        .to_bytes();
    Answer {
        status,
        location,
        body: String::from_utf8_lossy(&body).into_owned(),
    }
}

async fn get(proxy: SocketAddr, host: &str, path: &str) -> Answer {
    let stream = TcpStream::connect(proxy).await.expect("connected");
    send(stream, host, path, &[]).await
}

fn first_word(answer: &Answer) -> &str {
    answer.body.split(' ').next().unwrap_or_default()
}

// ---- routing ----

#[tokio::test]
async fn requests_go_to_the_app_that_owns_the_host_in_turn() {
    let (a, b, blog) = (
        upstream("a").await,
        upstream("b").await,
        upstream("blog").await,
    );
    let (_proxy, address) = proxy_with(RoutingTable {
        apps: vec![
            app(
                "shop",
                &["shop.apps.test", "shop.example.com"],
                &[(a, 1), (b, 1)],
            ),
            app("blog", &["*.blog.test"], &[(blog, 1)]),
        ],
    })
    .await;

    let mut seen = Vec::new();
    for _ in 0..4 {
        seen.push(first_word(&get(address, "shop.apps.test", "/").await).to_owned());
    }
    assert_eq!(seen, ["a", "b", "a", "b"]);
    assert_eq!(
        first_word(&get(address, "SHOP.example.com:80", "/").await),
        "a"
    );
    assert_eq!(
        first_word(&get(address, "news.blog.test", "/").await),
        "blog"
    );

    let unknown = get(address, "nobody.test", "/").await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
    assert!(unknown.body.contains("No app is served at this address"));
}

#[tokio::test]
async fn weights_share_out_the_requests() {
    let (old, new) = (upstream("old").await, upstream("new").await);
    let (_proxy, address) = proxy_with(RoutingTable {
        apps: vec![app("shop", &["shop.apps.test"], &[(old, 3), (new, 1)])],
    })
    .await;
    let mut new_count = 0;
    for _ in 0..8 {
        if first_word(&get(address, "shop.apps.test", "/").await) == "new" {
            new_count += 1;
        }
    }
    assert_eq!(new_count, 2);
}

#[tokio::test]
async fn the_container_learns_where_the_request_came_from_and_cannot_be_lied_to() {
    let a = upstream("a").await;
    let (_proxy, address) = proxy_with(RoutingTable {
        apps: vec![app("shop", &["shop.apps.test"], &[(a, 1)])],
    })
    .await;
    let stream = TcpStream::connect(address).await.expect("connected");
    let answer = send(
        stream,
        "shop.apps.test",
        "/cart?item=3",
        &[
            ("x-forwarded-for", "6.6.6.6"),
            ("x-forwarded-proto", "https"),
            ("x-forwarded-prefix", "/admin"),
            ("x-real-ip", "6.6.6.6"),
            ("x_real_ip", "6.6.6.6"),
        ],
    )
    .await;
    assert_eq!(
        answer.body,
        "a host=shop.apps.test for=127.0.0.1 real-ip=127.0.0.1 - proto=http \
         fwd-host=shop.apps.test fwd-prefix=- path=/cart"
    );
}

#[tokio::test]
async fn a_listener_for_both_families_knows_an_ipv4_visitor_by_the_plain_address() {
    let a = upstream("a").await;
    let proxy = Proxy::new(ProxyConfig::default());
    proxy.set_table(&RoutingTable {
        apps: vec![app("shop", &["shop.apps.test"], &[(a, 1)])],
    });
    // 127.0.0.1 as an IPv6 socket has it. One for IPv6 alone refuses it.
    let local = "[::ffff:127.0.0.1]:0".parse().expect("an address");
    let listener = havn_proxy::listen(local).expect("IPv4 on an IPv6 socket");
    let port = listener.local_addr().expect("an address").port();
    tokio::spawn(async move { proxy.serve_http(listener, std::future::pending()).await });

    let answer = get(([127, 0, 0, 1], port).into(), "shop.apps.test", "/").await;
    assert!(
        answer.body.contains(" for=127.0.0.1 real-ip=127.0.0.1 "),
        "{}",
        answer.body
    );
}

#[tokio::test]
async fn cookies_an_http2_client_sends_apart_reach_the_container_as_one_header() {
    let a = upstream("a").await;
    let (_proxy, address) = proxy_with(RoutingTable {
        apps: vec![app("shop", &["shop.apps.test"], &[(a, 1)])],
    })
    .await;
    let stream = TcpStream::connect(address).await.expect("connected");
    let (mut sender, connection) =
        hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(stream))
            .await
            .expect("a handshake");
    tokio::spawn(connection);
    let request = Request::get("http://shop.apps.test/cookies")
        .header(COOKIE, "csrftoken=x")
        .header(COOKIE, "sessionid=y")
        .body(Empty::<Bytes>::new())
        .expect("a request");
    let response = sender.send_request(request).await.expect("a response");
    let body = response.into_body().collect().await.expect("a body");
    assert_eq!(body.to_bytes(), "csrftoken=x; sessionid=y");
}

#[tokio::test]
async fn redirects_keep_the_path() {
    let a = upstream("a").await;
    let mut shop = app("shop", &["shop.example.com"], &[(a, 1)]);
    shop.redirects.push(Redirect {
        from: "www.shop.example.com".to_owned(),
        to: "shop.example.com".to_owned(),
    });
    let (_proxy, address) = proxy_with(RoutingTable { apps: vec![shop] }).await;
    let answer = get(address, "www.shop.example.com", "/cart?item=3").await;
    assert_eq!(answer.status, StatusCode::PERMANENT_REDIRECT);
    assert_eq!(
        answer.location.as_deref(),
        Some("http://shop.example.com/cart?item=3")
    );
}

// ---- when the app cannot answer ----

#[tokio::test]
async fn maintenance_and_nothing_healthy_have_pages_of_their_own() {
    let a = upstream("a").await;
    let mut resting = app("resting", &["resting.apps.test"], &[(a, 1)]);
    resting.maintenance = true;
    let (_proxy, address) = proxy_with(RoutingTable {
        apps: vec![resting, app("empty", &["empty.apps.test"], &[])],
    })
    .await;

    let maintenance = get(address, "resting.apps.test", "/").await;
    assert_eq!(maintenance.status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(maintenance.body.contains("Down for maintenance"));
    assert!(maintenance.body.contains("resting is being worked on"));

    let empty = get(address, "empty.apps.test", "/").await;
    assert_eq!(empty.status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(empty.body.contains("empty has no running container"));
}

#[tokio::test]
async fn an_unreachable_container_is_a_502() {
    let dead = nothing_there().await;
    let (_proxy, address) = proxy_with(RoutingTable {
        apps: vec![app("dead", &["dead.apps.test"], &[(dead, 1)])],
    })
    .await;
    let unreachable = get(address, "dead.apps.test", "/").await;
    assert_eq!(unreachable.status, StatusCode::BAD_GATEWAY);
    assert!(unreachable.body.contains("dead could not be reached"));
}

#[tokio::test]
async fn a_container_that_does_not_begin_its_answer_in_time_is_a_504() {
    let slow = upstream("slow").await;
    let mut config = ProxyConfig::default();
    config.timeouts.response = Duration::from_millis(200);
    let (proxy, address) = start(config).await;
    proxy.set_table(&RoutingTable {
        apps: vec![app("slow", &["slow.apps.test"], &[(slow, 1)])],
    });
    let late = get(address, "slow.apps.test", "/slow").await;
    assert_eq!(late.status, StatusCode::GATEWAY_TIMEOUT);
    assert!(late.body.contains("slow did not begin to answer in time"));
}

/// Sends to `path` of the app "slow", which has a second to begin its
/// answer, an upload whose pieces come through `chunks`.
async fn upload(path: &str, chunks: mpsc::Receiver<Bytes>) -> Response<Incoming> {
    let slow = upstream("slow").await;
    let mut config = ProxyConfig::default();
    config.timeouts.response = Duration::from_secs(1);
    let (proxy, address) = start(config).await;
    proxy.set_table(&RoutingTable {
        apps: vec![app("slow", &["slow.apps.test"], &[(slow, 1)])],
    });
    let stream = TcpStream::connect(address).await.expect("connected");
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .expect("a handshake");
    tokio::spawn(connection);
    let request = Request::post(path)
        .header(HOST, "slow.apps.test")
        .body(Chunks(chunks))
        .expect("a request");
    sender.send_request(request).await.expect("a response")
}

#[tokio::test]
async fn an_upload_may_take_longer_than_the_answer_as_long_as_it_goes_on() {
    let (sender, chunks) = mpsc::channel(1);
    tokio::spawn(async move {
        for _ in 0..15 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let _ = sender.send(Bytes::from_static(b"piece")).await;
        }
    });
    let answer = upload("/upload", chunks).await;
    assert_eq!(answer.status(), StatusCode::OK);
    let body = answer.into_body().collect().await.expect("a body");
    assert_eq!(body.to_bytes(), "75 bytes");
}

#[tokio::test]
async fn an_upload_that_stalls_is_a_504_and_an_early_answer_does_not_wait_for_it() {
    // The sender is kept, so neither upload ever ends.
    let (sender, chunks) = mpsc::channel(1);
    sender.try_send(Bytes::from_static(b"piece")).expect("room");
    let answer = upload("/upload", chunks).await;
    assert_eq!(answer.status(), StatusCode::GATEWAY_TIMEOUT);

    let (_sender, chunks) = mpsc::channel(1);
    let answer = upload("/", chunks).await;
    assert_eq!(answer.status(), StatusCode::OK);
}

// ---- deploys ----

#[tokio::test]
async fn a_container_taken_out_finishes_what_it_started_and_gets_nothing_new() {
    let (old, new) = (upstream("old").await, upstream("new").await);
    let (proxy, address) = proxy_with(RoutingTable {
        apps: vec![app("shop", &["shop.apps.test"], &[(old, 1)])],
    })
    .await;
    // A slow request is under way on the old container...
    let under_way = tokio::spawn(async move { get(address, "shop.apps.test", "/slow").await });
    tokio::time::sleep(Duration::from_millis(150)).await;

    // ...when the deploy moves everything to the new one.
    proxy.set_table(&RoutingTable {
        apps: vec![app("shop", &["shop.apps.test"], &[(new, 1)])],
    });
    assert_eq!(
        proxy.draining(),
        [Draining {
            address: old,
            in_flight: 1
        }]
    );
    for _ in 0..3 {
        assert_eq!(
            first_word(&get(address, "shop.apps.test", "/").await),
            "new"
        );
    }
    let finished = under_way.await.expect("the request ran");
    assert_eq!(finished.status, StatusCode::OK);
    assert_eq!(finished.body, "old slow");
    assert!(proxy.draining().is_empty());
}

// ---- streams ----

#[tokio::test]
async fn responses_stream_through_as_they_are_written() {
    let a = upstream("a").await;
    let (_proxy, address) = proxy_with(RoutingTable {
        apps: vec![app("shop", &["shop.apps.test"], &[(a, 1)])],
    })
    .await;
    let stream = TcpStream::connect(address).await.expect("connected");
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .expect("a handshake");
    tokio::spawn(connection);
    let request = Request::get("/stream")
        .header(HOST, "shop.apps.test")
        .body(Empty::<Bytes>::new())
        .expect("a request");
    let started = Instant::now();
    let mut body = sender
        .send_request(request)
        .await
        .expect("a response")
        .into_body();
    let first = body
        .frame()
        .await
        .expect("a frame")
        .expect("data")
        .into_data()
        .expect("bytes");
    assert_eq!(first, "first ");
    assert!(
        started.elapsed() < Duration::from_millis(300),
        "the first chunk waited for the second"
    );
    let rest = body.collect().await.expect("the rest").to_bytes();
    assert_eq!(rest, "second");
}

#[tokio::test]
async fn upgrades_become_a_two_way_byte_stream() {
    let a = upstream("a").await;
    let (proxy, address) = proxy_with(RoutingTable {
        apps: vec![app("shop", &["shop.apps.test"], &[(a, 1)])],
    })
    .await;
    let mut stream = TcpStream::connect(address).await.expect("connected");
    stream
        .write_all(
            b"GET /upgrade?room=1 HTTP/1.1\r\nHost: shop.apps.test\r\nConnection: Upgrade\r\nUpgrade: echo\r\n\r\n",
        )
        .await
        .expect("sent");
    let mut head = Vec::new();
    let mut byte = [0; 1];
    while !head.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).await.expect("the head");
        head.push(byte[0]);
    }
    let head = String::from_utf8_lossy(&head).to_lowercase();
    assert!(head.starts_with("http/1.1 101"), "{head}");
    assert!(head.contains("upgrade: echo"), "{head}");
    assert!(head.contains("x-target: /upgrade?room=1\r"), "{head}");

    for message in [&b"hello"[..], b"again"] {
        stream.write_all(message).await.expect("sent");
        let mut echoed = vec![0; message.len()];
        stream.read_exact(&mut echoed).await.expect("echoed");
        assert_eq!(echoed, message);
    }
    // The open tunnel counts as a request under way.
    proxy.set_table(&RoutingTable::default());
    assert_eq!(proxy.draining().len(), 1);
    drop(stream);
}

// ---- figures ----

#[tokio::test]
async fn requests_and_errors_are_counted_per_app() {
    let (a, dead) = (upstream("a").await, nothing_there().await);
    let (proxy, address) = proxy_with(RoutingTable {
        apps: vec![
            app("shop", &["shop.apps.test"], &[(a, 1)]),
            app("dead", &["dead.apps.test"], &[(dead, 1)]),
        ],
    })
    .await;
    get(address, "shop.apps.test", "/").await;
    get(address, "shop.apps.test", "/").await;
    get(address, "shop.apps.test", "/fail").await;
    get(address, "dead.apps.test", "/").await;
    let figures: Vec<(String, u64, u64)> = proxy
        .traffic()
        .into_iter()
        .map(|minute| (minute.app, minute.requests, minute.errors))
        .collect();
    assert_eq!(
        figures,
        [("dead".to_owned(), 1, 1), ("shop".to_owned(), 3, 1)]
    );
}

// ---- certificates ----

#[tokio::test]
async fn acme_challenges_are_answered_on_any_host() {
    let (proxy, address) = proxy_with(RoutingTable::default()).await;
    proxy.challenges().publish("abc", "abc.thumbprint");
    let answer = get(
        address,
        "new.example.com",
        "/.well-known/acme-challenge/abc",
    )
    .await;
    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(answer.body, "abc.thumbprint");
    let unknown = get(
        address,
        "new.example.com",
        "/.well-known/acme-challenge/xyz",
    )
    .await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
}

/// A certificate for `host` that no one but the test trusts, and the
/// certificate itself for the client to trust.
fn self_signed(host: &str) -> (Certificate, rcgen::Certificate) {
    let key = rcgen::KeyPair::generate().expect("a key");
    let mut params = rcgen::CertificateParams::new(vec![host.to_owned()]).expect("parameters");
    params.not_before = rcgen::date_time_ymd(2020, 1, 1);
    params.not_after = rcgen::date_time_ymd(2090, 1, 1);
    let certificate = params.self_signed(&key).expect("a certificate");
    let served = Certificate {
        host: host.to_owned(),
        chain: certificate.pem(),
        key: key.serialize_pem(),
    };
    (served, certificate)
}

/// A TLS client that trusts `certificate` and nothing else.
fn trusting(certificate: &rcgen::Certificate) -> tokio_rustls::TlsConnector {
    let mut roots = rustls::RootCertStore::empty();
    roots.add(certificate.der().clone()).expect("a root");
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .expect("versions")
    .with_root_certificates(roots)
    .with_no_client_auth();
    tokio_rustls::TlsConnector::from(Arc::new(config))
}

/// A proxy serving shop.example.com (whose plain HTTP visitors are to be
/// sent to HTTPS) and blog.example.com (whose are not), with what it serves
/// over HTTP and over HTTPS.
async fn shop_and_blog() -> (Proxy, SocketAddr, SocketAddr) {
    let a = upstream("a").await;
    let (proxy, http) = start(ProxyConfig::default()).await;
    proxy.set_table(&RoutingTable {
        apps: vec![
            AppRoutes {
                to_https: vec!["shop.example.com".to_owned()],
                ..app("shop", &["shop.example.com"], &[(a, 1)])
            },
            app("blog", &["blog.example.com"], &[(a, 1)]),
        ],
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let https = listener.local_addr().expect("an address");
    let serving = proxy.clone();
    tokio::spawn(async move { serving.serve_https(listener, std::future::pending()).await });
    (proxy, http, https)
}

#[tokio::test]
async fn https_is_served_by_sni_and_plain_http_is_sent_there() {
    let (proxy, http, https) = shop_and_blog().await;

    // Without a certificate nothing is sent to a broken HTTPS.
    let plain = get(http, "shop.example.com", "/cart").await;
    assert_eq!(plain.status, StatusCode::OK, "{}", plain.body);

    let (served, certificate) = self_signed("shop.example.com");
    proxy.set_certificates(&[served]);

    // Plain HTTP for a host with a certificate is sent to HTTPS.
    let plain = get(http, "shop.example.com", "/cart").await;
    assert_eq!(plain.status, StatusCode::PERMANENT_REDIRECT);
    assert_eq!(
        plain.location.as_deref(),
        Some("https://shop.example.com/cart")
    );

    // A client that trusts the certificate gets through.
    let connector = trusting(&certificate);
    let stream = TcpStream::connect(https).await.expect("connected");
    let name = rustls_pki_types::ServerName::try_from("shop.example.com").expect("a name");
    let tls = connector.connect(name, stream).await.expect("a handshake");
    let answer = send(tls, "shop.example.com", "/", &[]).await;
    assert_eq!(answer.status, StatusCode::OK);
    assert!(answer.body.contains("proto=https"), "{}", answer.body);

    // A name without a certificate fails its handshake.
    let stream = TcpStream::connect(https).await.expect("connected");
    let other = rustls_pki_types::ServerName::try_from("blog.example.com").expect("a name");
    assert!(connector.connect(other, stream).await.is_err());

    // Taken away, the host has no HTTPS and plain HTTP serves again.
    proxy.set_certificates(&[]);
    let plain = get(http, "shop.example.com", "/cart").await;
    assert_eq!(plain.status, StatusCode::OK);
}

#[tokio::test]
async fn havn_itself_is_never_served_over_plain_http() {
    let a = upstream("a").await;
    let (proxy, http) = start(ProxyConfig::default()).await;
    proxy.set_table(&RoutingTable {
        apps: vec![AppRoutes {
            only_https: true,
            ..app("Havn", &["havn.example.com"], &[(a, 1)])
        }],
    });
    let early = get(http, "havn.example.com", "/setup").await;
    assert_eq!(early.status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(
        early.body.contains("still getting its certificate"),
        "{}",
        early.body
    );

    let (served, _) = self_signed("havn.example.com");
    proxy.set_certificates(&[served]);
    let ready = get(http, "havn.example.com", "/setup").await;
    assert_eq!(
        ready.location.as_deref(),
        Some("https://havn.example.com/setup")
    );
}

#[tokio::test]
async fn a_redirect_goes_to_https_only_where_its_target_has_a_certificate() {
    let (proxy, _, https) = shop_and_blog().await;
    let mut shop = app("shop", &["shop.apps.test"], &[]);
    shop.redirects.push(Redirect {
        from: "www.example.com".to_owned(),
        to: "shop.apps.test".to_owned(),
    });
    proxy.set_table(&RoutingTable { apps: vec![shop] });
    let (www, certificate) = self_signed("www.example.com");
    let connector = trusting(&certificate);
    let visit = async || {
        let stream = TcpStream::connect(https).await.expect("connected");
        let name = rustls_pki_types::ServerName::try_from("www.example.com").expect("a name");
        let tls = connector.connect(name, stream).await.expect("a handshake");
        send(tls, "www.example.com", "/cart", &[]).await.location
    };

    proxy.set_certificates(std::slice::from_ref(&www));
    assert_eq!(visit().await.as_deref(), Some("http://shop.apps.test/cart"));

    let (target, _) = self_signed("shop.apps.test");
    proxy.set_certificates(&[www, target]);
    assert_eq!(
        visit().await.as_deref(),
        Some("https://shop.apps.test/cart")
    );
}

#[tokio::test]
async fn plain_http_stays_where_the_host_does_not_ask_for_https() {
    let (proxy, http, _) = shop_and_blog().await;
    let (served, _) = self_signed("blog.example.com");
    proxy.set_certificates(&[served]);
    let plain = get(http, "blog.example.com", "/").await;
    assert_eq!(plain.status, StatusCode::OK, "{}", plain.body);
}

#[tokio::test]
async fn the_challenge_is_answered_over_http_while_an_order_waits_and_never_redirected() {
    let (proxy, http, _) = shop_and_blog().await;
    let (served, _) = self_signed("shop.example.com");
    proxy.set_certificates(&[served]);

    // A stand-in for the authority's order: the answer is published while
    // the order waits for the authority to look, and withdrawn after.
    let challenges = proxy.challenges();
    let (looked, look) = tokio::sync::oneshot::channel::<()>();
    let order = tokio::spawn(async move {
        challenges.publish("tok-1", "tok-1.thumbprint");
        let _ = look.await;
        challenges.withdraw("tok-1");
    });

    let path = "/.well-known/acme-challenge/tok-1";
    let answer = get(http, "shop.example.com", path).await;
    assert_eq!(answer.status, StatusCode::OK, "not sent to HTTPS");
    assert_eq!(answer.body, "tok-1.thumbprint");
    let _ = looked.send(());
    order.await.expect("the order ends");
    assert_eq!(
        get(http, "shop.example.com", path).await.status,
        StatusCode::NOT_FOUND
    );
}

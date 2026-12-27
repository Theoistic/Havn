//! A DNS provider for the tests: an HTTP server in this process that
//! answers as told, and what every provider's client must do with one that
//! is not well.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use havn_engine::tls::{DnsError, TxtRecord};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpSocket, TcpStream};

use super::Provider;
use super::http::Http;

/// One request as it came in.
#[derive(Clone, Debug, Default)]
pub struct Asked {
    pub method: String,
    pub path: String,
    pub query: String,
    /// Lower case names.
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl Asked {
    pub fn header(&self, name: &str) -> &str {
        let mut headers = self.headers.iter();
        headers
            .find(|(known, _)| known == name)
            .map_or("", |(_, value)| value.as_str())
    }
}

/// A server and what it was asked, in order.
pub struct Fake {
    pub base: String,
    pub asked: Arc<Mutex<Vec<Asked>>>,
}

impl Fake {
    /// The method, path and query of each request.
    pub fn lines(&self) -> Vec<String> {
        let asked = self.asked.lock().unwrap();
        asked
            .iter()
            .map(|asked| match asked.query.as_str() {
                "" => format!("{} {}", asked.method, asked.path),
                query => format!("{} {}?{query}", asked.method, asked.path),
            })
            .collect()
    }

    pub fn last(&self) -> Asked {
        self.asked.lock().unwrap().last().cloned().unwrap()
    }
}

/// Starts a server that answers each request with a status and a body.
pub async fn fake(answer: impl Fn(&Asked) -> (u16, String) + Send + Sync + 'static) -> Fake {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let asked = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&asked);
    let answer = Arc::new(answer);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let (seen, answer) = (Arc::clone(&seen), Arc::clone(&answer));
            tokio::spawn(async move {
                let Some(request) = read(&mut stream).await else {
                    return;
                };
                let (status, body) = answer(&request);
                seen.lock().unwrap().push(request);
                let head = format!(
                    "HTTP/1.1 {status} Said\r\ncontent-length: {}\r\nlocation: /elsewhere\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all((head + &body).as_bytes()).await;
            });
        }
    });
    Fake { base, asked }
}

async fn read(stream: &mut TcpStream) -> Option<Asked> {
    let mut bytes = Vec::new();
    let end = loop {
        let mut part = [0; 4_096];
        match stream.read(&mut part).await {
            Ok(length) if length > 0 => bytes.extend_from_slice(&part[..length]),
            _ => return None,
        }
        if let Some(end) = bytes.windows(4).position(|four| four == b"\r\n\r\n") {
            break end;
        }
    };
    let head = String::from_utf8(bytes[..end].to_vec()).unwrap();
    let mut lines = head.lines();
    let mut first = lines.next()?.split(' ');
    let method = first.next()?.to_owned();
    let (path, query) = first
        .next()
        .map(|target| target.split_once('?').unwrap_or((target, "")))?;
    let mut asked = Asked {
        method,
        path: path.to_owned(),
        query: query.to_owned(),
        headers: lines
            .filter_map(|line| line.split_once(": "))
            .map(|(name, value)| (name.to_lowercase(), value.to_owned()))
            .collect(),
        body: String::new(),
    };
    let length: usize = asked.header("content-length").parse().unwrap_or(0);
    let mut body = bytes[end + 4..].to_vec();
    while body.len() < length {
        let mut part = [0; 4_096];
        match stream.read(&mut part).await {
            Ok(read) if read > 0 => body.extend_from_slice(&part[..read]),
            _ => return None,
        }
    }
    asked.body = String::from_utf8(body).unwrap();
    Some(asked)
}

pub fn record(value: &str) -> TxtRecord {
    TxtRecord {
        name: "_acme-challenge.apps.example.com".to_owned(),
        value: value.to_owned(),
    }
}

fn failed(reason: &str) -> Result<(), DnsError> {
    Err(DnsError::Failed(reason.to_owned()))
}

/// What is the same for every provider: one that is down, silent, broken,
/// out of its mind or sends Havn elsewhere is no judgement of the
/// credential, one that says "unauthorized" is, and nothing of it is ever
/// taken for done.
pub async fn copes_with_a_provider_that_is_not_well<P: Provider>(
    client: impl Fn(Http, &str) -> P,
    token: &str,
) {
    let within = |seconds| Http::within(Duration::from_secs(seconds)).unwrap();
    let everything = async |client: P, expected: Result<(), DnsError>| {
        let record = record("digest");
        assert_eq!(client.check(token).await, expected);
        assert_eq!(client.put(token, &record).await, expected);
        assert_eq!(client.take_away(token, &record).await, expected);
    };

    // It has a port, so that nobody else gets it, and does not listen.
    let nobody = TcpSocket::new_v4().unwrap();
    nobody.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let base = format!("http://{}", nobody.local_addr().unwrap());
    // Windows knocks for two seconds before it says so.
    everything(
        client(within(10), &base),
        failed("it could not be connected to"),
    )
    .await;
    drop(nobody);

    // It takes the connection, and says nothing. Only here the limit is
    // reached: a busy computer needs its time to answer.
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", silent.local_addr().unwrap());
    everything(
        client(within(1), &base),
        failed("it did not answer within 1 seconds"),
    )
    .await;

    for (status, body, expected) in [
        (
            200,
            "<html><body>Welcome!</body></html>",
            failed("it answered something that Havn does not understand"),
        ),
        (
            200,
            "",
            failed("it answered something that Havn does not understand"),
        ),
        (
            503,
            "<html><body>Back soon</body></html>",
            failed("it answered 503 Service Unavailable"),
        ),
        (302, "", failed("it answered 302 Found")),
        (429, "", failed("it answered 429: it was asked too often")),
        (
            401,
            "",
            Err(DnsError::Rejected(
                "it answered 401: the token is not valid, or it may not edit DNS records"
                    .to_owned(),
            )),
        ),
    ] {
        let fake = fake(move |_| (status, body.to_owned())).await;
        everything(client(within(10), &fake.base), expected).await;
    }
}

/// A credential that reaches no zone the record could be in changed
/// nothing, and is not good enough to take the record away either.
pub async fn says_that_there_is_no_zone(client: impl Provider, token: &str) {
    let nowhere = Err(DnsError::NoZone(
        "the account has no zone that apps.example.com is in".to_owned(),
    ));
    assert_eq!(client.put(token, &record("ours")).await, nowhere);
    assert_eq!(client.take_away(token, &record("ours")).await, nowhere);
}

/// A provider that repeats what it was sent, in the answer that `says`
/// makes of it, has the credential in there. None of it may be in what Havn
/// makes of that, which people read.
pub async fn keeps_the_credential_to_itself<P: Provider>(
    client: impl Fn(Http, &str) -> P,
    token: &str,
    says: impl Fn(&str) -> String + Clone + Send + Sync + 'static,
) {
    for status in [400, 401, 403, 500] {
        let (says, sent) = (says.clone(), token.to_owned());
        let fake = fake(move |asked| {
            let header = asked.header("authorization");
            (status, says(&format!("cannot read {header} of {sent}")))
        })
        .await;
        let client = client(Http::new().unwrap(), &fake.base);
        for answer in [
            client.check(token).await,
            client.put(token, &record("ours")).await,
            client.take_away(token, &record("ours")).await,
        ] {
            let said = format!("{:?}", answer.unwrap_err());
            for part in token.split(':') {
                assert!(!said.contains(part), "{status}: {said}");
            }
        }
    }
}

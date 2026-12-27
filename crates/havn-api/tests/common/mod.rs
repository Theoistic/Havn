//! What the tests over real HTTP share.

use havn_client::HavnClient;
use havn_ui_contract::data::Command;
use havn_ui_contract::data::admin::{self, Scope, TokenKind};
use tokio::net::TcpListener;

/// The token the server is started with.
pub const TOKEN: &str = "test-token";

/// A free port, and the base URL of what will listen there.
pub async fn listen() -> (TcpListener, String) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    (listener, url)
}

/// Makes a token through the bootstrap client and returns its secret.
pub async fn token(client: &HavnClient, name: &str, kind: TokenKind, scope: Scope) -> String {
    let command = Command::Admin(admin::Cmd::CreateToken {
        name: name.into(),
        kind,
        scope,
        days: Some(30),
    });
    let receipt = client.command(90, &command).await.unwrap().unwrap();
    receipt.value.expect("the secret comes back once")
}

/// Sends one request by hand, with `headers` (each ending in CRLF), and
/// returns the whole answer.
pub async fn send(url: &str, method: &str, path: &str, headers: &str, body: &str) -> String {
    String::from_utf8(send_for_bytes(url, method, path, headers, body).await).unwrap()
}

pub async fn send_for_bytes(
    url: &str,
    method: &str,
    path: &str,
    headers: &str,
    body: &str,
) -> Vec<u8> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let address = url.trim_start_matches("http://");
    let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).await.unwrap();
    answer
}

/// The head and the body of an answer.
pub fn split(answer: &str) -> (String, &str) {
    let (head, body) = answer.split_once("\r\n\r\n").unwrap();
    (head.to_lowercase(), body)
}

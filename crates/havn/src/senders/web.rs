//! Posts JSON to a chat's incoming webhook, or to a program.

use std::time::Duration;

use havn_engine::notify::Failure;
use havn_ui_contract::data::alerts::channels::ChannelKind;
use reqwest::{Response, redirect};

/// How the connectors of Microsoft Teams begin an answer that has a success
/// status although nothing was posted, such as when too much is posted.
const NOT_POSTED: &str = "Webhook message delivery failed";
/// How much of an answer is read to find that.
const ANSWER_READ: usize = 4_096;

/// POSTs `body` (JSON) to `url`, where `channel` listens. Delivered means
/// that it answered within `longest` that it took the message.
pub(super) async fn post_json(
    channel: ChannelKind,
    url: &str,
    body: &str,
    longest: Duration,
) -> Result<(), Failure> {
    let sent = post(channel, url, body, longest).await;
    sent.map_err(Failure::Channel)
}

async fn post(
    channel: ChannelKind,
    url: &str,
    body: &str,
    longest: Duration,
) -> Result<(), String> {
    let client = reqwest::Client::builder()
        .timeout(longest)
        // Following one asks for the page it points to, without the message,
        // and that page answers whatever it likes.
        .redirect(redirect::Policy::none())
        .build()
        .map_err(|error| error.to_string())?;
    let response = client
        .post(url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body.to_owned())
        .send()
        .await
        .map_err(|error| {
            if error.is_timeout() {
                format!("it did not answer within {} seconds", longest.as_secs())
            } else if error.is_connect() {
                "it could not be reached".to_owned()
            } else {
                // Not the error's own text: that has the whole address in
                // it, and the path is often the receiver's secret.
                "the connection broke off before it answered".to_owned()
            }
        })?;
    let status = response.status();
    if status.is_redirection() {
        // Not where it points: that may have the secret in it too.
        return Err(format!(
            "it answered {status}, which points to another address. Set the channel up with the address it moved to"
        ));
    }
    if !status.is_success() {
        return Err(format!("it answered {status}"));
    }
    if channel == ChannelKind::Teams {
        return posted(&start_of(response).await);
    }
    Ok(())
}

/// Whether the message was posted, by what Teams said of it.
fn posted(answer: &str) -> Result<(), String> {
    let Some((_, why)) = answer.split_once(NOT_POSTED) else {
        return Ok(());
    };
    let code = why.split("HTTP error ").nth(1).unwrap_or_default();
    let code: String = code.chars().take_while(char::is_ascii_digit).collect();
    let code = if code.is_empty() {
        code
    } else {
        format!(" (HTTP error {code})")
    };
    Err(format!(
        "it took the message, but Microsoft Teams did not post it{code}"
    ))
}

/// The first of what `response` says, as far as it can be read.
async fn start_of(mut response: Response) -> String {
    let mut start = Vec::new();
    while start.len() < ANSWER_READ
        && let Ok(Some(more)) = response.chunk().await
    {
        start.extend_from_slice(&more);
    }
    String::from_utf8_lossy(&start).into_owned()
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;
    use tokio::sync::mpsc;

    use super::*;

    const BODY: &str = r#"{"text":"shop is down"}"#;

    /// A receiver that says `answer` to every request and closes the
    /// connection, or never says anything when that is `None`. Returns its
    /// address, and what it heard.
    async fn receiver(answer: Option<&'static str>) -> (String, mpsc::UnboundedReceiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (hears, heard) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut request = vec![0; 4_096];
                let mut length = 0;
                // The body may come after the headers.
                while !request[..length].ends_with(BODY.as_bytes()) {
                    match stream.read(&mut request[length..]).await {
                        Ok(read) if read > 0 => length += read,
                        _ => break,
                    }
                }
                let _ = hears.send(String::from_utf8_lossy(&request[..length]).into_owned());
                match answer {
                    Some(answer) => {
                        let _ = stream.write_all(answer.as_bytes()).await;
                    }
                    None => tokio::time::sleep(Duration::from_secs(60)).await,
                }
            }
        });
        (format!("http://{address}/services/SECRET"), heard)
    }

    async fn post_to(channel: ChannelKind, url: &str) -> Result<(), Failure> {
        post_json(channel, url, BODY, Duration::from_secs(1)).await
    }

    async fn post(url: &str) -> Result<(), Failure> {
        post_to(ChannelKind::Slack, url).await
    }

    /// Why a message to a receiver that says `answer` did not arrive.
    async fn failure(answer: Option<&'static str>) -> String {
        let (url, _heard) = receiver(answer).await;
        let failure = post(&url).await.unwrap_err();
        let Failure::Channel(why) = failure else {
            panic!("{failure:?}")
        };
        assert!(!why.contains("SECRET"), "{why}");
        why
    }

    #[tokio::test]
    async fn a_message_that_was_taken_arrived_as_it_was() {
        let taken = "HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok";
        let (url, mut heard) = receiver(Some(taken)).await;
        post(&url).await.unwrap();
        let request = heard.recv().await.unwrap();
        assert!(request.starts_with("POST /services/SECRET HTTP/1.1\r\n"));
        assert!(request.contains("content-type: application/json\r\n"));
        assert!(request.ends_with(BODY), "{request}");
    }

    #[tokio::test]
    async fn a_failure_says_why_and_never_repeats_the_address() {
        assert_eq!(
            failure(Some("")).await,
            "the connection broke off before it answered"
        );
        let gone = "HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
        assert_eq!(failure(Some(gone)).await, "it answered 404 Not Found");
        assert_eq!(failure(None).await, "it did not answer within 1 seconds");
    }

    #[tokio::test]
    async fn a_redirect_is_not_followed_and_nothing_counts_as_delivered() {
        let page = "HTTP/1.1 200 OK\r\ncontent-length: 7\r\nconnection: close\r\n\r\nSign in";
        let (page, mut visits) = receiver(Some(page)).await;
        for status in [
            "301 Moved Permanently",
            "302 Found",
            "303 See Other",
            "307 Temporary Redirect",
            "308 Permanent Redirect",
        ] {
            let answer = format!(
                "HTTP/1.1 {status}\r\nlocation: {page}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
            );
            assert_eq!(
                failure(Some(answer.leak())).await,
                format!(
                    "it answered {status}, which points to another address. Set the channel up with the address it moved to"
                )
            );
        }
        assert!(visits.try_recv().is_err(), "nobody asked for the page");
    }

    #[tokio::test]
    async fn teams_can_say_in_a_success_that_it_posted_nothing() {
        let limited = "HTTP/1.1 200 OK\r\ncontent-length: 109\r\nconnection: close\r\n\r\nWebhook message delivery failed with error: Microsoft Teams endpoint returned HTTP error 429 with ContextId x";
        let (url, _heard) = receiver(Some(limited)).await;
        let failure = post_to(ChannelKind::Teams, &url).await.unwrap_err();
        assert_eq!(
            failure.why(),
            "it took the message, but Microsoft Teams did not post it (HTTP error 429)"
        );
        // A connector says 1 when it posted, a workflow nothing at all, and
        // one that breaks off had said that it took the message.
        for taken in [
            "HTTP/1.1 200 OK\r\ncontent-length: 1\r\nconnection: close\r\n\r\n1",
            "HTTP/1.1 202 Accepted\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
            "HTTP/1.1 200 OK\r\ncontent-length: 9\r\nconnection: close\r\n\r\n1",
        ] {
            let (url, _heard) = receiver(Some(taken)).await;
            post_to(ChannelKind::Teams, &url).await.unwrap();
        }
    }

    #[tokio::test]
    async fn a_receiver_that_is_down_is_said_to_be() {
        let free = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/services/SECRET", free.local_addr().unwrap());
        drop(free);
        let sent = post_json(ChannelKind::Webhook, &url, BODY, Duration::from_secs(9)).await;
        assert_eq!(sent.unwrap_err().why(), "it could not be reached");
    }
}

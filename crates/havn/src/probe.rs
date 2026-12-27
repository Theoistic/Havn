//! Asks an image registry over HTTPS whether it answers and whether it
//! takes the account Havn holds for it, the way a pull would start: the
//! registry API's `/v2/` endpoint, then its sign-in when it asks for one.

use std::time::Duration;

use async_trait::async_trait;
use havn_engine::RegistryProbe;
use havn_runtime_api::RegistryAuth;
use reqwest::StatusCode;
use reqwest::header::WWW_AUTHENTICATE;

#[derive(Debug)]
pub struct HttpProbe {
    client: reqwest::Client,
}

impl HttpProbe {
    pub fn new() -> anyhow::Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .user_agent(concat!("havn/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Self { client })
    }
}

#[derive(Debug)]
pub struct Readiness(reqwest::Client);

impl Readiness {
    pub fn new() -> anyhow::Result<Self> {
        Ok(Self(
            reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
        ))
    }
}

#[async_trait]
impl havn_engine::probe::WebProbe for Readiness {
    async fn status(
        &self,
        endpoint: std::net::SocketAddr,
        path: &str,
        timeout: Duration,
    ) -> Option<u16> {
        let request = self.0.get(format!("http://{endpoint}{path}"));
        let response = request.timeout(timeout).send().await.ok()?;
        Some(response.status().as_u16())
    }
}

/// Where the registry API of `address` is. Docker Hub's lives on another
/// host than its name; a registry on this machine usually has no TLS.
fn api_base(address: &str) -> String {
    let host = address.split('/').next().unwrap_or(address);
    let host = if host == "docker.io" {
        "registry-1.docker.io"
    } else {
        host
    };
    let local = host.starts_with("localhost") || host.starts_with("127.0.0.1");
    format!("{}://{host}/v2/", if local { "http" } else { "https" })
}

/// One parameter of a `WWW-Authenticate: Bearer realm="…",service="…"`.
fn parameter<'a>(challenge: &'a str, name: &str) -> Option<&'a str> {
    challenge.split(',').find_map(|part| {
        let (key, value) = part.trim().split_once('=')?;
        let key = key.trim().rsplit(' ').next()?;
        (key == name).then(|| value.trim().trim_matches('"'))
    })
}

fn unreachable(error: &reqwest::Error) -> String {
    if error.is_timeout() {
        "it did not answer within 15 seconds".to_owned()
    } else if error.is_connect() {
        "it could not be connected to".to_owned()
    } else {
        format!("asking it failed: {error}")
    }
}

#[async_trait]
impl RegistryProbe for HttpProbe {
    async fn check(&self, address: &str, auth: Option<&RegistryAuth>) -> Result<(), String> {
        let base = api_base(address);
        let first = self
            .client
            .get(&base)
            .send()
            .await
            .map_err(|error| unreachable(&error))?;
        match first.status() {
            StatusCode::OK => return Ok(()),
            StatusCode::UNAUTHORIZED => {}
            other => return Err(format!("it answered {other}, which a registry does not")),
        }
        // It answers, and wants to know who asks. Without an account that
        // is all there is to check: pulls of public images may still work.
        let Some(auth) = auth else {
            return Ok(());
        };
        let challenge = first
            .headers()
            .get(WWW_AUTHENTICATE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let signing_in = if challenge.to_ascii_lowercase().starts_with("bearer") {
            let realm = parameter(&challenge, "realm")
                .ok_or_else(|| "it asks for a sign-in without saying where".to_owned())?;
            let mut request = self.client.get(realm);
            if let Some(service) = parameter(&challenge, "service") {
                request = request.query(&[("service", service)]);
            }
            request
        } else {
            self.client.get(&base)
        };
        let answer = signing_in
            .basic_auth(&auth.username, Some(&auth.password))
            .send()
            .await
            .map_err(|error| unreachable(&error))?;
        match answer.status() {
            status if status.is_success() => Ok(()),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                Err("it refused the user and token".to_owned())
            }
            other => Err(format!("its sign-in answered {other}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_api_is_found_for_each_kind_of_address() {
        assert_eq!(api_base("ghcr.io/acme"), "https://ghcr.io/v2/");
        assert_eq!(api_base("docker.io"), "https://registry-1.docker.io/v2/");
        assert_eq!(
            api_base("registry.example.com:5000/apps"),
            "https://registry.example.com:5000/v2/"
        );
        assert_eq!(api_base("localhost:5000"), "http://localhost:5000/v2/");
    }

    #[test]
    fn a_bearer_challenge_is_read() {
        let challenge = r#"Bearer realm="https://ghcr.io/token",service="ghcr.io",scope="repository:user/image:pull""#;
        assert_eq!(parameter(challenge, "realm"), Some("https://ghcr.io/token"));
        assert_eq!(parameter(challenge, "service"), Some("ghcr.io"));
        assert_eq!(parameter(challenge, "nonce"), None);
    }
}

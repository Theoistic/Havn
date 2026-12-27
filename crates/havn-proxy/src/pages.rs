//! The pages the proxy answers with itself, when the app cannot.
//!
//! Each says in plain words what is going on and whether waiting helps.
//! They are small, self-contained HTML, served with `Cache-Control:
//! no-store` so a browser never keeps showing one after the app is back.

use bytes::Bytes;
use http::header::{CACHE_CONTROL, CONTENT_TYPE, RETRY_AFTER};
use http::{HeaderValue, Response, StatusCode};
use http_body_util::{BodyExt, Full};

use crate::forward::Body;

/// Why the proxy answered itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Page {
    /// The app is switched to maintenance on purpose.
    Maintenance,
    /// Nothing healthy to send the request to.
    NothingHealthy,
    /// The container could not be reached or broke off.
    BadGateway,
    /// The container took too long to answer.
    Timeout,
    /// It is served over HTTPS only, and has no certificate yet.
    NoCertificate,
    /// No app has this host name.
    UnknownHost,
    /// The request has no host name at all.
    NoHost,
}

impl Page {
    pub fn status(self) -> StatusCode {
        match self {
            Page::Maintenance | Page::NothingHealthy | Page::NoCertificate => {
                StatusCode::SERVICE_UNAVAILABLE
            }
            Page::BadGateway => StatusCode::BAD_GATEWAY,
            Page::Timeout => StatusCode::GATEWAY_TIMEOUT,
            Page::UnknownHost => StatusCode::NOT_FOUND,
            Page::NoHost => StatusCode::BAD_REQUEST,
        }
    }

    fn words(self, app: &str) -> (&'static str, String) {
        match self {
            Page::Maintenance => (
                "Down for maintenance",
                format!("{app} is being worked on and will be back shortly."),
            ),
            Page::NothingHealthy => (
                "Not available right now",
                format!(
                    "{app} has no running container that can take this request. If it is starting, try again in a moment."
                ),
            ),
            Page::BadGateway => (
                "Bad gateway",
                format!(
                    "{app} could not be reached, or broke off its answer. Try again in a moment."
                ),
            ),
            Page::Timeout => (
                "Gateway timeout",
                format!("{app} did not begin to answer in time."),
            ),
            Page::NoCertificate => (
                "Not ready yet",
                format!(
                    "{app} is served here over https only, and is still getting its certificate. That takes a minute once this name points at this server. If it stays like this, the log on the server says why."
                ),
            ),
            Page::UnknownHost => (
                "Nothing here",
                "No app is served at this address.".to_owned(),
            ),
            Page::NoHost => (
                "Bad request",
                "The request did not say which site it is for.".to_owned(),
            ),
        }
    }

    /// The response, naming `app` where it is known.
    pub fn response(self, app: &str) -> Response<Body> {
        let (title, text) = self.words(&escape(app));
        let status = self.status();
        let html = format!(
            "<!DOCTYPE html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">\
             <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
             <title>{title}</title><style>body{{font-family:system-ui,sans-serif;\
             max-width:34rem;margin:20vh auto;padding:0 1.5rem;color:#1d2433}}\
             h1{{font-size:1.4rem}}p{{line-height:1.5;color:#4a5468}}\
             small{{color:#8a93a6}}</style></head><body><h1>{title}</h1>\
             <p>{text}</p><small>{} &middot; Havn</small></body></html>\n",
            status.as_u16()
        );
        let mut response = Response::new(
            Full::new(Bytes::from(html))
                .map_err(|never| match never {})
                .boxed(),
        );
        *response.status_mut() = status;
        let headers = response.headers_mut();
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        );
        headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        if matches!(self, Page::Maintenance | Page::NothingHealthy) {
            headers.insert(RETRY_AFTER, HeaderValue::from_static("30"));
        }
        response
    }
}

/// Text made safe to put into HTML.
fn escape(text: &str) -> String {
    let mut safe = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => safe.push_str("&amp;"),
            '<' => safe.push_str("&lt;"),
            '>' => safe.push_str("&gt;"),
            '"' => safe.push_str("&quot;"),
            '\'' => safe.push_str("&#39;"),
            other => safe.push(other),
        }
    }
    safe
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_page_has_its_status_and_is_never_cached() {
        for (page, status) in [
            (Page::Maintenance, 503),
            (Page::NothingHealthy, 503),
            (Page::BadGateway, 502),
            (Page::Timeout, 504),
            (Page::UnknownHost, 404),
            (Page::NoHost, 400),
        ] {
            let response = page.response("shop");
            assert_eq!(response.status().as_u16(), status);
            assert_eq!(response.headers()[CACHE_CONTROL], "no-store");
        }
    }

    #[test]
    fn names_are_escaped() {
        assert_eq!(escape("<b>&\"'"), "&lt;b&gt;&amp;&quot;&#39;");
    }
}

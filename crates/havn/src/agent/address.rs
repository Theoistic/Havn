//! Where Havn answers, as whoever adds a server gives it.

use std::fmt;
use std::net::IpAddr;

use anyhow::Context as _;
use hyper::http::Uri;

/// The address of a Havn. What it is sent opens a server, so it is reached
/// over https alone, except on this very computer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Address {
    pub https: bool,
    /// A name, or an address without brackets.
    pub host: String,
    pub port: u16,
}

impl Address {
    /// Reads `https://havn.example.com`, with a port or without, or the same
    /// without `https://`.
    pub fn parse(given: &str) -> anyhow::Result<Self> {
        let given = given.trim();
        let whole = if given.contains("://") {
            given.to_owned()
        } else {
            format!("https://{given}")
        };
        let not_one = || {
            format!(
                "{given} is not the address of a Havn: give one such as https://havn.example.com"
            )
        };
        let uri: Uri = whole.parse().with_context(not_one)?;
        let host = uri.host().with_context(not_one)?;
        let host = host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_owned();
        let https = match uri.scheme_str() {
            Some("https") => true,
            Some("http") => false,
            _ => anyhow::bail!(not_one()),
        };
        anyhow::ensure!(
            !host.is_empty() && matches!(uri.path(), "" | "/") && uri.query().is_none(),
            not_one()
        );
        anyhow::ensure!(
            https || is_this_computer(&host),
            "{given} is not reached over https, so anyone on the way could read what opens this server. Give Havn's https address, which is public_url in its settings"
        );
        let port = uri.port_u16().unwrap_or(if https { 443 } else { 80 });
        Ok(Self { https, host, port })
    }

    /// The host and the port, as the header `Host` has them.
    pub fn authority(&self) -> String {
        let host = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        let usual = if self.https { 443 } else { 80 };
        if self.port == usual {
            host
        } else {
            format!("{host}:{}", self.port)
        }
    }
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let scheme = if self.https { "https" } else { "http" };
        write!(f, "{scheme}://{}", self.authority())
    }
}

fn is_this_computer(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn an_address_is_read_as_people_write_it() {
        for (given, read) in [
            ("https://havn.example.com", "https://havn.example.com"),
            ("havn.example.com", "https://havn.example.com"),
            (" https://havn.example.com/ ", "https://havn.example.com"),
            (
                "https://havn.example.com:8443",
                "https://havn.example.com:8443",
            ),
            ("https://[2001:db8::1]:8443", "https://[2001:db8::1]:8443"),
            ("http://localhost:7080", "http://localhost:7080"),
            ("http://127.0.0.1:7080/", "http://127.0.0.1:7080"),
            ("http://[::1]:7080", "http://[::1]:7080"),
        ] {
            let address = Address::parse(given).unwrap();
            assert_eq!(address.to_string(), read);
            assert_eq!(Address::parse(read).unwrap(), address);
        }
    }

    #[test]
    fn what_is_no_address_of_a_havn_is_refused() {
        for given in [
            "",
            "ftp://havn.example.com",
            "https://",
            "https://havn.example.com/apps",
            "https://havn.example.com?a=b",
            "havn example com",
        ] {
            let error = Address::parse(given).unwrap_err().to_string();
            assert!(error.contains("is not the address of a Havn"), "{error}");
        }
    }

    #[test]
    fn without_https_only_this_computer_is_reached() {
        for given in [
            "http://havn.example.com",
            "http://192.0.2.1:7080",
            "http://localhost.example.com",
            "http://0.0.0.0:7080",
        ] {
            let error = Address::parse(given).unwrap_err().to_string();
            assert!(error.contains("not reached over https"), "{error}");
        }
    }
}

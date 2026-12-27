//! The installation's settings: `havn.toml`, read once at start.
//!
//! Every setting has a default, so a server starts without the file; the
//! file that ships beside this one (`havn.example.toml`) names them all.
//! A setting that is there but wrong stops the start with a message that
//! says which and why, rather than running on a guess.

use std::fs;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, bail};
use havn_proxy::certs::acme::{LETS_ENCRYPT, LETS_ENCRYPT_STAGING};
use havn_ui_contract::clock::Zone;
use havn_ui_contract::data::system::Installation;
use serde::Deserialize;

/// Where the file is looked for when none is named.
pub const DEFAULT_FILE: &str = "havn.toml";
const DEFAULT_DATA_DIR: &str = "havn-data";

/// The example that documents every setting; its test keeps it valid.
#[cfg(test)]
const EXAMPLE: &str = include_str!("../havn.example.toml");

/// The file as written. Every key may be left out.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    cluster_name: Option<String>,
    public_address: Option<String>,
    app_suffix: Option<String>,
    time_zone: Option<String>,
    data_dir: Option<PathBuf>,
    public_url: Option<String>,
    acme_directory: Option<String>,
    storage_listen: Option<String>,
    storage_url: Option<String>,
    update_from: Option<String>,
}

/// The settings Havn runs with.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// `None`: the installation is called what its server is.
    pub cluster_name: Option<String>,
    pub installation: Installation,
    pub data_dir: PathBuf,
    /// The address people open Havn at, which passkeys are bound to.
    /// `None`: this machine, on the port Havn listens on.
    pub public_url: Option<String>,
    /// The ACME directory certificates are asked from: Let's Encrypt
    /// unless set.
    pub acme_directory: String,
    /// Where S3 clients connect. Setting it turns object storage on.
    pub storage_listen: Option<SocketAddr>,
    /// The address S3 clients and apps are told to use.
    pub storage_url: Option<String>,
    /// Where releases of Havn are looked for instead of the address that is
    /// built in, without the last slash.
    pub update_from: Option<String>,
}

impl Settings {
    /// Reads `path`, or [`DEFAULT_FILE`] when none is named. A file that
    /// was named must exist; the default one may be missing.
    pub fn load(path: Option<&Path>) -> anyhow::Result<Self> {
        let (path, named) = match path {
            Some(path) => (path.to_owned(), true),
            None => (PathBuf::from(DEFAULT_FILE), false),
        };
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound && !named => {
                tracing::info!(
                    "no {DEFAULT_FILE} here: running with the default settings (see havn.example.toml)"
                );
                String::new()
            }
            Err(error) => {
                return Err(error).with_context(|| format!("cannot read {}", path.display()));
            }
        };
        Self::parse(&text).with_context(|| format!("{} is not right", path.display()))
    }

    pub fn parse(text: &str) -> anyhow::Result<Self> {
        let file: File = toml::from_str(text)?;
        let defaults = Installation::default();

        let cluster_name = file.cluster_name.map(|name| name.trim().to_owned());
        if let Some(name) = &cluster_name
            && (name.is_empty() || name.chars().count() > 60)
        {
            bail!("cluster_name is shown on every page: give 1 to 60 characters");
        }
        let address = file.public_address.unwrap_or(defaults.address);
        if address.is_empty() || address.contains("://") || address.contains(char::is_whitespace) {
            bail!(
                "public_address = \"{address}\" is not an address: give this server's public IP address or a name for it, without https://"
            );
        }
        let suffix = file.app_suffix.unwrap_or(defaults.suffix);
        if !is_domain(&suffix) {
            bail!(
                "app_suffix = \"{suffix}\" is not a domain name: give one such as apps.example.com, in lower case"
            );
        }
        let zone = match file.time_zone.as_deref() {
            None => defaults.zone,
            Some(name) if name.eq_ignore_ascii_case("utc") => Zone::Utc,
            Some(name) => Zone::named(name).with_context(|| {
                format!(
                    "time_zone = \"{name}\" is not a time zone Havn knows: give an IANA name such as Europe/Copenhagen or UTC"
                )
            })?,
        };
        let data_dir = file
            .data_dir
            .unwrap_or_else(|| PathBuf::from(DEFAULT_DATA_DIR));
        if let Some(url) = &file.public_url
            && !is_web_address(url)
        {
            bail!(
                "public_url = \"{url}\" is not an address to open Havn at: give one such as https://havn.example.com"
            );
        }
        let acme_directory = file
            .acme_directory
            .unwrap_or_else(|| LETS_ENCRYPT.to_owned());
        if !is_web_address(&acme_directory) {
            bail!(
                "acme_directory = \"{acme_directory}\" is not the address of an ACME directory: give one such as {LETS_ENCRYPT_STAGING}"
            );
        }
        let storage_listen = match &file.storage_listen {
            Some(address) => Some(address.parse().with_context(|| {
                format!("storage_listen = \"{address}\" is not an address to listen on: give one such as 0.0.0.0:7090")
            })?),
            None => None,
        };
        if let Some(url) = &file.storage_url
            && !storage_url_is_valid(url)
        {
            bail!(
                "storage_url = \"{url}\" is not an address for S3 clients: give one such as https://s3.example.com"
            );
        }
        let update_from = file
            .update_from
            .map(|from| from.trim_end_matches('/').to_owned());
        if let Some(from) = &update_from
            && !havn_release::feed_is_valid(from)
        {
            bail!(
                "update_from = \"{from}\" is not the address of a folder with Havn's releases: give one such as https://example.com/havn"
            );
        }
        Ok(Self {
            cluster_name,
            installation: Installation {
                address,
                suffix,
                zone,
                data_dir: data_dir.display().to_string(),
                ..Installation::default()
            },
            data_dir,
            public_url: file.public_url,
            acme_directory,
            storage_listen,
            storage_url: file.storage_url,
            update_from,
        })
    }

    /// The data directory, as given on the command line or else as set.
    pub fn with_data_dir(mut self, data_dir: Option<PathBuf>) -> Self {
        if let Some(data_dir) = data_dir {
            self.installation.data_dir = data_dir.display().to_string();
            self.data_dir = data_dir;
        }
        self
    }
}

/// Whether `address` is an http or https address with a host: where people
/// open Havn, or an ACME directory.
pub fn is_web_address(address: &str) -> bool {
    address
        .strip_prefix("https://")
        .or_else(|| address.strip_prefix("http://"))
        .is_some_and(|rest| !rest.is_empty() && !rest.contains(char::is_whitespace))
}

/// Whether `url` can be the address S3 clients use: http or https, a
/// host, and no path, which S3 clients would put before every bucket.
pub fn storage_url_is_valid(url: &str) -> bool {
    url.strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .map(|rest| rest.trim_end_matches('/'))
        .is_some_and(|host| !host.is_empty() && !host.contains(['/', ' ', '?', '#']))
}

/// The name in an https address, if it can have a certificate: a domain
/// name with a dot, not an IP address and not `localhost`.
pub fn https_name(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://")?;
    let host = rest.split(['/', ':']).next()?.to_ascii_lowercase();
    let is_ip = host.parse::<IpAddr>().is_ok();
    (is_domain(&host) && host.contains('.') && !is_ip).then_some(host)
}

/// Lower-case labels of letters, digits and dashes, joined by dots.
fn is_domain(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 200
        && name.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn the_website_explains_every_setting() {
        let page = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../website/docs/settings.md");
        let page = fs::read_to_string(page).unwrap();
        let settings: toml::Table = toml::from_str(EXAMPLE).unwrap();
        for name in settings.keys() {
            assert!(page.contains(&format!("`{name}`")), "{name}");
        }
    }

    #[test]
    fn nothing_set_is_a_server_on_this_machine() {
        let settings = Settings::parse("").unwrap();
        assert_eq!(settings.cluster_name, None);
        assert_eq!(settings.installation, Installation::default());
        assert_eq!(settings.data_dir, PathBuf::from("havn-data"));
        assert_eq!(settings.acme_directory, LETS_ENCRYPT);
        assert_eq!(settings.storage_listen, None, "object storage is off");
    }

    #[test]
    fn the_example_names_every_setting_and_is_valid() {
        let settings = Settings::parse(EXAMPLE).unwrap();
        assert_eq!(settings.cluster_name.as_deref(), Some("acme-production"));
        assert_eq!(settings.installation.address, "203.0.113.10");
        assert_eq!(settings.installation.suffix, "apps.example.com");
        assert_eq!(settings.installation.zone.label(), "Europe/Copenhagen");
        assert_eq!(settings.data_dir, PathBuf::from("/var/lib/havn"));
        assert_eq!(settings.acme_directory, LETS_ENCRYPT_STAGING);
        assert_eq!(
            settings.storage_listen,
            Some("0.0.0.0:7090".parse().unwrap())
        );
        assert_eq!(
            settings.storage_url.as_deref(),
            Some("https://s3.example.com")
        );
        assert_eq!(
            settings.update_from.as_deref(),
            Some("https://mirror.example.com/havn")
        );
        let given = settings.with_data_dir(Some(PathBuf::from("elsewhere")));
        assert_eq!(given.data_dir, PathBuf::from("elsewhere"));
        assert_eq!(given.installation.data_dir, "elsewhere");
    }

    #[test]
    fn a_wrong_setting_stops_the_start_and_says_which() {
        let error = |text: &str| format!("{:#}", Settings::parse(text).unwrap_err());
        assert!(error(r#"time_zone = "Mars/Base""#).contains("time_zone"));
        assert!(error(r#"app_suffix = "Apps.Example.com""#).contains("app_suffix"));
        assert!(error(r#"public_address = "https://x""#).contains("public_address"));
        assert!(error(r#"cluster_name = " ""#).contains("cluster_name"));
        assert!(error(r#"public_url = "havn.example.com""#).contains("public_url"));
        assert!(error(r#"public_url = "https://""#).contains("public_url"));
        assert!(error(r#"acme_directory = "letsencrypt""#).contains("acme_directory"));
        assert!(error(r#"storage_listen = "7090""#).contains("storage_listen"));
        assert!(error(r#"storage_url = "https://s3.example.com/bucket""#).contains("storage_url"));
        assert!(error(r#"update_from = "mirror.example.com""#).contains("update_from"));
        assert!(
            error(r#"timezone = "UTC""#).contains("timezone"),
            "a misspelt key is not ignored"
        );
        assert_eq!(
            Settings::parse(r#"time_zone = "utc""#)
                .unwrap()
                .installation
                .zone,
            Zone::Utc
        );
    }
}

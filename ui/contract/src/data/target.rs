//! Places backups go to: how their addresses are written, and what Havn
//! needs to get into one on another server.
//!
//! Havn's own backup takes any of them; the backups of databases and the
//! copies of buckets, which are on this server already, take those
//! elsewhere ([`parse_elsewhere`]).

use std::fmt;

use serde::{Deserialize, Serialize};

use super::{Refusal, Why};

/// The region Havn signs for when none is given. Storage other than
/// Amazon's mostly takes any.
pub const DEFAULT_REGION: &str = "us-east-1";
/// How a private key in a file begins.
const KEY_BEGINS: &str = "-----BEGIN ";
const LONGEST: usize = 200;

/// A place, as its address says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Address {
    /// A folder: another disk, or a network share mounted on the server.
    Folder(String),
    /// `s3://bucket/path`
    S3 {
        bucket: String,
        /// Without slashes around it. May be empty.
        prefix: String,
    },
    /// `sftp://host/path`, `sftp://host:2222/path`, or `sftp://host/~/path`
    /// for a folder below the user's own.
    Sftp {
        host: String,
        port: u16,
        folder: String,
    },
}

impl Address {
    /// Whether it is on another server, which asks who comes in.
    pub fn is_elsewhere(&self) -> bool {
        !matches!(self, Address::Folder(_))
    }
}

/// Reads the address of a place, or says what is wrong with it.
pub fn parse(address: &str) -> Result<Address, String> {
    let address = address.trim();
    let no = |why: &str| Err(why.to_owned());
    if address.is_empty() {
        return no(
            "Give the place to copy to, such as /mnt/backups/havn or s3://havn-backups/control-plane.",
        );
    }
    if address.len() > LONGEST {
        return Err(format!("Keep the address to {LONGEST} characters."));
    }
    if address.split(['/', '\\']).any(|part| part == "..") {
        return no("Write the address without \"..\" in it.");
    }
    if let Some(rest) = address.strip_prefix("s3://") {
        let (bucket, path) = rest.split_once('/').unwrap_or((rest, ""));
        return if bucket.is_empty() || !plain(rest) {
            no("After s3:// comes a bucket and, if you like, a path, without spaces.")
        } else {
            Ok(Address::S3 {
                bucket: bucket.to_owned(),
                prefix: joined(path),
            })
        };
    }
    if let Some(rest) = address.strip_prefix("sftp://") {
        return sftp(rest);
    }
    let bytes = address.as_bytes();
    let windows_drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/');
    if address.starts_with('/') || address.starts_with("\\\\") || windows_drive {
        Ok(Address::Folder(address.to_owned()))
    } else {
        no(
            "Give a full path to a folder, such as /mnt/backups/havn, or start with s3:// or sftp://.",
        )
    }
}

fn sftp(rest: &str) -> Result<Address, String> {
    let (server, path) = rest.split_once('/').unwrap_or((rest, ""));
    if server.contains('@') {
        return Err("Leave the user out of the address: it has a field of its own.".to_owned());
    }
    // An IPv6 address has colons of its own, and stands in brackets.
    let (host, port) = match server.rsplit_once(':') {
        Some((host, port)) if !port.contains(']') => match port.parse() {
            Ok(port) if port > 0 => (host, port),
            _ => return Err(format!("\"{port}\" is not a port.")),
        },
        _ => (server, 22),
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if host.is_empty() || !plain(rest) {
        return Err("After sftp:// comes a server, then a path, without spaces.".to_owned());
    }
    let folder = match path.strip_prefix('~') {
        Some(below) if below.is_empty() || below.starts_with('/') => joined(below),
        _ if joined(path).is_empty() => String::new(),
        _ => format!("/{}", joined(path)),
    };
    Ok(Address::Sftp {
        host: host.to_owned(),
        port,
        // Where a user who signs in arrives.
        folder: if folder.is_empty() {
            ".".to_owned()
        } else {
            folder
        },
    })
}

/// `path` with one slash between its parts and none around them.
fn joined(path: &str) -> String {
    let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    parts.join("/")
}

/// Whether `text` holds nothing that means something else in an address.
fn plain(text: &str) -> bool {
    !text.contains(|c: char| c.is_whitespace() || c.is_control() || "?#\\\"'<>".contains(c))
}

/// Reads the address of a place on another server.
pub fn parse_elsewhere(address: &str) -> Result<Address, String> {
    let address = address.trim();
    if address.is_empty() {
        return Err("Give an address such as s3://backups/databases.".to_owned());
    }
    match parse(address)? {
        Address::Folder(_) => Err(
            "It has to start with s3:// or sftp://. A folder on this server is where they are already."
                .to_owned(),
        ),
        elsewhere => Ok(elsewhere),
    }
}

/// What Havn signs in with. It travels in a command and nowhere else: what
/// a page is shown of it is an [`Account`].
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Login {
    /// The access key of S3 storage, or the user on an SFTP server.
    pub user: String,
    /// The secret of the access key; or the password, or a private key as
    /// text.
    pub secret: String,
    /// S3: where the storage answers. Empty for Amazon's own.
    pub endpoint: String,
    /// S3. Empty for [`DEFAULT_REGION`].
    pub region: String,
}

impl fmt::Debug for Login {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Login({}, ..)", self.user)
    }
}

/// How Havn gets into a place, as far as a page may show it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Account {
    pub user: String,
    pub endpoint: String,
    pub region: String,
    /// The fingerprint of the key an SFTP server showed the first time.
    /// Havn signs in at that server only while it shows the same.
    pub host_key: Option<String>,
}

/// A place on another server, as it is told from others. One address alone
/// does not: a bucket of that name can be at another storage as well, and
/// each user of an SFTP server may arrive at a folder of their own. Another
/// access key, secret or region leads to the same place.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Site {
    pub address: String,
    /// The endpoint of S3 storage, or the user on an SFTP server.
    within: String,
}

impl Site {
    /// `address` as `account` gets into it.
    pub fn new(address: &str, account: Option<&Account>) -> Self {
        let within = account.map(|account| match parse(address) {
            Ok(Address::Sftp { .. }) => account.user.clone(),
            _ => account.endpoint.clone(),
        });
        Self {
            address: address.to_owned(),
            within: within.unwrap_or_default(),
        }
    }
}

/// A field of a [`Login`], for a form to show what is wrong beside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoginField {
    User,
    Secret,
    Endpoint,
    Region,
}

impl Login {
    /// What is wrong with it as the way into `address`, if anything.
    pub fn problem(&self, address: &Address) -> Option<(LoginField, String)> {
        let no = |field, why: &str| Some((field, why.to_owned()));
        match address {
            Address::Folder(_) => None,
            Address::S3 { .. } if self.user.trim().is_empty() => {
                no(LoginField::User, "Give the access key.")
            }
            Address::S3 { .. } if self.secret.trim().is_empty() => no(
                LoginField::Secret,
                "Give the secret that belongs to the access key.",
            ),
            Address::S3 { .. } if !endpoint_is_valid(self.endpoint.trim()) => no(
                LoginField::Endpoint,
                "Give the address of the storage alone, such as https://s3.example.com, or leave it empty for Amazon S3.",
            ),
            Address::S3 { .. }
                if !(self.region.trim().bytes())
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-') =>
            {
                no(LoginField::Region, "A region is a word such as eu-north-1.")
            }
            Address::S3 { .. } => None,
            Address::Sftp { .. } if self.user.trim().is_empty() => {
                no(LoginField::User, "Give the user Havn signs in as.")
            }
            Address::Sftp { .. } if self.secret.trim().is_empty() => {
                no(LoginField::Secret, "Give a password or a private key.")
            }
            Address::Sftp { .. }
                if self.secret.contains(KEY_BEGINS) && self.secret.contains("ENCRYPTED") =>
            {
                no(
                    LoginField::Secret,
                    "That private key has a passphrase. Give one without: nobody is there to type it at night.",
                )
            }
            Address::Sftp { .. } => None,
        }
    }

    /// The same without spaces around what was typed or pasted, and without
    /// what `address` has no use for.
    fn tidied(&self, address: &Address) -> Self {
        let s3 = matches!(address, Address::S3 { .. });
        let only_s3 = |text: &str| if s3 { text } else { "" }.trim().to_owned();
        Self {
            user: self.user.trim().to_owned(),
            // A password may begin or end with a space; a key does not.
            secret: if s3 || self.is_key() {
                self.secret.trim().to_owned()
            } else {
                self.secret.clone()
            },
            endpoint: only_s3(&self.endpoint).trim_end_matches('/').to_owned(),
            region: only_s3(&self.region),
        }
    }

    /// Whether the secret is a private key rather than a password.
    fn is_key(&self) -> bool {
        self.secret.trim_start().starts_with(KEY_BEGINS)
    }

    /// What a page may show of it.
    pub fn account(&self) -> Account {
        Account {
            user: self.user.clone(),
            endpoint: self.endpoint.clone(),
            region: self.region.clone(),
            host_key: None,
        }
    }
}

fn endpoint_is_valid(endpoint: &str) -> bool {
    let host = ["https://", "http://"]
        .iter()
        .find_map(|scheme| endpoint.strip_prefix(scheme))
        .map(|rest| rest.trim_end_matches('/'));
    endpoint.is_empty()
        || host.is_some_and(|host| !host.is_empty() && plain(host) && !host.contains(['/', '@']))
}

/// Checks where a person wants backups to go (`parsed` from what they
/// typed) and what Havn is to sign in with there. The login is `None` where
/// nobody asks for one: a folder on this server.
pub fn check(
    parsed: Result<Address, String>,
    login: Option<Login>,
) -> Result<(Address, Option<Login>), Refusal> {
    let address = parsed.map_err(|problem| Refusal::new(Why::Invalid, problem))?;
    if !address.is_elsewhere() {
        return Ok((address, None));
    }
    let login = login.unwrap_or_default().tidied(&address);
    match login.problem(&address) {
        Some((_, problem)) => Refusal::err(Why::Invalid, problem),
        None => Ok((address, Some(login))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sftp_at(host: &str, port: u16, folder: &str) -> Result<Address, String> {
        Ok(Address::Sftp {
            host: host.to_owned(),
            port,
            folder: folder.to_owned(),
        })
    }

    #[test]
    fn an_address_names_a_folder_a_bucket_or_a_server() {
        for folder in [
            "/mnt/backups/havn",
            r"D:\havn-backups",
            r"\\nas\backups\havn",
        ] {
            assert_eq!(parse(folder), Ok(Address::Folder(folder.to_owned())));
            assert!(parse_elsewhere(folder).is_err());
        }
        let s3 = |bucket: &str, prefix: &str| {
            Ok(Address::S3 {
                bucket: bucket.to_owned(),
                prefix: prefix.to_owned(),
            })
        };
        assert_eq!(parse("s3://havn-backups"), s3("havn-backups", ""));
        assert_eq!(parse(" s3://b/a//c/ "), s3("b", "a/c"));
        assert_eq!(
            parse("sftp://nas.example.com/volume1/havn/"),
            sftp_at("nas.example.com", 22, "/volume1/havn")
        );
        assert_eq!(
            parse("sftp://nas:2222/~/havn"),
            sftp_at("nas", 2222, "havn")
        );
        assert_eq!(parse("sftp://[fd00::1]:23"), sftp_at("fd00::1", 23, "."));
        assert_eq!(parse("sftp://[fd00::1]/b"), sftp_at("fd00::1", 22, "/b"));
        assert_eq!(parse("sftp://nas/~root"), sftp_at("nas", 22, "/~root"));
    }

    #[test]
    fn an_address_that_means_nothing_is_refused_in_words() {
        for bad in [
            "",
            "backups",
            "/mnt/../etc",
            "s3://",
            "s3:///bucket",
            "s3://my bucket",
            "s3://b/../c",
            "s3://b?x=1",
            "sftp://",
            "sftp:///backups",
            "sftp://nas:0/backups",
            "sftp://nas:ssh/backups",
            "file:///tmp",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        let user = parse("sftp://havn@nas/backups").unwrap_err();
        assert!(user.contains("a field of its own"), "{user}");
        assert!(parse(&format!("/{}", "a".repeat(200))).is_err());
    }

    #[test]
    fn a_way_in_needs_what_the_place_asks_for() {
        let s3 = Address::S3 {
            bucket: "b".to_owned(),
            prefix: String::new(),
        };
        let nas = Address::Sftp {
            host: "nas".to_owned(),
            port: 22,
            folder: ".".to_owned(),
        };
        let login = |user: &str, secret: &str, endpoint: &str| Login {
            user: user.to_owned(),
            secret: secret.to_owned(),
            endpoint: endpoint.to_owned(),
            region: String::new(),
        };
        let wrong = |address: &Address, login: Login| login.problem(address).map(|(at, _)| at);
        assert_eq!(wrong(&s3, login("", "s", "")), Some(LoginField::User));
        assert_eq!(wrong(&s3, login("k", " ", "")), Some(LoginField::Secret));
        assert_eq!(wrong(&s3, login("k", "s", "")), None);
        assert_eq!(wrong(&s3, login("k", "s", "https://s3.example.com/")), None);
        for endpoint in ["s3.example.com", "https://", "https://a/b", "https://k@a"] {
            let found = wrong(&s3, login("k", "s", endpoint));
            assert_eq!(found, Some(LoginField::Endpoint), "{endpoint}");
        }
        assert_eq!(wrong(&nas, login("havn", "", "")), Some(LoginField::Secret));
        let locked = "-----BEGIN RSA PRIVATE KEY-----\nProc-Type: 4,ENCRYPTED\n";
        assert_eq!(
            wrong(&nas, login("havn", locked, "")),
            Some(LoginField::Secret)
        );

        let refusal = check(Ok(nas.clone()), None).unwrap_err();
        assert_eq!(refusal.message, "Give the user Havn signs in as.");
        assert!(check(parse("backups"), None).is_err());
        let folder = Address::Folder("/mnt".to_owned());
        assert_eq!(
            check(Ok(folder.clone()), Some(login("a", "b", ""))),
            Ok((folder, None))
        );
        let checked = |address: &Address, login: Login| {
            let (_, login) = check(Ok(address.clone()), Some(login)).unwrap();
            login.unwrap()
        };
        assert_eq!(
            checked(&s3, login(" k ", " s\n", "https://a.example/ ")),
            login("k", "s", "https://a.example")
        );
        assert_eq!(
            checked(&nas, login("havn", " pass ", "https://a")),
            login("havn", " pass ", "")
        );
    }

    #[test]
    fn another_storage_or_another_users_folder_is_another_place() {
        let account = |user: &str, endpoint: &str| Account {
            user: user.to_owned(),
            endpoint: endpoint.to_owned(),
            ..Account::default()
        };
        let site = |address: &str, user: &str, endpoint: &str| {
            Site::new(address, Some(&account(user, endpoint)))
        };
        let s3 = site("s3://b/havn", "KEY1", "https://one.example");
        assert_eq!(s3, site("s3://b/havn", "KEY2", "https://one.example"));
        assert_ne!(s3, site("s3://b/havn", "KEY1", "https://two.example"));
        assert_ne!(s3, site("s3://b/other", "KEY1", "https://one.example"));
        let nas = site("sftp://nas/~/havn", "anna", "");
        assert_eq!(nas, site("sftp://nas/~/havn", "anna", ""));
        assert_ne!(nas, site("sftp://nas/~/havn", "bob", ""));
    }

    #[test]
    fn a_login_is_never_printed_with_its_secret() {
        let login = Login {
            user: "havn".to_owned(),
            secret: "hunter2".to_owned(),
            ..Login::default()
        };
        assert!(!format!("{login:?}").contains("hunter2"));
    }
}

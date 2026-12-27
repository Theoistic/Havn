//! The part of a page that says where backups go: the address, and what
//! Havn signs in with where that is on another server. Two pages have one,
//! for Havn's own backup and for the backups of databases.

use havn_types::Timestamp;

use crate::action::Action;
use crate::data::Refusal;
use crate::data::target::{Account, Address, DEFAULT_REGION, Login, LoginField};
use crate::kit::{Field, FieldKind, Notice, Text, Tone};
use crate::ui::View;

/// The two ways to sign in at an SFTP server: a value and its label.
const WITH_PASSWORD: (&str, &str) = ("password", "A password");
const WITH_KEY: (&str, &str) = ("key", "A private key");

/// The form while it is open.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Draft {
    address: String,
    login: Login,
    /// The secret is a private key, which has several lines, rather than a
    /// password.
    with_key: bool,
    /// Save was pressed: from then on what is missing is called out.
    tried: bool,
    /// What the server said was wrong.
    refused: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    Address(String),
    User(String),
    SignInWith(String),
    Secret(String),
    Endpoint(String),
    Region(String),
}

/// How the page reads an address: one takes a folder, the other does not.
pub type Read = fn(&str) -> Result<Address, String>;

impl Draft {
    /// The form as it opens, with everything of the current target but its
    /// secret, which nobody is ever shown.
    pub fn of(address: Option<&str>, account: Option<&Account>) -> Self {
        let account = account.cloned().unwrap_or_default();
        Self {
            address: address.unwrap_or_default().to_owned(),
            login: Login {
                user: account.user,
                secret: String::new(),
                endpoint: account.endpoint,
                region: account.region,
            },
            ..Self::default()
        }
    }

    pub fn update(&mut self, msg: Msg) {
        self.refused = None;
        match msg {
            Msg::Address(address) => address.trim().clone_into(&mut self.address),
            Msg::User(user) => self.login.user = user,
            Msg::SignInWith(way) => {
                self.with_key = way == WITH_KEY.0;
                self.login.secret.clear();
            }
            Msg::Secret(secret) => self.login.secret = secret,
            Msg::Endpoint(endpoint) => self.login.endpoint = endpoint,
            Msg::Region(region) => self.login.region = region,
        }
    }

    pub fn refuse(&mut self, refusal: &Refusal) {
        self.refused = Some(refusal.message.clone());
    }

    /// Save was pressed: what to send, if everything needed is there.
    pub fn save(&mut self, read: Read) -> Option<(String, Option<Login>)> {
        self.tried = true;
        let address = read(&self.address).ok()?;
        if self.login.problem(&address).is_some() {
            return None;
        }
        let login = address.is_elsewhere().then(|| self.login.clone());
        Some((self.address.clone(), login))
    }

    /// The fields to fill in, which depend on the kind of address typed.
    /// `M` is the page's own message.
    pub fn fields<M>(&self, read: Read, placeholder: &str, help: &str) -> Vec<Field>
    where
        M: From<Msg> + Into<Action> + 'static,
    {
        let address = read(&self.address);
        let wrong = (self.tried || !self.address.is_empty())
            .then(|| address.as_ref().err().cloned())
            .flatten();
        let mut fields = vec![
            Field::new("Backup target", self.address.clone(), |typed| {
                M::from(Msg::Address(typed)).into()
            })
            .placeholder(placeholder)
            .help(help)
            .error(self.refused.clone().or(wrong)),
        ];
        let Ok(address) = address else {
            return fields;
        };
        let problem = self.tried.then(|| self.login.problem(&address)).flatten();
        let at = |field: LoginField| {
            let here = problem.as_ref().filter(|(at, _)| *at == field);
            here.map(|(_, problem)| problem.clone())
        };
        let user = |label: &str| {
            Field::new(label, self.login.user.clone(), |typed| {
                M::from(Msg::User(typed)).into()
            })
            .error(at(LoginField::User))
        };
        let secret = |label: &str| {
            Field::new(label, self.login.secret.clone(), |typed| {
                M::from(Msg::Secret(typed)).into()
            })
            .kind(FieldKind::Secret)
            .help("Stored locked with the encryption key, and never shown again.")
            .error(at(LoginField::Secret))
        };
        match address {
            Address::Folder(_) => {}
            Address::S3 { .. } => fields.extend([
                user("Access key"),
                secret("Secret key"),
                Field::new("Endpoint", self.login.endpoint.clone(), |typed| {
                    M::from(Msg::Endpoint(typed)).into()
                })
                .placeholder("https://s3.example.com")
                .help("Where the storage answers. Leave it empty for Amazon S3. If your provider puts the bucket in front of the host name, write it so.")
                .error(at(LoginField::Endpoint)),
                Field::new("Region", self.login.region.clone(), |typed| {
                    M::from(Msg::Region(typed)).into()
                })
                .placeholder(DEFAULT_REGION)
                .help(format!("As the provider names it. {DEFAULT_REGION} when left empty."))
                .error(at(LoginField::Region)),
            ]),
            Address::Sftp { .. } => fields.extend([
                user("User"),
                Field::new(
                    "Sign in with",
                    if self.with_key { WITH_KEY } else { WITH_PASSWORD }.0,
                    |way| M::from(Msg::SignInWith(way)).into(),
                )
                .select([WITH_PASSWORD, WITH_KEY]),
                if self.with_key {
                    secret("Private key")
                        .kind(FieldKind::Area)
                        .help("The whole file, from BEGIN to END, of a key without a passphrase. Stored locked with the encryption key, and never shown again.")
                } else {
                    secret("Password")
                },
            ]),
        }
        fields
    }
}

/// That what is no longer kept at `address` cannot be deleted, since
/// `since`, for `why`.
pub fn cannot_tidy(address: &str, since: Timestamp, why: &str, v: &View) -> Notice {
    Notice::new(
        Tone::Warn,
        Text::new()
            .toned(
                Tone::Warn,
                format!(
                    "Old copies cannot be deleted at {address} since {}: {why}. ",
                    v.at(since)
                ),
            )
            .and("New ones are still sent. The old ones take up space there until Havn may delete them, or you do."),
    )
}

/// How Havn gets into the target, for the page that shows where it is.
pub fn way_in(account: &Account) -> Text {
    let text = Text::new().and("Signed in as ").mono(account.user.clone());
    let text = if account.endpoint.is_empty() {
        text
    } else {
        text.and(" at ").mono(account.endpoint.clone())
    };
    match &account.host_key {
        None => text,
        Some(key) => text
            .and(". The server's key is ")
            .mono(key.clone())
            .and("; Havn stops if it ever shows another."),
    }
}

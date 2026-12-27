//! The ways alerts go out: what a person sets up for each, what is wrong
//! with it, and what may be shown of it afterwards.
//!
//! The email server's password and the addresses of chat channels and the
//! webhook are secrets. Whatever stands behind the UI keeps them; a
//! [`Channel`] only says where it goes, as [`shown`] shortens it.

use havn_types::Timestamp;
use serde::{Deserialize, Serialize};

use super::{Channel, Data};
use crate::data::admin::email_problem;
use crate::data::{Outcome, Receipt, Refusal, Why};

/// The channels there are, in the order of the page.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ChannelKind {
    /// To each person alone. The others are read by whoever is there.
    Email,
    Slack,
    /// JSON, for a program.
    Webhook,
    Mattermost,
    Teams,
}

impl ChannelKind {
    pub const ALL: [ChannelKind; 5] = [
        Self::Email,
        Self::Slack,
        Self::Webhook,
        Self::Mattermost,
        Self::Teams,
    ];

    /// The name of the channel, in the data and on the page.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Email => "Email",
            Self::Slack => "Slack",
            Self::Webhook => "Webhook",
            Self::Mattermost => "Mattermost",
            Self::Teams => "Microsoft Teams",
        }
    }

    /// The channel called `name`, however it is capitalised.
    pub fn named(name: &str) -> Option<Self> {
        if name.eq_ignore_ascii_case("teams") {
            return Some(Self::Teams);
        }
        Self::ALL
            .into_iter()
            .find(|kind| kind.label().eq_ignore_ascii_case(name))
    }

    /// Read by people in a chat, so each person's choice about chat counts.
    pub const fn is_chat(self) -> bool {
        matches!(self, Self::Slack | Self::Mattermost | Self::Teams)
    }

    /// What an address for it looks like. Email has a server instead.
    pub const fn example(self) -> &'static str {
        match self {
            Self::Email => "smtp.example.com",
            Self::Slack => "https://hooks.slack.com/services/T000/B000/XXXX",
            Self::Webhook => "https://hooks.example.com/havn",
            Self::Mattermost => "https://chat.example.com/hooks/xxxx",
            Self::Teams => "https://example.webhook.office.com/webhookb2/xxxx",
        }
    }

    /// The chat an incoming webhook's `address` belongs to, when it shows.
    pub fn of_address(address: &str) -> Option<Self> {
        let (host, path) = parts(address)?;
        let host = host.split(':').next().unwrap_or_default();
        let under = |domain: &str| {
            host.strip_suffix(domain)
                .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
        };
        if under("hooks.slack.com") || under("hooks.slack-gov.com") {
            return Some(Self::Slack);
        }
        // The last two are where Teams' workflows listen.
        if [
            "webhook.office.com",
            "logic.azure.com",
            "api.powerplatform.com",
        ]
        .into_iter()
        .any(under)
        {
            return Some(Self::Teams);
        }
        // Mattermost runs anywhere; its addresses end in an id of 26.
        let id = path.rsplit_once("hooks/")?.1;
        (id.len() == 26 && id.chars().all(|c| c.is_ascii_alphanumeric()))
            .then_some(Self::Mattermost)
    }
}

/// The host (with a port, if any) in lower case and the path of an address.
fn parts(address: &str) -> Option<(String, &str)> {
    let rest = address
        .strip_prefix("https://")
        .or_else(|| address.strip_prefix("http://"))?;
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    Some((host.to_ascii_lowercase(), path))
}

/// An address as the page shows it: where it goes, without the path, which
/// often carries the receiver's secret, nor a user in front of the host.
pub fn shown(address: &str) -> String {
    let rest = address
        .split_once("://")
        .map_or(address, |(_, rest)| rest)
        .trim_end_matches('/');
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let host = &rest[..end];
    let host = host.rsplit_once('@').map_or(host, |(_, host)| host);
    if end < rest.len() {
        format!("{host}/…")
    } else {
        host.to_owned()
    }
}

/// What is wrong with `address` as a web address to post to, if anything.
pub fn web_address_problem(address: &str) -> Option<String> {
    let Some((host, _)) = parts(address) else {
        return Some("The address must start with https:// or http://.".to_owned());
    };
    let whole = !address.chars().any(|c| c.is_whitespace() || c.is_control());
    (!whole || host.is_empty() || host.starts_with(':') || address.len() > 2_000)
        .then(|| "That is not a web address.".to_owned())
}

/// What is wrong with `address` as the one `kind` posts to, if anything.
pub fn address_problem(kind: ChannelKind, address: &str) -> Option<String> {
    if address.is_empty() {
        return Some(format!("Give the address, such as {}.", kind.example()));
    }
    if let Some(problem) = web_address_problem(address) {
        return Some(problem);
    }
    // Each chat reads a message of its own form. A Mattermost address is
    // only a guess, so it is let through.
    match ChannelKind::of_address(address) {
        Some(other) if other != kind && other != ChannelKind::Mattermost => Some(format!(
            "That is an address of {0}. Set it up as {0}.",
            other.label()
        )),
        _ => None,
    }
}

/// How the connection to the email server is encrypted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Security {
    /// Plain at first, encrypted before anything is said.
    #[default]
    StartTls,
    /// Encrypted from the first byte.
    Tls,
    /// For a relay on the same machine or network that asks for no login.
    Unencrypted,
}

impl Security {
    pub const ALL: [Security; 3] = [Self::StartTls, Self::Tls, Self::Unencrypted];

    pub const fn label(self) -> &'static str {
        match self {
            Self::StartTls => "STARTTLS",
            Self::Tls => "TLS",
            Self::Unencrypted => "Not encrypted",
        }
    }

    /// What it is called in a command and a form.
    pub const fn slug(self) -> &'static str {
        match self {
            Self::StartTls => "starttls",
            Self::Tls => "tls",
            Self::Unencrypted => "none",
        }
    }

    pub fn parse(slug: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|security| security.slug() == slug)
    }

    /// The port servers usually listen on for it.
    pub const fn usual_port(self) -> u16 {
        match self {
            Self::StartTls => 587,
            Self::Tls => 465,
            Self::Unencrypted => 25,
        }
    }
}

/// The server email goes out through. Its password is not here.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailServer {
    pub host: String,
    pub port: u16,
    pub security: Security,
    /// Empty when the server asks for no login.
    pub user: String,
    /// The address Havn's email comes from.
    pub from: String,
}

/// Which part of the email server's settings a problem is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MailField {
    Host,
    Port,
    Security,
    User,
    Password,
    From,
}

impl MailServer {
    /// What the page says of where email goes.
    pub fn shown(&self) -> String {
        format!("{}, from {}", self.host, self.from)
    }

    /// Whether the password kept for `self` goes with `other` too. Anywhere
    /// else it is asked for again, so it is never sent to a server it was
    /// not given for.
    pub fn same_login(&self, other: &Self) -> bool {
        self.host == other.host && self.user == other.user && !self.user.is_empty()
    }
}

/// What is wrong with `server` and `password`, if anything, and where.
/// `current` is the server in use: its password may be left out.
pub fn mail_server_problem(
    server: &MailServer,
    password: &str,
    current: Option<&MailServer>,
) -> Option<(MailField, String)> {
    let problem = |field, text: &str| Some((field, text.to_owned()));
    if server.host.is_empty() {
        return problem(
            MailField::Host,
            "Give the email server's name, such as smtp.example.com.",
        );
    }
    let named = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-');
    if server.host.len() > 253 || !server.host.chars().all(named) {
        return problem(
            MailField::Host,
            "Give only the server's name, such as smtp.example.com. The port has a field of its own.",
        );
    }
    if server.port == 0 {
        return problem(MailField::Port, "A port is a number from 1 to 65535.");
    }
    if server.user.chars().any(char::is_control) {
        return problem(MailField::User, "That is not a user name.");
    }
    if password.chars().any(char::is_control) {
        return problem(MailField::Password, "A password is one line of text.");
    }
    let kept = current.is_some_and(|current| current.same_login(server));
    if !server.user.is_empty() && password.is_empty() && !kept {
        return problem(
            MailField::Password,
            "A user needs a password. Leave both empty if the server asks for no login.",
        );
    }
    if server.user.is_empty() && !password.is_empty() {
        return problem(
            MailField::User,
            "A password needs a user. Leave both empty if the server asks for no login.",
        );
    }
    if server.security == Security::Unencrypted && !server.user.is_empty() {
        return problem(
            MailField::Security,
            "Without encryption anyone on the way could read the password. Choose STARTTLS or TLS, or leave out the user.",
        );
    }
    if server.from.is_empty() {
        return problem(
            MailField::From,
            "Give the address Havn's email comes from, such as havn@example.com.",
        );
    }
    email_problem(&server.from).map(|problem| (MailField::From, problem))
}

impl Channel {
    pub fn kind(&self) -> Option<ChannelKind> {
        ChannelKind::named(&self.name)
    }

    /// Records how a test went that was sent through it: `failure` is why it
    /// did not arrive, or empty.
    pub fn was_tested(&mut self, at: Timestamp, failure: String) {
        self.tested = Some((at, failure.is_empty()));
        self.test_failure = failure;
    }

    /// The refusal of a test message for a channel that is not set up.
    pub fn nowhere_to_test(&self) -> Refusal {
        Refusal::new(
            Why::Refused,
            format!(
                "{} is not set up, so there is nowhere to send a test.",
                self.name
            ),
        )
    }

    /// Refuses to change here what was given on the command line.
    fn check_given_here(&self) -> Result<(), Refusal> {
        if self.at_start {
            return Refusal::err(
                Why::Refused,
                format!(
                    "{} was given when Havn started, with --alert-webhook or HAVN_ALERT_WEBHOOK. Change it there and start Havn again.",
                    self.name
                ),
            );
        }
        Ok(())
    }
}

impl Data {
    /// Lists every channel there is, in order; a new one is not set up.
    pub fn list_channels(&mut self) {
        let mut before = std::mem::take(&mut self.channels);
        self.channels = ChannelKind::ALL
            .into_iter()
            .map(|kind| {
                let known = before
                    .iter()
                    .position(|channel| channel.name == kind.label());
                known.map_or_else(
                    || Channel {
                        name: kind.label().to_owned(),
                        ..Channel::default()
                    },
                    |at| before.swap_remove(at),
                )
            })
            .collect();
    }

    pub fn channel(&self, kind: ChannelKind) -> Option<&Channel> {
        let mut channels = self.channels.iter();
        channels.find(|channel| channel.name == kind.label())
    }

    /// The channel called `name`, to change it.
    pub fn channel_mut(&mut self, name: &str) -> Result<&mut Channel, Refusal> {
        self.channels
            .iter_mut()
            .find(|channel| channel.name == name)
            .ok_or_else(|| {
                Refusal::new(Why::Missing, format!("There is no channel called {name}."))
            })
    }

    pub fn set_channel(&mut self, name: &str, on: bool) -> Outcome {
        let channel = self.channel_mut(name)?;
        if on && !channel.is_set_up() {
            return Refusal::err(
                Why::Refused,
                format!("{name} is not set up, so it cannot be switched on."),
            );
        }
        channel.on = on;
        Ok(if self.channels.iter().any(|channel| channel.on) {
            Receipt::silent()
        } else {
            Receipt::note(
                "No channel is on now. Alerts are still raised and listed here, and nobody is told.",
            )
        })
    }

    /// Refuses an email server that cannot be one.
    pub fn check_mail_server(&self, server: &MailServer, password: &str) -> Result<(), Refusal> {
        match mail_server_problem(server, password, self.mail.as_ref()) {
            Some((_, problem)) => Refusal::err(Why::Invalid, problem),
            None => Ok(()),
        }
    }

    /// Email goes through `server` from now on.
    pub fn set_up_mail(&mut self, server: MailServer) -> Outcome {
        let target = server.shown();
        let host = server.host.clone();
        self.mail = Some(server);
        let on = self.send_to(ChannelKind::Email, target)?;
        Ok(Receipt::note(if on {
            format!(
                "Email goes out through {host}: alerts, and the links of invitations. Send a test to see that it arrives."
            )
        } else {
            format!(
                "Email goes out through {host}. For alerts it is still switched off; the links of invitations are sent."
            )
        }))
    }

    /// Refuses an address `name` cannot post to, and says which channel it
    /// is.
    pub fn check_address(&mut self, name: &str, address: &str) -> Result<ChannelKind, Refusal> {
        let channel = self.channel_mut(name)?;
        channel.check_given_here()?;
        let kind = channel
            .kind()
            .filter(|kind| *kind != ChannelKind::Email)
            .ok_or_else(|| {
                Refusal::new(
                    Why::Invalid,
                    format!("{name} needs an email server, not an address."),
                )
            })?;
        match address_problem(kind, address) {
            Some(problem) => Refusal::err(Why::Invalid, problem),
            None => Ok(kind),
        }
    }

    /// `kind` posts to `address` from now on, which is shown shortened.
    pub fn set_address(&mut self, kind: ChannelKind, address: &str) -> Outcome {
        let target = shown(address);
        let on = self.send_to(kind, target.clone())?;
        let name = kind.label();
        Ok(Receipt::note(if on {
            format!("{name} posts to {target}. Send a test to see that it arrives.")
        } else {
            format!("{name} posts to {target}, and is still switched off.")
        }))
    }

    /// Gives `kind` a target, and answers whether it is on: what was set up
    /// before stays as it was switched, a new one is on. Earlier results
    /// were for somewhere else.
    fn send_to(&mut self, kind: ChannelKind, target: String) -> Result<bool, Refusal> {
        let channel = self.channel_mut(kind.label())?;
        channel.on |= !channel.is_set_up();
        channel.target = target;
        channel.failing.clear();
        channel.tested = None;
        channel.test_failure.clear();
        Ok(channel.on)
    }

    /// Refuses to remove what is not set up, or was not set up here.
    pub fn check_channel_removal(&mut self, name: &str) -> Result<ChannelKind, Refusal> {
        let channel = self.channel_mut(name)?;
        channel.check_given_here()?;
        channel
            .kind()
            .filter(|_| channel.is_set_up())
            .ok_or_else(|| {
                Refusal::new(
                    Why::Refused,
                    format!("{name} is not set up, so there is nothing to remove."),
                )
            })
    }

    /// Forgets where `kind` goes.
    pub fn remove_channel(&mut self, kind: ChannelKind) -> Outcome {
        *self.channel_mut(kind.label())? = Channel {
            name: kind.label().to_owned(),
            ..Channel::default()
        };
        Ok(Receipt::note(if kind == ChannelKind::Email {
            self.mail = None;
            "Removed the email server and its password. Nobody is told by email any more, and whoever invites a person passes the link on themselves.".to_owned()
        } else {
            format!(
                "Removed {} and its address. Nothing is posted there any more.",
                kind.label()
            )
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server() -> MailServer {
        MailServer {
            host: "smtp.example.com".to_owned(),
            port: 587,
            security: Security::StartTls,
            user: "havn".to_owned(),
            from: "havn@example.com".to_owned(),
        }
    }

    #[test]
    fn an_address_is_shown_without_what_may_be_secret_in_it() {
        assert_eq!(
            shown("https://hooks.example.com/services/T0/B0/secret"),
            "hooks.example.com/…"
        );
        assert_eq!(shown("http://10.0.0.5:8080"), "10.0.0.5:8080");
        assert_eq!(shown("http://10.0.0.5:8080/"), "10.0.0.5:8080");
        assert_eq!(shown("https://me:pw@example.com?key=x"), "example.com/…");
    }

    #[test]
    fn a_chat_is_recognised_by_its_address() {
        let of = ChannelKind::of_address;
        assert_eq!(
            of("https://hooks.slack.com/services/T0/B0/x"),
            Some(ChannelKind::Slack)
        );
        for teams in [
            "https://acme.webhook.office.com/webhookb2/x",
            "https://prod-1.westeurope.logic.azure.com:443/workflows/x",
            "https://x.1.environment.api.powerplatform.com:443/powerautomate/x",
        ] {
            assert_eq!(of(teams), Some(ChannelKind::Teams), "{teams}");
        }
        assert_eq!(
            of("http://chat.local:8065/hooks/abcdefghijklmnopqrstuvwxyz"),
            Some(ChannelKind::Mattermost)
        );
        for unknown in [
            "https://nothooks.slack.com.example.com/services/x",
            "https://evilhooks.slack.com/x",
            "https://hooks.example.com/havn",
            "hooks.slack.com/services/x",
        ] {
            assert_eq!(of(unknown), None, "{unknown}");
        }
    }

    #[test]
    fn an_address_is_checked_for_the_channel_it_is_given_to() {
        let problem = |kind, address| address_problem(kind, address).unwrap_or_default();
        let slack = "https://hooks.slack.com/services/T0/B0/x";
        assert_eq!(problem(ChannelKind::Slack, slack), "");
        assert_eq!(
            problem(ChannelKind::Teams, slack),
            "That is an address of Slack. Set it up as Slack."
        );
        assert!(problem(ChannelKind::Slack, "").contains("such as https://hooks.slack.com"));
        assert!(problem(ChannelKind::Slack, "ftp://x").contains("must start with https://"));
        for bad in [
            "https://",
            "https:///x",
            "https://:80/x",
            "https://a b/x",
            "https://a/\r\nX: y",
        ] {
            assert_eq!(
                problem(ChannelKind::Webhook, bad),
                "That is not a web address.",
                "{bad:?}"
            );
        }
    }

    #[test]
    fn an_email_server_is_checked_part_by_part() {
        let at = |server: &MailServer, password: &str| {
            mail_server_problem(server, password, None).map(|(field, _)| field)
        };
        assert_eq!(at(&server(), "pw"), None);
        let with = |edit: fn(&mut MailServer)| {
            let mut server = server();
            edit(&mut server);
            server
        };
        for (edit, field) in [
            (
                (|s| s.host = String::new()) as fn(&mut MailServer),
                MailField::Host,
            ),
            (|s| s.host = "smtp://x".to_owned(), MailField::Host),
            (|s| s.host = "x:587".to_owned(), MailField::Host),
            (|s| s.port = 0, MailField::Port),
            (|s| s.user = String::new(), MailField::User),
            (|s| s.user = "a\nb".to_owned(), MailField::User),
            (|s| s.security = Security::Unencrypted, MailField::Security),
            (|s| s.from = String::new(), MailField::From),
            (
                |s| s.from = "havn@example.com\r\nBcc: x@example.com".to_owned(),
                MailField::From,
            ),
        ] {
            assert_eq!(at(&with(edit), "pw"), Some(field));
        }
        assert_eq!(at(&server(), ""), Some(MailField::Password));
        assert_eq!(at(&server(), "p\nw"), Some(MailField::Password));
        assert_eq!(at(&with(|s| s.user = String::new()), ""), None);
        let relay = with(|s| {
            s.user = String::new();
            s.security = Security::Unencrypted;
        });
        assert_eq!(at(&relay, ""), None);
    }

    #[test]
    fn a_kept_password_goes_to_the_server_it_was_given_for_and_no_other() {
        let current = server();
        let kept = |server: &MailServer| mail_server_problem(server, "", Some(&current)).is_none();
        assert!(kept(&MailServer {
            from: "other@example.com".to_owned(),
            ..server()
        }));
        assert!(!kept(&MailServer {
            host: "smtp.example.net".to_owned(),
            ..server()
        }));
        assert!(!kept(&MailServer {
            user: "someone".to_owned(),
            ..server()
        }));
    }

    #[test]
    fn a_channel_is_on_once_set_up_and_stays_off_when_it_was_switched_off() {
        let mut data = Data::default();
        data.list_channels();
        let slack = "https://hooks.slack.com/services/T0/B0/x";
        let kind = data.check_address("Slack", slack).unwrap();
        data.set_address(kind, slack).unwrap();
        assert!(data.channel_mut("Slack").unwrap().on);
        data.set_channel("Slack", false).unwrap();
        data.set_address(kind, "https://hooks.slack.com/services/T0/B0/y")
            .unwrap();
        assert!(!data.channel_mut("Slack").unwrap().on);

        let kind = data.check_channel_removal("Slack").unwrap();
        data.remove_channel(kind).unwrap();
        assert!(!data.channel_mut("Slack").unwrap().is_set_up());
        assert_eq!(
            data.check_channel_removal("Slack").unwrap_err().why,
            Why::Refused
        );
    }

    #[test]
    fn what_was_given_when_havn_started_is_not_changed_here() {
        let mut data = Data::default();
        data.list_channels();
        let webhook = data.channel_mut("Webhook").unwrap();
        webhook.target = "hooks.example.com/…".to_owned();
        webhook.at_start = true;
        let set = data.check_address("Webhook", "https://example.com/x");
        let removed = data.check_channel_removal("Webhook");
        for refusal in [set.unwrap_err(), removed.unwrap_err()] {
            assert!(
                refusal.message.contains("--alert-webhook"),
                "{}",
                refusal.message
            );
        }
    }
}

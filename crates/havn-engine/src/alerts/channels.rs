//! Where alerts go: the addresses and the password a person gave for each
//! channel, locked with the installation's key.
//!
//! What the page shows of a channel is on the snapshot; the secrets are
//! here and leave only with a message. The webhook can also be given when
//! Havn starts (`--alert-webhook`). That one counts for as long as it is
//! given, and what a person stored for the webhook waits until it is not.

use std::collections::BTreeMap;

use havn_ui_contract::data::alerts::Channel;
use havn_ui_contract::data::alerts::channels::{ChannelKind, MailServer, shown};
use havn_ui_contract::data::{Outcome, Refusal, Why};
use serde::{Deserialize, Serialize};

use crate::notify::MailAccount;
use crate::secrets::Sealed;
use crate::system::Relock;
use crate::world::World;

/// What the email server's password is locked for.
const PASSWORD: &str = "password of the email server";

/// What a channel's address is locked for.
fn context(kind: ChannelKind) -> String {
    format!("address of the channel {}", kind.label())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Address {
    sealed: Sealed,
    /// What may be seen of it.
    shown: String,
}

/// The channels' secrets.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Keep {
    addresses: BTreeMap<ChannelKind, Address>,
    /// `None` when the email server asks for no login.
    password: Option<Sealed>,
    /// How many targets each channel has had since Havn started, so that a
    /// late answer is not taken for one from the target it has now.
    #[serde(skip)]
    targets: BTreeMap<ChannelKind, u32>,
}

impl Keep {
    /// Which target `kind` has now.
    pub(super) fn target(&self, kind: ChannelKind) -> u32 {
        self.targets.get(&kind).copied().unwrap_or_default()
    }

    /// `kind` goes somewhere else from now on, or nowhere.
    fn moved(&mut self, kind: ChannelKind) {
        *self.targets.entry(kind).or_default() += 1;
    }

    pub(crate) fn holds_secrets(&self) -> bool {
        !self.addresses.is_empty() || self.password.is_some()
    }

    /// Every secret locked again by `relock`, to replace this; or the first
    /// one that did not open.
    pub(crate) fn relocked(&self, relock: &Relock<'_>) -> Result<Self, String> {
        let mut keep = self.clone();
        for (kind, address) in &mut keep.addresses {
            address.sealed = relock(&address.sealed, &context(*kind))
                .ok_or_else(|| format!("The address of {}", kind.label()))?;
        }
        if let Some(password) = &mut keep.password {
            *password = relock(password, PASSWORD)
                .ok_or_else(|| "The password of the email server".to_owned())?;
        }
        Ok(keep)
    }
}

/// The address `kind` was given when Havn started, if it was.
fn given_at_start(world: &World, kind: ChannelKind) -> Option<&str> {
    let webhook = world.setting.insight.webhook.as_deref();
    webhook.filter(|_| kind == ChannelKind::Webhook)
}

/// Lists every channel, each with where it goes now.
pub(super) fn list(world: &mut World) {
    world.data.alerts.list_channels();
    for kind in ChannelKind::ALL {
        let given = given_at_start(world, kind).map(shown);
        let at_start = given.is_some();
        let kept = &world.insight.alerts.channels;
        let target = given
            .or_else(|| kept.addresses.get(&kind).map(|kept| kept.shown.clone()))
            .or_else(|| {
                let mail = world.data.alerts.mail.as_ref();
                mail.filter(|_| kind == ChannelKind::Email)
                    .map(MailServer::shown)
            })
            .unwrap_or_default();
        let Ok(channel) = world.data.alerts.channel_mut(kind.label()) else {
            continue;
        };
        if channel.target != target {
            // A new target starts afresh: its old results were elsewhere.
            // One given for the first time is on, as it was asked for.
            *channel = Channel {
                name: kind.label().to_owned(),
                on: !target.is_empty(),
                target,
                ..Channel::default()
            };
        }
        channel.at_start = at_start;
    }
}

/// Why a stored secret cannot be used.
fn does_not_open(what: &str) -> String {
    format!("{what} does not unlock with Havn's key. Set the channel up again")
}

/// The address `kind` posts to, or why there is none.
pub(super) fn address(world: &World, kind: ChannelKind) -> Result<String, String> {
    if let Some(given) = given_at_start(world, kind) {
        return Ok(given.to_owned());
    }
    let kept = world.insight.alerts.channels.addresses.get(&kind);
    kept.and_then(|kept| world.unseal(&kept.sealed, &context(kind)))
        .ok_or_else(|| does_not_open("its address"))
}

/// The email server with its password, or why it cannot be used; `None`
/// while there is none.
pub(crate) fn mail_account(world: &World) -> Option<Result<MailAccount, String>> {
    let server = world.data.alerts.mail.clone()?;
    if server.user.is_empty() {
        let password = String::new();
        return Some(Ok(MailAccount { server, password }));
    }
    let password = world.insight.alerts.channels.password.as_ref();
    let password = password.and_then(|sealed| world.unseal(sealed, PASSWORD));
    Some(match password {
        Some(password) => Ok(MailAccount { server, password }),
        None => Err(does_not_open("the email server's password")),
    })
}

/// Locks a secret to be stored, or says that Havn cannot.
fn lock(world: &World, plain: &str, what: &str, context: &str) -> Result<Sealed, Refusal> {
    world.seal(plain, context).ok_or_else(|| {
        Refusal::new(
            Why::Failed,
            format!("Havn has no key loaded, so it cannot store {what}. Nothing was changed."),
        )
    })
}

pub(super) fn set_up_email(world: &mut World, server: MailServer, password: &str) -> Outcome {
    let alerts = &world.data.alerts;
    alerts.check_mail_server(&server, password)?;
    let password = if server.user.is_empty() {
        None
    } else if password.is_empty() {
        // Checked: it is for the same server and user as before.
        world.insight.alerts.channels.password.clone()
    } else {
        Some(lock(world, password, "a password", PASSWORD)?)
    };
    let done = world.data.alerts.set_up_mail(server)?;
    let book = &mut world.insight.alerts;
    book.channels.password = password;
    book.channels.moved(ChannelKind::Email);
    book.outbox.hurry(ChannelKind::Email);
    Ok(done)
}

pub(super) fn set_address(world: &mut World, name: &str, address: &str) -> Outcome {
    let address = address.trim();
    let kind = world.data.alerts.check_address(name, address)?;
    let sealed = lock(world, address, "an address", &context(kind))?;
    let done = world.data.alerts.set_address(kind, address)?;
    let shown = shown(address);
    let book = &mut world.insight.alerts;
    book.channels
        .addresses
        .insert(kind, Address { sealed, shown });
    book.channels.moved(kind);
    book.outbox.hurry(kind);
    Ok(done)
}

pub(super) fn remove(world: &mut World, name: &str) -> Outcome {
    let kind = world.data.alerts.check_channel_removal(name)?;
    let keep = &mut world.insight.alerts.channels;
    keep.addresses.remove(&kind);
    keep.moved(kind);
    if kind == ChannelKind::Email {
        keep.password = None;
    }
    world.data.alerts.remove_channel(kind)
}

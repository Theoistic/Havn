//! Sends what the engine asks to be sent: alerts and invitations by email,
//! alerts to chats and webhooks over HTTP.
//!
//! What goes wrong is said in words for a person, without the address or
//! the password: the page shows it, and both are secrets.

use std::time::Duration;

use havn_engine::Notifier;
use havn_engine::notify::{Mail, MailAccount, Sent};
use havn_ui_contract::data::alerts::channels::ChannelKind;

mod mail;
mod web;

/// How long a receiver gets for a whole message before the attempt counts
/// as failed.
const TIMEOUT: Duration = Duration::from_secs(10);
/// A mail server gets longer once it has the message: many look for spam
/// and viruses before they take it, and a message that is sent again
/// meanwhile arrives twice.
const MAIL: mail::Limits = mail::Limits {
    until_handed_over: TIMEOUT,
    until_taken: Duration::from_secs(120),
};

#[derive(Debug)]
pub struct Senders;

impl Notifier for Senders {
    fn post_json<'a>(&'a self, channel: ChannelKind, url: &'a str, body: &'a str) -> Sent<'a> {
        Box::pin(web::post_json(channel, url, body, TIMEOUT))
    }

    fn send_mail<'a>(&'a self, account: &'a MailAccount, mail: &'a Mail) -> Sent<'a> {
        Box::pin(mail::send(account, mail, &[], MAIL))
    }
}

//! Telling people: what the engine asks to be sent, and the boundary that
//! sends it.
//!
//! Like containers, messages are effects: `alerts` writes down a
//! [`Delivery`] and never waits; the [`crate::Engine`] hands it to a
//! [`Notifier`] after the step, and records how it went ([`Delivered`]) as
//! soon as that is known. Only what really went out, or really failed, is
//! ever recorded as told.
//!
//! The engine names no HTTP or mail library (`tools/arch-check`), so the
//! sender itself is plugged in by whoever builds the engine: the server
//! gives it one that talks to the outside, tests give it one that writes
//! down what it was asked to send.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use havn_ui_contract::data::alerts::channels::{ChannelKind, MailServer};

/// What a sender's answer is: delivered, or why not.
pub type Sent<'a> = Pin<Box<dyn Future<Output = Result<(), Failure>> + Send + 'a>>;

/// A sender that has not answered by then has failed. It should give up
/// sooner by itself, and say more about why. A mail server may take a minute
/// or two to look through a message before it takes it.
pub const LONGEST: Duration = Duration::from_secs(150);
/// The same while a person waits for the answer.
pub(crate) const LONGEST_WAITED_FOR: Duration = Duration::from_secs(30);

/// Why a message did not arrive: in words for a person, without a full stop
/// and without a secret, since a page shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    /// The channel does not work, so nobody is reached through it.
    Channel(String),
    /// The channel works, and this reader is not reached through it.
    Reader(String),
    /// The receiver has the message and did not say whether it took it, so
    /// it may have arrived.
    Unsure(String),
}

impl Failure {
    pub fn why(&self) -> &str {
        match self {
            Self::Channel(why) | Self::Reader(why) | Self::Unsure(why) => why,
        }
    }
}

/// Sends messages for the engine. Implementations must not panic and should
/// give up after a few seconds: a channel that hangs is a failing channel.
pub trait Notifier: Send + Sync + fmt::Debug {
    /// POSTs `body`, a JSON document, to `url`, where `channel` listens.
    /// Delivered means the receiver answered that it took it.
    fn post_json<'a>(&'a self, channel: ChannelKind, url: &'a str, body: &'a str) -> Sent<'a>;

    /// Hands `mail` to the server of `account`. Delivered means the server
    /// took it, for every address. It goes to the others when the server
    /// refuses one of them.
    fn send_mail<'a>(&'a self, account: &'a MailAccount, mail: &'a Mail) -> Sent<'a>;
}

/// The email server, with the password for it.
#[derive(Clone, PartialEq, Eq)]
pub struct MailAccount {
    pub server: MailServer,
    /// Empty when the server asks for no login.
    pub password: String,
}

impl fmt::Debug for MailAccount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MailAccount")
            .field("server", &self.server)
            .finish_non_exhaustive()
    }
}

/// An email, in plain text and as a page that says the same.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mail {
    pub to: Vec<String>,
    /// Unique to this message on this installation, and the same when it is
    /// sent again.
    pub id: String,
    pub subject: String,
    pub text: String,
    pub html: String,
}

/// What a delivery is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Errand {
    /// The letter with this number in the outbox.
    Letter(u64),
    Test,
}

/// What is sent, with all it takes to send it.
#[derive(Clone)]
pub(crate) enum Parcel {
    Post { url: String, body: String },
    Mail { account: MailAccount, mail: Mail },
}

impl fmt::Debug for Parcel {
    /// Without what is in it: an address to post to is a secret.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Post { .. } => "Post(..)",
            Self::Mail { .. } => "Mail(..)",
        })
    }
}

/// One message to be sent.
#[derive(Clone, Debug)]
pub(crate) struct Delivery {
    pub errand: Errand,
    pub channel: ChannelKind,
    /// Which of the targets the channel has had this goes to.
    pub target: u32,
    /// Or why it cannot even be tried.
    pub parcel: Result<Parcel, String>,
}

/// How a delivery went.
#[derive(Clone, Debug)]
pub(crate) struct Delivered {
    pub errand: Errand,
    pub channel: ChannelKind,
    /// The same as in the [`Delivery`].
    pub target: u32,
    /// Why it did not arrive, or `None` when it did.
    pub failure: Option<Failure>,
}

/// Sends `parcel` through `channel` with `notifier`, and gives up after
/// `longest`. Without a notifier every message fails, and says why.
pub(crate) async fn send(
    notifier: Option<&dyn Notifier>,
    channel: ChannelKind,
    parcel: &Parcel,
    longest: Duration,
) -> Result<(), Failure> {
    let Some(sender) = notifier else {
        let why = "this Havn was started without a way to send messages";
        return Err(Failure::Channel(why.to_owned()));
    };
    let sent = match parcel {
        Parcel::Post { url, body } => sender.post_json(channel, url, body),
        Parcel::Mail { account, mail } => sender.send_mail(account, mail),
    };
    tokio::time::timeout(longest, sent)
        .await
        .unwrap_or_else(|_| {
            let secs = longest.as_secs();
            Err(Failure::Unsure(format!(
                "there was no answer within {secs} seconds, so it may have arrived"
            )))
        })
}

pub(crate) async fn perform(notifier: Option<&dyn Notifier>, delivery: Delivery) -> Delivered {
    let sent = match &delivery.parcel {
        Ok(parcel) => send(notifier, delivery.channel, parcel, LONGEST).await,
        Err(why) => Err(Failure::Channel(why.clone())),
    };
    Delivered {
        errand: delivery.errand,
        channel: delivery.channel,
        target: delivery.target,
        failure: sent.err(),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[derive(Debug)]
    struct NeverAnswers;

    impl Notifier for NeverAnswers {
        fn post_json<'a>(&'a self, _: ChannelKind, _: &'a str, _: &'a str) -> Sent<'a> {
            Box::pin(std::future::pending())
        }

        fn send_mail<'a>(&'a self, _: &'a MailAccount, _: &'a Mail) -> Sent<'a> {
            Box::pin(std::future::pending())
        }
    }

    #[test]
    fn a_sender_without_an_answer_is_given_up_and_may_have_sent_it() {
        let tokio = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let parcel = Parcel::Post {
            url: "https://example.net/x".to_owned(),
            body: "{}".to_owned(),
        };
        let longest = Duration::from_secs(1);
        let sent = send(Some(&NeverAnswers), ChannelKind::Slack, &parcel, longest);
        assert_eq!(
            tokio.block_on(sent).unwrap_err(),
            Failure::Unsure(
                "there was no answer within 1 seconds, so it may have arrived".to_owned()
            )
        );
    }
}

//! Sending an invitation's link to the invited address.
//!
//! The link is a key to Havn and only its hash is kept, so the email cannot
//! wait in the outbox as an alert does: it is sent while whoever invited
//! waits for the answer, once, and the answer says how that went. The link
//! is in the answer either way.

use havn_ui_contract::data::admin::{Cmd, INVITATION_DAYS, Mailed};
use havn_ui_contract::data::alerts::channels::ChannelKind;
use havn_ui_contract::data::{Command, Outcome};

use crate::alerts::channels::mail_account;
use crate::alerts::messages::{Message, Sender, one_line};
use crate::engine::Engine;
use crate::notify::{self, Failure, LONGEST_WAITED_FOR, Parcel};
use crate::world::{Actor, World};

/// Whose link `command` makes, and whether it replaces an earlier one.
fn invited(command: &Command) -> Option<(String, bool)> {
    match command {
        Command::Admin(Cmd::Invite { email }) => Some((email.clone(), false)),
        Command::Admin(Cmd::ResendInvitation { email }) => Some((email.clone(), true)),
        _ => None,
    }
}

/// The email with `link` for `email`, or why there can be none; `None`
/// without an email server.
fn letter(world: &World, email: &str, link: &str) -> Option<Result<Parcel, String>> {
    let sender = Sender {
        installation: &world.data.cluster.name,
        origin: &world.setting.origin,
    };
    let invitations = &world.data.admin.invitations;
    let invitation = invitations.iter().find(|it| it.email == email)?;
    let clock = world.clock();
    let by = one_line(&invitation.by, 40);
    // Whoever has the address already is let back in, not invited.
    let (title, does) = match world.data.admin.name_at(email) {
        None => (
            format!("{by} invites you to Havn"),
            "Whoever accepts is an admin there. Open the link to set up a passkey and sign in.",
        ),
        Some(_) => (
            format!("{by} made you a link to sign in to Havn"),
            "You are an admin there already. Open the link to make another passkey and sign in. Your other passkeys stay.",
        ),
    };
    let message = Message {
        title,
        lines: vec![
            format!(
                "Havn runs the apps of {}. {does}",
                one_line(sender.installation, 200)
            ),
            format!(
                "The link works once, for {INVITATION_DAYS} days, until {} ({}). It is yours alone: do not pass it on.",
                clock.stamp(invitation.expires),
                clock.zone.label()
            ),
        ],
        link: link.to_owned(),
    };
    let id = format!("{}.invitation", invitation.sent.as_millis());
    let why = "If you did not expect this, do nothing. The link then stops working by itself.";
    let mail = message.mail(vec![email.to_owned()], id, why, sender);
    Some(mail_account(world)?.map(|account| Parcel::Mail { account, mail }))
}

impl Engine {
    /// Carries out `command` like [`Engine::execute`], and answers once
    /// everything the answer speaks of is done: the link of an invitation
    /// has been sent by email, or could not be.
    pub async fn answer(&self, actor: &Actor, command: Command) -> Outcome {
        let invited = invited(&command);
        let mut receipt = self.execute(actor, command)?;
        if let (Some((email, again)), Some(link)) = (invited, &receipt.value) {
            let letter = letter(&self.world(), &email, link);
            let mailed = match letter {
                None => Mailed::NoServer,
                Some(Err(why)) => Mailed::Failed(why),
                Some(Ok(parcel)) => {
                    let notifier = self.inner.config.notifier.as_deref();
                    let longest = LONGEST_WAITED_FOR;
                    match notify::send(notifier, ChannelKind::Email, &parcel, longest).await {
                        Ok(()) => Mailed::Sent,
                        Err(Failure::Unsure(why)) => Mailed::Unsure(why),
                        Err(failure) => Mailed::Failed(failure.why().to_owned()),
                    }
                }
            };
            receipt.note = Some(mailed.note(&email, again));
        }
        Ok(receipt)
    }
}

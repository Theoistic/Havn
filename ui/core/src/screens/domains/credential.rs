//! The DNS provider's credential that wildcards are proven with: how it
//! stands, the form to set it and the question before it is forgotten. An
//! app's page and the page about Havn both have it.

use super::{Asking, Msg, State};
use crate::data::Command;
use crate::data::config::{
    Cert, Cmd, DNS_PROVIDERS, DnsCredential, HAVN, ROUTE_53, check_dns_credential,
    dns_credential_help,
};
use crate::kit::{Button, Card, Dialog, Field, FieldKind, Form, Text, Tone, facts, text};
use crate::ui::{Cx, View};

#[derive(Clone, Debug, PartialEq)]
pub struct CredentialDraft {
    /// The app, or [`HAVN`].
    pub owner: String,
    pub provider: String,
    pub token: String,
}

impl CredentialDraft {
    /// An empty one, for the provider that `known` is with.
    pub(super) fn new(owner: String, known: &DnsCredential) -> Self {
        Self {
            owner,
            provider: known.provider().unwrap_or(DNS_PROVIDERS[0]).to_owned(),
            token: String::new(),
        }
    }

    pub(super) fn save(&self, cx: &mut Cx) {
        if check_dns_credential(&self.provider, &self.token).is_ok() {
            cx.send(Cmd::SetDnsCredential {
                app: self.owner.clone(),
                provider: self.provider.clone(),
                token: self.token.trim().to_owned(),
            });
        }
    }
}

/// How the credential stands, in a line.
fn status(dns: &DnsCredential, v: &View) -> Text {
    match dns {
        DnsCredential::None => Text::new().muted("None set"),
        DnsCredential::Checking {
            provider,
            failing: None,
        } => Text::new().toned(Tone::Info, format!("{provider}: being tried.")),
        DnsCredential::Checking {
            provider,
            failing: Some(failing),
        } => Text::new()
            .toned(Tone::Warn, format!("{provider}: not tried yet. "))
            .and(format!(
                "{}. Havn asks again at {}.",
                failing.reason,
                v.at(failing.next_try)
            )),
        DnsCredential::Accepted { provider, .. } => {
            Text::new().toned(Tone::Good, format!("{provider}: accepted"))
        }
        DnsCredential::Rejected { provider, reason } => Text::new()
            .toned(Tone::Bad, format!("{provider}: rejected. "))
            .and(format!("{reason}.")),
    }
}

/// Adds the credential of `owner` to `card`: how it stands, the buttons
/// and the form. `useless` says why setting one would do nothing.
pub(super) fn add_to(
    card: Card,
    owner: &str,
    useless: Option<String>,
    state: &State,
    v: &View,
) -> Card {
    let dns = v.data.config.dns_of(owner);
    let draft = state
        .credential
        .as_ref()
        .filter(|draft| draft.owner == owner);
    let set = Button::new(
        if *dns == DnsCredential::None {
            "Set the credential"
        } else {
            "Replace the credential"
        },
        Msg::Credential {
            app: owner.to_owned(),
        },
    )
    .unless(draft.is_some(), "The form is open below.");
    let mut card = card.action(match useless {
        Some(why) => set.unless(true, why),
        None => set,
    });
    if *dns != DnsCredential::None {
        card = card.action(Button::new(
            "Remove the credential",
            Msg::AskForget {
                app: owner.to_owned(),
            },
        ));
    }
    let mut known = vec![("DNS credential", status(dns, v))];
    if dns.is_accepted() && !dns.last().is_accepted() {
        known.push((
            "The one set since",
            status(dns.last(), v).muted(" The one above stays in use."),
        ));
    }
    card = card.with(facts(known));
    match draft {
        Some(draft) => card.with(form(draft, v)),
        None => card,
    }
}

fn form(draft: &CredentialDraft, v: &View) -> Form {
    let sending = v.sending(|command| {
        matches!(command, Command::Config(Cmd::SetDnsCredential { app, .. }) if *app == draft.owner)
    });
    let empty = draft.token.trim().is_empty();
    let problem = check_dns_credential(&draft.provider, &draft.token)
        .err()
        .filter(|_| !empty)
        .map(|refusal| refusal.message);
    Form {
        fields: vec![
            Field::new("DNS provider", draft.provider.clone(), |typed| {
                Msg::Provider(typed).into()
            })
            .select(DNS_PROVIDERS.iter().map(|provider| (*provider, *provider))),
            Field::new(
                if draft.provider == ROUTE_53 {
                    "Access key"
                } else {
                    "API token"
                },
                draft.token.clone(),
                |typed| Msg::Token(typed).into(),
            )
            .kind(FieldKind::Secret)
            .help(dns_credential_help(&draft.provider))
            .error(problem.clone()),
        ],
        submit: Button::send("Save credential", Msg::SaveCredential)
            .primary()
            .busy_if(sending)
            .unless(empty, "Paste the provider's API token first.")
            .unless(problem.is_some(), "Fix the credential first."),
        cancel: Some(Button::new("Cancel", Msg::CancelCredential).quiet()),
        note: Some(text(
            "Give it the right to edit DNS records of the zone, and nothing more. Havn tries it at once and says here whether the provider took it. One that is in use already stays in use until then. It is stored encrypted and never shown again.",
        )),
    }
}

/// The question before the credential of `owner` is forgotten, when that
/// is what is asked.
pub(super) fn dialog(state: &State, owner: &str, v: &View) -> Option<Dialog> {
    let (asked, Asking::Forget) = state.asking.as_ref()? else {
        return None;
    };
    let config = &v.data.config;
    let provider = config.dns_of(owner).provider().filter(|_| asked == owner)?;
    let wildcards: Vec<String> = config
        .domains()
        .filter(|domain| domain.is_wildcard() && config.owner_of(&domain.host) == Some(owner))
        .filter_map(|domain| match domain.cert {
            Cert::LetsEncrypt { expires, .. } => {
                Some(format!("{} until {}", domain.host, v.clock().date(expires)))
            }
            _ => None,
        })
        .collect();
    let takeovers: Vec<&str> = config
        .domains()
        .filter(|domain| domain.is_wildcard() && domain.switching)
        .filter(|domain| config.owner_of(&domain.host) == Some(owner))
        .map(|domain| domain.host.as_str())
        .collect();
    let mut certificates = if wildcards.is_empty() {
        "None was got with it.".to_owned()
    } else if owner == HAVN {
        format!(
            "Stays in use: {}. Meanwhile every app gets a certificate of its own for its default address, where Havn can get one.",
            wildcards.join(", ")
        )
    } else {
        format!(
            "Stay in use and are not renewed: {}. After that browsers warn visitors away.",
            wildcards.join(", ")
        )
    };
    if !takeovers.is_empty() {
        certificates += &format!(
            " Let's Encrypt takes over from the ones you uploaded only once another credential is set: {}.",
            takeovers.join(", ")
        );
    }
    Some(Dialog {
        title: format!("Remove the {provider} credential?"),
        body: vec![facts([
            (
                "At once",
                text("Havn forgets it. Wildcards can no longer be proven or renewed."),
            ),
            ("Certificates", text(certificates)),
            (
                "At the provider",
                text(format!(
                    "It keeps working there: delete it at {provider} too if nothing else uses it."
                )),
            ),
            ("To put it back", text("Set it again, here.")),
        ])],
        confirm: Button::send("Remove credential", Msg::Yes).danger(),
        cancel: Button::new("Cancel", Msg::No),
    })
}

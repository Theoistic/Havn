//! An app's domains and their certificates.

use havn_types::Timestamp;

use crate::clock;
use crate::data::alerts::RuleKind;
use crate::data::apps::App;
use crate::data::config::{
    AppConfig, Cert, Cmd, DNS_PROVIDERS, DnsCredential, Domain, DomainState, EXPIRY_WARNING_DAYS,
    HAVN, clean_host, default_address, host_problem,
};
use crate::data::{Command, Outcome};
use crate::kit::{
    Block, Button, Card, Cell, Chip, Dialog, Empty, Field, FieldKind, Form, Notice, Page, Row,
    Switch, Table, Text, Tone, facts, text,
};
use crate::route::{AppTab, Route};
use crate::ui::{Cx, View};

mod addresses;
mod credential;

pub(super) use addresses::{own_addresses, own_dialog};
pub use credential::CredentialDraft;

#[derive(Clone, Debug, PartialEq)]
pub enum Asking {
    Remove(String),
    LetsEncrypt(String),
    /// A new certificate in place of a good one.
    Renew(String),
    /// Forget the DNS credential.
    Forget,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RedirectDraft {
    pub app: String,
    pub from: String,
    pub to: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct UploadDraft {
    pub app: String,
    pub host: String,
    pub certificate: String,
    pub key: String,
    /// What the server found wrong with it.
    pub refused: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct State {
    /// The app and what is typed into "add a domain".
    pub adding: Option<(String, String)>,
    /// Why the server did not take the domain.
    pub refused: Option<String>,
    pub redirect: Option<RedirectDraft>,
    pub credential: Option<CredentialDraft>,
    pub upload: Option<UploadDraft>,
    /// The app a question is about, or [`HAVN`], and the question.
    pub asking: Option<(String, Asking)>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    Add {
        app: String,
    },
    Host(String),
    SaveDomain,
    CancelAdd,
    Check {
        app: String,
        host: String,
    },
    Renew {
        app: String,
        host: String,
    },
    /// A message for each question rather than one carrying it: it keeps
    /// every message, and with it every button, small.
    AskRemove {
        app: String,
        host: String,
    },
    AskRenew {
        app: String,
        host: String,
    },
    AskLetsEncrypt {
        app: String,
        host: String,
    },
    Yes,
    No,
    Redirect {
        app: String,
    },
    From(String),
    To(String),
    SaveRedirect,
    CancelRedirect,
    RemoveRedirect {
        app: String,
        from: String,
    },
    /// About the DNS credential of an app, or of [`HAVN`].
    Credential {
        app: String,
    },
    Provider(String),
    Token(String),
    SaveCredential,
    CancelCredential,
    AskForget {
        app: String,
    },
    ToHttps {
        app: String,
        host: String,
        on: bool,
    },
    Upload {
        app: String,
        host: String,
    },
    UploadHost(String),
    Certificate(String),
    Key(String),
    SaveUpload,
    CancelUpload,
}

/// Why `typed` cannot be added to `app` as a domain. Empty is no problem
/// yet: nothing is called out before something is typed.
fn add_problem(typed: &str, app: &str, data: &crate::data::Snapshot) -> Option<String> {
    let host = clean_host(typed);
    if host.is_empty() {
        return None;
    }
    if let Some(problem) = host_problem(&host, &data.system.installation.suffix) {
        return Some(problem);
    }
    data.config.owner_of(&host).map(|owner| {
        if owner == app {
            format!("{host} is already a domain of this app.")
        } else {
            format!("{host} belongs to {owner}. Remove it there first.")
        }
    })
}

/// The domains a redirect can start at and end at, and the pair that is
/// chosen: the draft's if it is still possible, else the first that is.
struct RedirectChoices {
    froms: Vec<String>,
    tos: Vec<String>,
    from: String,
    to: String,
}

fn redirect_choices(
    config: &AppConfig,
    suffix: &str,
    draft: Option<&RedirectDraft>,
) -> Option<RedirectChoices> {
    let source = |host: &str| config.redirect_from(host).is_some();
    let target = |host: &str| config.redirects.iter().any(|redirect| redirect.to == host);
    // No chains: what is redirected to cannot itself redirect.
    let froms: Vec<String> = config
        .domains
        .iter()
        .map(|domain| domain.host.clone())
        .filter(|host| !source(host) && !target(host))
        .collect();
    let from = draft
        .map(|draft| draft.from.clone())
        .filter(|from| froms.contains(from))
        .or_else(|| froms.first().cloned())?;
    let mut tos: Vec<String> = config
        .domains
        .iter()
        .filter(|domain| !domain.is_wildcard())
        .map(|domain| domain.host.clone())
        .filter(|host| *host != from && !source(host))
        .collect();
    tos.push(default_address(&config.app, suffix));
    let to = draft
        .map(|draft| draft.to.clone())
        .filter(|to| tos.contains(to))
        .unwrap_or_else(|| tos[0].clone());
    Some(RedirectChoices {
        froms,
        tos,
        from,
        to,
    })
}

/// The domain an upload is for: the draft's if it still exists, else the first.
fn upload_host(config: &AppConfig, draft: &UploadDraft) -> Option<String> {
    config
        .domain(&draft.host)
        .or_else(|| config.domains.first())
        .map(|domain| domain.host.clone())
}

fn pem_problem(text: &str, marker: &str, what: &str) -> Option<String> {
    (!text.trim().is_empty() && !text.contains(marker))
        .then(|| format!("This does not look like {what} in PEM form: it starts with a line like -----BEGIN {marker}"))
}

const CERTIFICATE_MARKER: &str = "CERTIFICATE-----";
const KEY_MARKER: &str = "PRIVATE KEY-----";

pub fn update(state: &mut State, msg: Msg, cx: &mut Cx) {
    match msg {
        Msg::Add { app } => {
            state.adding = Some((app, String::new()));
            state.refused = None;
        }
        Msg::Host(typed) => {
            if let Some((_, host)) = &mut state.adding {
                *host = typed;
                state.refused = None;
            }
        }
        Msg::SaveDomain => {
            if let Some((app, typed)) = &state.adding {
                let host = clean_host(typed);
                if !host.is_empty() && add_problem(typed, app, cx.data).is_none() {
                    cx.send(Cmd::AddDomain {
                        app: app.clone(),
                        host,
                    });
                }
            }
        }
        Msg::CancelAdd => {
            state.adding = None;
            state.refused = None;
        }
        Msg::Check { app, host } => cx.send(Cmd::CheckDomain { app, host }),
        Msg::Renew { app, host } => cx.send(Cmd::Renew { app, host }),
        Msg::ToHttps { app, host, on } => cx.send(Cmd::SetToHttps { app, host, on }),
        Msg::AskRemove { app, host } => state.asking = Some((app, Asking::Remove(host))),
        Msg::AskRenew { app, host } => state.asking = Some((app, Asking::Renew(host))),
        Msg::AskLetsEncrypt { app, host } => {
            state.asking = Some((app, Asking::LetsEncrypt(host)));
        }
        Msg::No => state.asking = None,
        Msg::Yes => {
            if let Some((app, what)) = state.asking.take() {
                cx.send(match what {
                    Asking::Remove(host) => Cmd::RemoveDomain { app, host },
                    Asking::LetsEncrypt(host) => Cmd::UseLetsEncrypt { app, host },
                    Asking::Renew(host) => Cmd::Renew { app, host },
                    Asking::Forget => Cmd::RemoveDnsCredential { app },
                });
            }
        }
        Msg::Redirect { app } => {
            state.redirect = Some(RedirectDraft {
                app,
                ..RedirectDraft::default()
            });
        }
        Msg::From(from) => {
            if let Some(draft) = &mut state.redirect {
                draft.from = from;
            }
        }
        Msg::To(to) => {
            if let Some(draft) = &mut state.redirect {
                draft.to = to;
            }
        }
        Msg::SaveRedirect => {
            if let Some(draft) = &state.redirect {
                let config = cx.data.config.get(&draft.app);
                if let Some(choices) =
                    redirect_choices(&config, &cx.data.system.installation.suffix, Some(draft))
                {
                    cx.send(Cmd::AddRedirect {
                        app: draft.app.clone(),
                        from: choices.from,
                        to: choices.to,
                    });
                }
            }
        }
        Msg::CancelRedirect => state.redirect = None,
        Msg::RemoveRedirect { app, from } => cx.send(Cmd::RemoveRedirect { app, from }),
        Msg::Credential { app } => {
            let known = cx.data.config.dns_of(&app);
            state.credential = Some(CredentialDraft::new(app.clone(), known));
        }
        Msg::AskForget { app } => state.asking = Some((app, Asking::Forget)),
        Msg::Provider(provider) => {
            if let Some(draft) = &mut state.credential
                && DNS_PROVIDERS.contains(&provider.as_str())
            {
                draft.provider = provider;
            }
        }
        Msg::Token(token) => {
            if let Some(draft) = &mut state.credential {
                draft.token = token;
            }
        }
        Msg::SaveCredential => {
            if let Some(draft) = &state.credential {
                draft.save(cx);
            }
        }
        Msg::CancelCredential => state.credential = None,
        Msg::Upload { app, host } => {
            state.upload = Some(UploadDraft {
                app,
                host,
                ..UploadDraft::default()
            });
        }
        Msg::UploadHost(host) => {
            if let Some(draft) = &mut state.upload {
                draft.host = host;
                draft.refused = None;
            }
        }
        Msg::Certificate(pasted) => {
            if let Some(draft) = &mut state.upload {
                draft.certificate = pasted;
                draft.refused = None;
            }
        }
        Msg::Key(pasted) => {
            if let Some(draft) = &mut state.upload {
                draft.key = pasted;
                draft.refused = None;
            }
        }
        Msg::SaveUpload => {
            if let Some(draft) = &state.upload {
                let config = cx.data.config.get(&draft.app);
                let ready = draft.certificate.contains(CERTIFICATE_MARKER)
                    && draft.key.contains(KEY_MARKER);
                if let Some(host) = upload_host(&config, draft)
                    && ready
                {
                    cx.send(Cmd::UploadCertificate {
                        app: draft.app.clone(),
                        host,
                        certificate: draft.certificate.clone(),
                        key: draft.key.clone(),
                    });
                }
            }
        }
        Msg::CancelUpload => state.upload = None,
    }
}

pub fn done(state: &mut State, command: &Command, outcome: &Outcome, _cx: &mut Cx) {
    let Command::Config(command) = command else {
        return;
    };
    match (command, outcome) {
        (Cmd::AddDomain { .. }, Ok(_)) => {
            state.adding = None;
            state.refused = None;
        }
        (Cmd::AddDomain { .. }, Err(refusal)) => state.refused = Some(refusal.message.clone()),
        (Cmd::AddRedirect { .. }, Ok(_)) => state.redirect = None,
        (Cmd::SetDnsCredential { .. }, Ok(_)) => state.credential = None,
        (Cmd::UploadCertificate { .. }, Ok(_)) => state.upload = None,
        (Cmd::UploadCertificate { .. }, Err(refusal)) => {
            if let Some(draft) = &mut state.upload {
                draft.refused = Some(refusal.message.clone());
            }
        }
        _ => {}
    }
}

fn days_left(v: &View, until: Timestamp) -> i64 {
    (until.as_millis() - v.now().as_millis()).div_euclid(86_400_000)
}

fn in_days(days: i64) -> String {
    match days {
        0 => "today".to_owned(),
        1 => "in 1 day".to_owned(),
        days => format!("in {days} days"),
    }
}

/// How a domain stands: the chip in its row, and what to say and offer
/// when something is not right with it.
fn standing(domain: &Domain, app: &str, config: &AppConfig, v: &View) -> (Chip, Option<Notice>) {
    let host = domain.host.as_str();
    let limited = v
        .data
        .config
        .rate_limited_until
        .filter(|until| *until > v.now());
    let name = || Text::new().mono(host);
    let check = |label: &str| {
        let asking = v.sending(|command| {
            matches!(command, Command::Config(Cmd::CheckDomain { app: a, host: h }) if a == app && h == host)
        });
        Button::send(
            label,
            Msg::Check {
                app: app.to_owned(),
                host: host.to_owned(),
            },
        )
        .busy_if(asking)
    };
    match &domain.state {
        DomainState::CheckingDns { .. } => (
            Chip::new(Tone::Info, "Checking DNS"),
            Some(Notice::new(
                Tone::Info,
                name()
                    .and(": looking whether it points here. It needs an A record with the value ")
                    .mono(v.data.system.installation.address.clone())
                    .and(if v.data.capabilities.server {
                        ". Havn looks every minute."
                    } else {
                        ". This takes a few seconds."
                    }),
            )),
        ),
        DomainState::PointsElsewhere { found, checked } => (
            Chip::new(Tone::Warn, "Points elsewhere"),
            Some(
                Notice::new(
                    Tone::Warn,
                    name()
                        .and(" answers with ")
                        .mono(found.clone())
                        .and(format!(
                            " (looked {}). Every address it has must be this server's, ",
                            v.ago(*checked)
                        ))
                        .mono(v.data.system.installation.address.clone())
                        .and(". Until its DNS records are changed, visitors of that name may not arrive here and it gets no certificate."),
                )
                .action(check("Check now")),
            ),
        ),
        DomainState::NeedsCredential => match v.data.config.dns_of(app) {
            DnsCredential::Checking { provider, failing: None } => (
                Chip::new(Tone::Info, "Trying the DNS credential"),
                Some(Notice::new(
                    Tone::Info,
                    name().and(format!(" waits for {provider} to say whether its credential is good.")),
                )),
            ),
            DnsCredential::Checking { provider, failing: Some(failing) } => (
                Chip::new(Tone::Warn, "DNS credential not tried"),
                Some(Notice::new(
                    Tone::Warn,
                    name().and(format!(
                        " cannot be proven yet. {provider} did not say whether the credential is good: {}. Havn asks again at {}.",
                        failing.reason,
                        v.at(failing.next_try),
                    )),
                )),
            ),
            _ => (
                Chip::new(Tone::Warn, "Needs a DNS credential"),
                Some(Notice::new(
                    Tone::Warn,
                    name().and(
                        " is a wildcard. A wildcard cannot be proven by a web request, only through the DNS provider. Set a credential under Wildcard domains, or upload a certificate of your own.",
                    ),
                )),
            ),
        },
        DomainState::CredentialRejected => {
            let why = match v.data.config.dns_of(app) {
                DnsCredential::Rejected { provider, reason } => format!("{provider} rejected the credential: {reason}."),
                _ => "The DNS provider rejected the credential.".to_owned(),
            };
            (
                Chip::new(Tone::Bad, "DNS credential rejected"),
                Some(Notice::new(
                    Tone::Bad,
                    name().and(format!(" cannot be proven. {why} It stays without a certificate until a credential works.")),
                )),
            )
        }
        DomainState::Issuing { .. } => match limited {
            Some(until) => (
                Chip::new(Tone::Warn, "Waiting for Let's Encrypt"),
                Some(Notice::new(
                    Tone::Warn,
                    name().and(format!(
                        " is ready, but Let's Encrypt is not issuing until {}. Havn asks again then.",
                        v.clock().time(until)
                    )),
                )),
            ),
            None => match &domain.state {
                DomainState::Issuing {
                    failing: Some(failing), ..
                } => {
                    let mut notice = Notice::new(
                        Tone::Warn,
                        name().and(format!(
                            " has no certificate yet. The last attempt failed: {}. Havn tries again at {}, waiting longer after each failure.",
                            failing.reason,
                            v.at(failing.next_try),
                        )),
                    )
                    .action(renew_button("Try now", app, host, v));
                    // The upload form is on an app's page, for its domains.
                    if config.domain(host).is_some() {
                        notice = notice.action(Button::new(
                            "Upload a certificate",
                            Msg::Upload {
                                app: app.to_owned(),
                                host: host.to_owned(),
                            },
                        ));
                    }
                    (Chip::new(Tone::Warn, "No certificate yet"), Some(notice))
                }
                _ => (Chip::new(Tone::Info, "Getting a certificate"), None),
            },
        },
        DomainState::Serving => serving(domain, app, config, v),
        // Its row says that the wildcard serves it.
        DomainState::Covered => (Chip::new(Tone::Good, "Covered"), None),
    }
}

fn serving(domain: &Domain, app: &str, config: &AppConfig, v: &View) -> (Chip, Option<Notice>) {
    let host = domain.host.as_str();
    let name = || Text::new().mono(host);
    let left = domain.cert.expires().map(|until| days_left(v, until));
    let unproven = v.data.config.unproven(domain);
    if left.is_some_and(|left| left < 0) {
        let mut why = name().and(
            ": its certificate has ended. Browsers show visitors a warning instead of the page.",
        );
        if let Some(unproven) = &unproven {
            why = why.and(format!(" It was not renewed: {unproven}."));
        } else if let Some(failing) = domain.last_failure() {
            why = why.and(format!(
                " The last attempt to get a new one failed: {}. Havn keeps trying, next at {}.",
                failing.reason,
                v.at(failing.next_try),
            ));
        }
        let mut notice = Notice::new(Tone::Bad, why);
        if unproven.is_none()
            && (domain.switching || matches!(domain.cert, Cert::LetsEncrypt { .. }))
        {
            notice = notice.action(renew_button("Try now", app, host, v));
        }
        return (Chip::new(Tone::Bad, "Certificate expired"), Some(notice));
    }
    if let (Some(why), Cert::Own { expires, .. }) = (&unproven, &domain.cert) {
        return (
            Chip::new(Tone::Warn, "Takeover waiting"),
            Some(Notice::new(
                Tone::Warn,
                name().and(format!(
                    ": Let's Encrypt was asked to take over and cannot: {why}. Set one that works under Wildcard domains, and it does. The certificate you uploaded stays in use; it ends {}, on {}.",
                    in_days(days_left(v, *expires)),
                    v.clock().date(*expires),
                )),
            )),
        );
    }
    if let (Some(why), Some(expires)) = (unproven, domain.cert.expires()) {
        let ends = format!(
            ": its certificate is not renewed: {why}. It ends {}, on {}",
            in_days(days_left(v, expires)),
            v.clock().date(expires)
        );
        return (
            Chip::new(Tone::Warn, "Not renewed"),
            Some(Notice::new(
                Tone::Warn,
                name().and(ends).and(if app == HAVN {
                    ", or as soon as every app has one of its own for its default address."
                } else {
                    "; after that browsers warn visitors away. Set a credential under Wildcard domains."
                }),
            )),
        );
    }
    if let (Cert::Own { expires, .. }, Some(failing)) = (&domain.cert, &domain.switch_failing) {
        return (
            Chip::new(Tone::Warn, "Takeover failing"),
            Some(
                Notice::new(
                    Tone::Warn,
                    name().and(format!(
                        ": Let's Encrypt could not take over yet. The last attempt failed: {}. Havn tries again at {}, waiting longer after each failure. The certificate you uploaded stays in use; it ends {}, on {}.",
                        failing.reason,
                        v.at(failing.next_try),
                        in_days(days_left(v, *expires)),
                        v.clock().date(*expires),
                    )),
                )
                .action(renew_button("Try now", app, host, v)),
            ),
        );
    }
    match &domain.cert {
        Cert::LetsEncrypt {
            expires,
            failing: Some(failing),
        } => (
            Chip::new(Tone::Warn, "Renewal failing"),
            Some(
                Notice::new(
                    Tone::Warn,
                    name().and(format!(
                        ": its certificate cannot be renewed, for {} now. It ends {}, on {}; after that browsers warn visitors away. The last attempt failed: {}. Havn keeps trying, next at {}.",
                        clock::span(v.now().duration_since(failing.since).as_secs()),
                        in_days(days_left(v, *expires)),
                        v.clock().date(*expires),
                        failing.reason,
                        v.at(failing.next_try),
                    )),
                )
                .action(renew_button("Try now", app, host, v)),
            ),
        ),
        Cert::Own { expires, .. } if days_left(v, *expires) < EXPIRY_WARNING_DAYS && domain.switching => (
            Chip::new(Tone::Warn, format!("Certificate ends {}", in_days(days_left(v, *expires)))),
            Some(Notice::new(
                Tone::Warn,
                name().and(format!(
                    ": the certificate you uploaded ends {}, on {}. Let's Encrypt was asked to take over, and Havn is still trying.",
                    in_days(days_left(v, *expires)),
                    v.clock().date(*expires)
                )),
            )),
        ),
        Cert::Own { expires, .. } if days_left(v, *expires) < EXPIRY_WARNING_DAYS => (
            Chip::new(Tone::Warn, format!("Certificate ends {}", in_days(days_left(v, *expires)))),
            Some(
                Notice::new(
                    Tone::Warn,
                    name().and(format!(
                        ": the certificate you uploaded ends {}, on {}. Havn does not renew it.",
                        in_days(days_left(v, *expires)),
                        v.clock().date(*expires)
                    )),
                )
                .action(Button::new(
                    "Upload a new one",
                    Msg::Upload {
                        app: app.to_owned(),
                        host: host.to_owned(),
                    },
                ))
                .action(
                    Button::new(
                        "Let Let's Encrypt take over",
                        Msg::AskLetsEncrypt {
                            app: app.to_owned(),
                            host: host.to_owned(),
                        },
                    )
                    .unless(cannot_take_over(domain, app, v), NO_CREDENTIAL),
                ),
            ),
        ),
        _ if v.data.capabilities.server && !v.data.capabilities.proxy => (Chip::new(Tone::Quiet, "Proxy off"), None),
        _ => match config.redirect_from(host) {
            Some(redirect) => (Chip::new(Tone::Info, format!("Redirects to {}", redirect.to)), None),
            None if v.data.capabilities.server => (v.data.app(app).map_or_else(|| Chip::new(Tone::Quiet, "Routing unknown"), |app| routing_status(app, v)), None),
            None => (Chip::new(Tone::Good, "Serving"), None),
        },
    }
}

const NO_CREDENTIAL: &str =
    "A wildcard can only be proven through the DNS provider. Set the DNS credential first.";

/// Whether Let's Encrypt cannot take over `domain` of `app`, for want of a
/// DNS credential.
fn cannot_take_over(domain: &Domain, app: &str, v: &View) -> bool {
    domain.is_wildcard() && !v.data.config.dns_of(app).is_accepted()
}

/// Asks for the domain's certificate again now.
fn renew_button(label: &str, app: &str, host: &str, v: &View) -> Button {
    Button::send(
        label,
        Msg::Renew {
            app: app.to_owned(),
            host: host.to_owned(),
        },
    )
    .busy_if(is_renewing(app, host, v))
}

fn is_renewing(app: &str, host: &str, v: &View) -> bool {
    v.sending(|command| {
        matches!(command, Command::Config(Cmd::Renew { app: a, host: h }) if a == app && h == host)
    })
}

/// Offers another certificate where a good one from Let's Encrypt is served.
/// Where it has ended or cannot be renewed, the notice about that says what
/// to do.
fn new_certificate_button(domain: &Domain, app: &str, v: &View) -> Option<Button> {
    let is_good = domain.is_certified(v.now())
        && matches!(domain.cert, Cert::LetsEncrypt { failing: None, .. });
    let config = &v.data.config;
    if !is_good || !v.data.capabilities.proxy || config.unproven(domain).is_some() {
        return None;
    }
    let host = &domain.host;
    let limited = config
        .rate_limited_until
        .is_some_and(|until| until > v.now());
    let button = Button::new(
        "Get a new certificate",
        Msg::AskRenew {
            app: app.to_owned(),
            host: host.clone(),
        },
    );
    Some(
        button
            .busy_if(is_renewing(app, host, v))
            .unless(limited, "Let's Encrypt is not issuing certificates now."),
    )
}

/// `until 9 Mar (in 80 days)`.
fn renewed_until(expires: Timestamp, v: &View) -> String {
    format!(
        "until {} ({})",
        v.clock().date(expires),
        in_days(days_left(v, expires))
    )
}

fn certificate(domain: &Domain, v: &View) -> Cell {
    let until = |expires| renewed_until(expires, v);
    let mut lines = match &domain.cert {
        Cert::None => vec![Text::new().muted("none yet")],
        Cert::LetsEncrypt { expires, .. } => {
            vec![
                text(if v.data.config.unproven(domain).is_some() {
                    "Let's Encrypt, not renewed"
                } else {
                    "Let's Encrypt, renewed by Havn"
                }),
                Text::new().muted(until(*expires)),
            ]
        }
        Cert::Own { issuer, expires } => vec![
            text(format!("Yours, from {issuer}")),
            Text::new().muted(format!("{}, not renewed by Havn", until(*expires))),
        ],
    };
    if domain.switching {
        lines.push(if v.data.config.unproven(domain).is_some() {
            Text::new().toned(Tone::Warn, "Let's Encrypt waits to take over")
        } else {
            Text::new().toned(Tone::Info, "Let's Encrypt is taking over")
        });
    }
    Cell::Lines(lines)
}

pub fn view(state: &State, name: &str, v: &View) -> Page {
    let data = v.data;
    let Some(app) = data.app(name) else {
        return super::missing("app", name, ("Apps", Route::Apps));
    };
    let config = data.config.get(name);
    let server = data.capabilities.server;
    let mut page = super::app_page(name, AppTab::Domains).summary(
        "The names visitors reach this app by, and the certificates that make them https.",
    );
    if server && !data.capabilities.proxy {
        page = page.notice(Notice::new(
            Tone::Warn,
            "The reverse proxy is off on this server, so nothing serves these names and no certificates are asked for. Start Havn with --proxy, on ports 80 and 443. Domains, redirects and certificates can be set up for later.",
        ));
    }
    if server && !data.system.installation.address_is_public() {
        page = page.notice(Notice::new(
            Tone::Info,
            Text::new()
                .and("This server's public address is not set (")
                .mono("public_address")
                .and(" in havn.toml), so Havn does not check where a name points before it asks Let's Encrypt."),
        ));
    }
    if let Some(until) = data
        .config
        .rate_limited_until
        .filter(|until| *until > v.now())
    {
        page = page.notice(Notice::new(
            Tone::Warn,
            Text::new()
                .toned(Tone::Warn, format!("Let's Encrypt is not issuing certificates until {}. ", v.clock().time(until)))
                .and("Too many were asked for. Names that already serve are not affected; new names and renewals wait, and Havn asks again then."),
        ));
    }
    if app.live.is_none() {
        page = page.notice(Notice::new(
            Tone::Info,
            format!("{name} has never been deployed. Domains can be set up now; they answer once it runs."),
        ));
    }

    page.with(Block::Columns {
        wide: vec![
            domains(state, app, &config, v),
            redirects(state, app, &config, v),
            plain_http(app, &config, v),
            wildcards(state, name, v),
            own_certificate(state, app, &config, v),
        ],
        side: vec![
            Card::new("Pointing a name here")
                .with(facts([
                    ("A record", Text::new().mono(v.data.system.installation.address.clone())),
                    ("AAAA record", text("None, or this server's own IPv6 address.")),
                    ("Or CNAME", Text::new().mono(default_address(name, &v.data.system.installation.suffix))),
                    (
                        "Then",
                        text("Havn sees it within a minute, gets a certificate and starts answering for the name."),
                    ),
                ]))
                .into(),
            certificates_card(v),
        ],
    })
    .dialog(dialog(state, app, &config, v))
}

/// How certificates come and go, as this backend does it.
fn certificates_card(v: &View) -> Block {
    let server = v.data.capabilities.server;
    let mut retry = if server {
        "Tried again after 10 minutes, then waiting twice as long after each failure, up to 12 hours."
    } else {
        "Tried again every 12 hours."
    }
    .to_owned();
    let rule = v.data.alerts.rule(RuleKind::CertificateEnding);
    if let Some(rule) = rule.filter(|rule| rule.on) {
        let when = rule.kind.fires_when(rule.threshold);
        retry += &format!(" An alert is raised when {when}.");
    }
    Card::new("Certificates")
        .with(facts([
            ("From", text("Let's Encrypt, proven by a web request to the name on port 80.")),
            ("Renewed", text("30 days before the end, without anyone doing anything.")),
            ("If that fails", text(retry)),
            (
                "Limit",
                text("Let's Encrypt issues 50 certificates a week per registered domain. Past that, new names wait. One wildcard for every app's default address, set up on the page about Havn, counts once."),
            ),
            ("Wildcards", text("Proven through the DNS provider, with the credential under Wildcard domains.")),
            ("http", text("Sent on to https while the name has a certificate, unless switched off for the name.")),
        ]))
        .into()
}

/// Whether visitors of `host`, a domain or the default address of the app,
/// can be sent there over https.
fn has_certificate(host: &str, config: &AppConfig, v: &View) -> bool {
    match config.domain(host) {
        Some(domain) => domain.is_certified(v.now()),
        None => {
            let suffix = &v.data.system.installation.suffix;
            let data = &v.data.config;
            data.default_certificate(&config.app, suffix, v.now())
                .is_some()
        }
    }
}

/// Whether each domain's plain http visitors are sent on to https.
fn plain_http(app: &App, config: &AppConfig, v: &View) -> Block {
    let name = app.name.as_str();
    let mut card = Card::new("Plain http").with(text(
        "Visitors who type a name without https are sent on to https while the name has a certificate. A name without one keeps answering plain http.",
    ));
    if config.domains.is_empty() && config.address.is_none() {
        return card
            .with(Empty::new(
                "No names of your own",
                text("Add a domain first."),
            ))
            .into();
    }
    for domain in config.address.iter().chain(&config.domains) {
        let host = domain.host.clone();
        let setting = v.sending(|command| {
            matches!(command, Command::Config(Cmd::SetToHttps { app: a, host: h, .. }) if a == name && *h == host)
        });
        let serving = has_certificate(&host, config, v);
        card = card.with(Switch {
            on: domain.to_https,
            button: Button::send(
                format!("Send http to https for {host}"),
                Msg::ToHttps {
                    app: name.to_owned(),
                    host: host.clone(),
                    on: !domain.to_https,
                },
            )
            .busy_if(setting),
            note: (domain.to_https && !serving)
                .then(|| Text::new().muted("Not yet: it has no certificate.")),
        });
    }
    card.into()
}

fn routing_status(app: &App, v: &View) -> Chip {
    let caps = &v.data.capabilities;
    if caps.server && !caps.proxy {
        return Chip::new(Tone::Quiet, "Proxy off");
    }
    if caps.server && app.maintenance {
        return Chip::new(Tone::Warn, "Maintenance");
    }
    if app.live.is_none() {
        return Chip::new(Tone::Quiet, "Not deployed");
    }
    if !caps.server {
        return Chip::new(Tone::Good, "Serving");
    }
    match caps.proxy_targets.get(&app.name) {
        Some(0) => Chip::new(Tone::Warn, "No ready targets"),
        Some(1) => Chip::new(Tone::Good, "1 proxy target"),
        Some(n) => Chip::new(Tone::Good, format!("{n} proxy targets")),
        None => Chip::new(Tone::Quiet, "Routing unknown"),
    }
}

fn domains(state: &State, app: &App, config: &AppConfig, v: &View) -> Block {
    let name = app.name.as_str();
    let (row, notice) = addresses::default_row(app, config, v);
    let mut rows = vec![row];
    let mut notices: Vec<Notice> = notice.into_iter().collect();
    for domain in &config.domains {
        let (chip, notice) = standing(domain, name, config, v);
        notices.extend(notice);
        let label = if domain.is_wildcard() {
            Text::new().mono(domain.host.clone()).muted("  wildcard")
        } else {
            Text::new().mono(domain.host.clone())
        };
        let mut buttons: Vec<Button> = new_certificate_button(domain, name, v)
            .into_iter()
            .collect();
        buttons.push(Button::new(
            "Remove",
            Msg::AskRemove {
                app: name.to_owned(),
                host: domain.host.clone(),
            },
        ));
        rows.push(
            Row::new(domain.host.clone())
                .cell(label)
                .cell(chip)
                .cell(certificate(domain, v))
                .cell(buttons),
        );
    }

    let open = state.adding.as_ref().filter(|(known, _)| known == name);
    let mut card = Card::new("Domains")
        .aside(Text::new().muted(match config.domains.len() {
            0 => "Only the address Havn gives every app".to_owned(),
            1 => "1 of your own".to_owned(),
            count => format!("{count} of your own"),
        }))
        .action(
            Button::new(
                "Add a domain",
                Msg::Add {
                    app: name.to_owned(),
                },
            )
            .unless(open.is_some(), "The form is open below."),
        )
        .with(
            Table::new(["Name", "State", "Certificate", ""])
                .rows(rows)
                .empty(Empty::new(
                    "No names",
                    text("An app always has the address Havn gives it."),
                )),
        )
        .with_all(notices.into_iter().map(Block::Note));

    if let Some((_, typed)) = open {
        let problem = state
            .refused
            .clone()
            .or_else(|| add_problem(typed, name, v.data));
        let sending = v.sending(
            |command| matches!(command, Command::Config(Cmd::AddDomain { app, .. }) if app == name),
        );
        let wildcard = clean_host(typed).starts_with("*.");
        card = card.with(Form {
            fields: vec![
                Field::new("Domain", typed.clone(), |typed| Msg::Host(typed).into())
                    .placeholder("booking.example.com")
                    .help(if wildcard {
                        "A wildcard covers every name under it. It needs a DNS credential or a certificate of your own."
                    } else {
                        "The name only, without https://."
                    })
                    .error(problem.clone()),
            ],
            submit: Button::send("Add domain", Msg::SaveDomain)
                .primary()
                .busy_if(sending)
                .unless(clean_host(typed).is_empty(), "Type a domain name first.")
                .unless(problem.is_some(), "Fix the name first."),
            cancel: Some(Button::new("Cancel", Msg::CancelAdd).quiet()),
            note: Some(
                Text::new()
                    .and("Adding it starts the check. Point the name here with an A record of ")
                    .mono(v.data.system.installation.address.clone())
                    .and("; it serves once that is seen and a certificate has arrived."),
            ),
        });
    }
    card.into()
}

fn redirects(state: &State, app: &App, config: &AppConfig, v: &View) -> Block {
    let name = app.name.as_str();
    let rows = config.redirects.iter().map(|redirect| {
        let removing = v.sending(|command| {
            matches!(command, Command::Config(Cmd::RemoveRedirect { app: a, from }) if a == name && *from == redirect.from)
        });
        Row::new(redirect.from.clone())
            .cell(Text::new().mono(redirect.from.clone()))
            .cell(if has_certificate(&redirect.to, config, v) {
                Text::new().mono(redirect.to.clone())
            } else {
                Text::new().mono(redirect.to.clone()).muted("  over plain http")
            })
            .cell(
                Button::send(
                    "Remove redirect",
                    Msg::RemoveRedirect {
                        app: name.to_owned(),
                        from: redirect.from.clone(),
                    },
                )
                .busy_if(removing),
            )
    });
    let draft = state.redirect.as_ref().filter(|draft| draft.app == name);
    let choices = redirect_choices(config, &v.data.system.installation.suffix, draft);
    let nothing_to_redirect = if config.domains.is_empty() {
        "There is no domain of your own to redirect from. Add one first."
    } else {
        "Every domain already takes part in a redirect."
    };
    let mut card = Card::new("Redirects")
        .aside(Text::new().muted("Visitors of one name are sent on to another"))
        .action(
            Button::new("Add a redirect", Msg::Redirect { app: name.to_owned() })
                .unless(draft.is_some(), "The form is open below.")
                .unless(choices.is_none(), nothing_to_redirect),
        )
        .with(Table::new(["From", "To", ""]).rows(rows).empty(Empty::new(
            "No redirects",
            text("Every name answers with the app itself. A usual one: send www.example.com on to example.com."),
        )));
    if let (Some(_), Some(choices)) = (draft, choices) {
        let sending = v.sending(|command| matches!(command, Command::Config(Cmd::AddRedirect { app, .. }) if app == name));
        card = card.with(Form {
            fields: vec![
                Field::new("From", choices.from.clone(), |typed| Msg::From(typed).into())
                    .select(choices.froms.iter().map(|host| (host.clone(), host.clone()))),
                Field::new("To", choices.to.clone(), |typed| Msg::To(typed).into())
                    .select(choices.tos.iter().map(|host| (host.clone(), host.clone()))),
            ],
            submit: Button::send("Add redirect", Msg::SaveRedirect).primary().busy_if(sending),
            cancel: Some(Button::new("Cancel", Msg::CancelRedirect).quiet()),
            note: Some(text(format!(
                "{} keeps its certificate, so visitors are sent on without a warning. Paths are kept: /prices on one is /prices on the other.",
                choices.from
            ))),
        });
    }
    card.into()
}

fn wildcards(state: &State, app: &str, v: &View) -> Block {
    let card = Card::new("Wildcard domains").with(
        Text::new()
            .and("A wildcard such as ")
            .mono("*.example.com")
            .and(" covers every name under it. It cannot be proven by a web request, only by a DNS record, so Havn needs a credential for the DNS provider of the zone."),
    );
    credential::add_to(card, app, None, state, v).into()
}

fn own_certificate(state: &State, app: &App, config: &AppConfig, v: &View) -> Block {
    let name = app.name.as_str();
    let draft = state.upload.as_ref().filter(|draft| draft.app == name);
    let first = config
        .domains
        .first()
        .map(|domain| domain.host.clone())
        .unwrap_or_default();
    let mut card = Card::new("A certificate of your own")
        .action(
            Button::new(
                "Upload a certificate",
                Msg::Upload {
                    app: name.to_owned(),
                    host: first,
                },
            )
            .unless(draft.is_some(), "The form is open below.")
            .unless(config.domains.is_empty(), "A certificate belongs to a name: add a domain first."),
        )
        .with(text(
            "Havn gets and renews certificates by itself. Upload one only when a rule of yours asks for a certain authority. Uploading again replaces it. Havn does not renew an uploaded certificate; this page warns 30 days before it ends.",
        ));
    let own: Vec<Button> = config
        .domains
        .iter()
        .filter(|domain| matches!(domain.cert, Cert::Own { .. }))
        .map(|domain| {
            Button::new(
                format!("Let Let's Encrypt take over {}", domain.host),
                Msg::AskLetsEncrypt {
                    app: name.to_owned(),
                    host: domain.host.clone(),
                },
            )
            .unless(domain.switching, "It is taking over already.")
            .unless(cannot_take_over(domain, name, v), NO_CREDENTIAL)
        })
        .collect();
    if !own.is_empty() {
        card = card.with(own);
    }
    if let Some(draft) = draft
        && let Some(host) = upload_host(config, draft)
    {
        let sending = v.sending(|command| matches!(command, Command::Config(Cmd::UploadCertificate { app, .. }) if app == name));
        let certificate_problem =
            pem_problem(&draft.certificate, CERTIFICATE_MARKER, "a certificate");
        let key_problem = pem_problem(&draft.key, KEY_MARKER, "a private key");
        let missing = draft.certificate.trim().is_empty() || draft.key.trim().is_empty();
        if let Some(refused) = &draft.refused {
            card = card.with(Notice::new(Tone::Bad, refused.clone()));
        }
        card = card.with(Form {
            fields: vec![
                Field::new("For the domain", host, |typed| Msg::UploadHost(typed).into())
                    .select(config.domains.iter().map(|domain| (domain.host.clone(), domain.host.clone()))),
                Field::new("Certificate", draft.certificate.clone(), |typed| Msg::Certificate(typed).into())
                    .kind(FieldKind::Area)
                    .placeholder("-----BEGIN CERTIFICATE-----")
                    .help("With the chain of the authority after it, if it has one.")
                    .error(certificate_problem.clone()),
                Field::new("Private key", draft.key.clone(), |typed| Msg::Key(typed).into())
                    .kind(FieldKind::Area)
                    .placeholder("-----BEGIN PRIVATE KEY-----")
                    .help("Stored encrypted. It is never shown again.")
                    .error(key_problem.clone()),
            ],
            submit: Button::send("Store certificate", Msg::SaveUpload)
                .primary()
                .busy_if(sending)
                .unless(missing, "Paste the certificate and its private key first.")
                .unless(certificate_problem.is_some() || key_problem.is_some(), "Fix what is marked above first."),
            cancel: Some(Button::new("Cancel", Msg::CancelUpload).quiet()),
            note: Some(text(
                "Havn checks that the key belongs to the certificate and that the certificate covers the domain, and changes nothing if either is not so.",
            )),
        });
    }
    card.into()
}

fn dialog(state: &State, app: &App, config: &AppConfig, v: &View) -> Option<Dialog> {
    let name = app.name.as_str();
    let (asked, what) = state.asking.as_ref()?;
    if asked != name {
        return None;
    }
    match what {
        Asking::Forget => credential::dialog(state, name, v),
        Asking::Remove(host) => Some(removing(config.domain(host)?, config, v)),
        Asking::LetsEncrypt(host) => Some(taking_over(config.domain(host)?, name, v)),
        Asking::Renew(host) => Some(getting_new(host)),
    }
}

/// Before a good certificate is replaced.
fn getting_new(host: &str) -> Dialog {
    Dialog {
        title: format!("Get a new certificate for {host}?"),
        body: vec![facts([
            (
                "Seldom needed",
                text(
                    "Havn renews it by itself, 30 days before it ends. Get a new one when the one in use is not right, such as one that Let's Encrypt made for testing.",
                ),
            ),
            (
                "Until it arrives",
                text("The one in use stays. It also stays if Let's Encrypt refuses."),
            ),
            (
                "Limits",
                text(
                    "Let's Encrypt gives at most 5 certificates a week for the same name, and 50 for all names under one registered domain. Past that it refuses for days.",
                ),
            ),
        ])],
        confirm: Button::send("Get a new certificate", Msg::Yes),
        cancel: Button::new("Cancel", Msg::No),
    }
}

fn removing(domain: &Domain, config: &AppConfig, v: &View) -> Dialog {
    let (name, host) = (&config.app, &domain.host);
    let mut lines: Vec<(&str, Text)> = vec![(
        "At once",
        text(format!(
            "Visitors of {host} get an error. The app keeps answering at its other names."
        )),
    )];
    lines.push((
        "Its certificate",
        match &domain.cert {
            Cert::None => text("It has none."),
            Cert::LetsEncrypt { .. } if v.data.capabilities.server => text("Deleted with its key."),
            Cert::LetsEncrypt { expires, .. } => text(format!(
                "Kept until it ends on {}, and no longer renewed.",
                v.clock().date(*expires)
            )),
            Cert::Own { .. } => Text::new()
                .toned(
                    Tone::Warn,
                    "The certificate you uploaded and its key are deleted. ",
                )
                .and("Havn keeps no copy."),
        },
    ));
    let tied: Vec<String> = config
        .redirects
        .iter()
        .filter(|redirect| redirect.from == *host || redirect.to == *host)
        .map(|redirect| format!("{} to {}", redirect.from, redirect.to))
        .collect();
    if !tied.is_empty() {
        lines.push((
            "Redirects",
            text(format!("Removed with it: {}.", tied.join(", "))),
        ));
    }
    if config.domains.len() == 1 {
        lines.push((
            "After this",
            Text::new()
                .and("It is the last name of your own. The app is then reached only at ")
                .mono(default_address(name, &v.data.system.installation.suffix))
                .and("."),
        ));
    }
    lines.push((
        "To put it back",
        text("Add the domain again. It gets a new certificate once it is seen to point here."),
    ));
    Dialog {
        title: format!("Remove {host} from {name}?"),
        body: vec![facts(lines)],
        confirm: Button::send("Remove domain", Msg::Yes).danger(),
        cancel: Button::new("Cancel", Msg::No),
    }
}

fn taking_over(domain: &Domain, app: &str, v: &View) -> Dialog {
    let host = &domain.host;
    Dialog {
        title: format!("Let Let's Encrypt take over {host}?"),
        body: vec![facts([
            (
                "Stays in use",
                text("Your certificate, until the new one has arrived."),
            ),
            (
                "Then deleted",
                Text::new()
                    .toned(Tone::Warn, "Your certificate and its private key. ")
                    .and("Havn keeps no copy."),
            ),
            (
                "From then on",
                text("Havn renews the certificate by itself, 30 days before it ends."),
            ),
        ])],
        confirm: Button::send("Use Let's Encrypt", Msg::Yes)
            .danger()
            .unless(cannot_take_over(domain, app, v), NO_CREDENTIAL),
        cancel: Button::new("Cancel", Msg::No),
    }
}

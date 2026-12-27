//! Where alerts go: the channels, and the forms that set each up. Shown on
//! the Attention page's settings.
//!
//! A password or an address typed here goes to the server once. It never
//! comes back: the page shows only where a channel leads.

use crate::data::alerts::channels::{
    ChannelKind, MailField, MailServer, Security, address_problem, mail_server_problem,
};
use crate::data::alerts::{Channel, Cmd};
use crate::data::{Command, Outcome};
use crate::kit::{
    Block, Button, Card, Chip, Dialog, Empty, Field, FieldKind, Form, Row, Table, Text, Tone,
    facts, text,
};
use crate::ui::{Cx, View};

/// The form for the email server.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MailDraft {
    pub host: String,
    pub port: String,
    pub security: Security,
    pub user: String,
    pub password: String,
    pub from: String,
}

impl MailDraft {
    fn of(server: Option<&MailServer>) -> Self {
        match server {
            Some(server) => Self {
                host: server.host.clone(),
                port: server.port.to_string(),
                security: server.security,
                user: server.user.clone(),
                password: String::new(),
                from: server.from.clone(),
            },
            None => Self {
                port: Security::default().usual_port().to_string(),
                ..Self::default()
            },
        }
    }

    /// The server as typed. A port that is no number is 0, which no server
    /// has, so it is called out.
    fn server(&self) -> MailServer {
        MailServer {
            host: self.host.trim().to_owned(),
            port: self.port.trim().parse().unwrap_or(0),
            security: self.security,
            user: self.user.trim().to_owned(),
            from: self.from.trim().to_owned(),
        }
    }

    /// Another way to encrypt has another usual port. One the person
    /// typed stays.
    fn secure(&mut self, security: Security) {
        if self.port == self.security.usual_port().to_string() {
            self.port = security.usual_port().to_string();
        }
        self.security = security;
    }
}

/// What a channel is being set up with.
#[derive(Clone, Debug, PartialEq)]
pub enum Draft {
    Mail(MailDraft),
    Address(ChannelKind, String),
}

impl Draft {
    fn kind(&self) -> ChannelKind {
        match self {
            Draft::Mail(_) => ChannelKind::Email,
            Draft::Address(kind, _) => *kind,
        }
    }
}

/// The form that is open.
#[derive(Clone, Debug, PartialEq)]
pub struct Editing {
    pub draft: Draft,
    /// Save was pressed; from then on what is missing is called out.
    pub tried: bool,
    /// What the server said was wrong.
    pub refused: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct State {
    pub editing: Option<Editing>,
    /// The channel about to be removed.
    pub removing: Option<ChannelKind>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    Edit(ChannelKind),
    Host(String),
    Port(String),
    Security(String),
    User(String),
    Password(String),
    From(String),
    Address(String),
    Save,
    Cancel,
    Switch(String, bool),
    Test(String),
    Remove(ChannelKind),
    Yes,
    No,
}

pub fn update(state: &mut State, msg: Msg, cx: &mut Cx) {
    let mail = cx.data.alerts.mail.as_ref();
    match msg {
        Msg::Edit(kind) => {
            state.editing = Some(Editing {
                draft: match kind {
                    ChannelKind::Email => Draft::Mail(MailDraft::of(mail)),
                    kind => Draft::Address(kind, String::new()),
                },
                tried: false,
                refused: None,
            });
        }
        Msg::Cancel => state.editing = None,
        Msg::Save => {
            let Some(editing) = &mut state.editing else {
                return;
            };
            editing.tried = true;
            match &editing.draft {
                Draft::Mail(draft) => {
                    let server = draft.server();
                    let password = draft.password.clone();
                    if mail_server_problem(&server, &password, mail).is_none() {
                        cx.send(Cmd::SetUpEmail { server, password });
                    }
                }
                Draft::Address(kind, address) => {
                    let address = address.trim().to_owned();
                    if address_problem(*kind, &address).is_none() {
                        cx.send(Cmd::SetAddress {
                            name: kind.label().to_owned(),
                            address,
                        });
                    }
                }
            }
        }
        Msg::Switch(name, on) => cx.send(Cmd::SetChannel { name, on }),
        Msg::Test(name) => cx.send(Cmd::TestChannel { name }),
        Msg::Remove(kind) => state.removing = Some(kind),
        Msg::No => state.removing = None,
        Msg::Yes => {
            if let Some(kind) = state.removing.take() {
                let name = kind.label().to_owned();
                cx.send(Cmd::RemoveChannel { name });
            }
        }
        typed => {
            let Some(editing) = &mut state.editing else {
                return;
            };
            editing.refused = None;
            match (&mut editing.draft, typed) {
                (Draft::Mail(draft), Msg::Host(host)) => draft.host = host,
                (Draft::Mail(draft), Msg::Port(port)) => draft.port = port,
                (Draft::Mail(draft), Msg::Security(slug)) => {
                    draft.secure(Security::parse(&slug).unwrap_or_default());
                }
                (Draft::Mail(draft), Msg::User(user)) => draft.user = user,
                (Draft::Mail(draft), Msg::Password(password)) => draft.password = password,
                (Draft::Mail(draft), Msg::From(from)) => draft.from = from,
                (Draft::Address(_, address), Msg::Address(typed)) => *address = typed,
                _ => {}
            }
        }
    }
}

/// The channel a command is about.
fn about(command: &Command) -> Option<&str> {
    let Command::Alerts(command) = command else {
        return None;
    };
    match command {
        Cmd::SetUpEmail { .. } => Some(ChannelKind::Email.label()),
        Cmd::SetAddress { name, .. }
        | Cmd::RemoveChannel { name }
        | Cmd::SetChannel { name, .. }
        | Cmd::TestChannel { name } => Some(name),
        _ => None,
    }
}

pub fn done(state: &mut State, command: &Command, outcome: &Outcome, _cx: &mut Cx) {
    let saved = matches!(
        command,
        Command::Alerts(Cmd::SetUpEmail { .. } | Cmd::SetAddress { .. })
    );
    if !saved {
        return;
    }
    let same = |editing: &&mut Editing| about(command) == Some(editing.draft.kind().label());
    if let Some(editing) = state.editing.as_mut().filter(same) {
        match outcome {
            Ok(_) => state.editing = None,
            Err(refusal) => editing.refused = Some(refusal.message.clone()),
        }
    }
}

fn mail_form(draft: &MailDraft, editing: &Editing, busy: bool, v: &View) -> Form {
    let current = v.data.alerts.mail.as_ref();
    let server = draft.server();
    let problem = mail_server_problem(&server, &draft.password, current)
        .filter(|_| editing.tried && editing.refused.is_none());
    let at = |field: MailField| {
        problem
            .as_ref()
            .filter(|(at, _)| *at == field)
            .map(|(_, problem)| problem.clone())
    };
    let kept = current.is_some_and(|current| current.same_login(&server));
    let security = Security::ALL.map(|security| {
        let label = match security {
            Security::StartTls => "STARTTLS, usually port 587",
            Security::Tls => "TLS from the start, usually port 465",
            Security::Unencrypted => "None, for a relay of your own without a login",
        };
        (security.slug().to_owned(), label.to_owned())
    });
    Form {
        fields: vec![
            Field::new("Email server", draft.host.clone(), |typed| {
                Msg::Host(typed).into()
            })
            .placeholder(ChannelKind::Email.example())
            .help("The SMTP server of your email provider.")
            .error(editing.refused.clone().or_else(|| at(MailField::Host))),
            Field::new("Port", draft.port.clone(), |typed| Msg::Port(typed).into())
                .kind(FieldKind::Number)
                .error(at(MailField::Port)),
            Field::new("Encryption", draft.security.slug().to_owned(), |slug| {
                Msg::Security(slug).into()
            })
            .select(security)
            .error(at(MailField::Security)),
            Field::new("User", draft.user.clone(), |typed| Msg::User(typed).into())
                .help("Leave it and the password empty if the server asks for no login.")
                .error(at(MailField::User)),
            Field::new("Password", draft.password.clone(), |typed| {
                Msg::Password(typed).into()
            })
            .kind(FieldKind::Secret)
            .help(if kept {
                "Leave it empty to keep the one there is."
            } else {
                "Stored locked with the encryption key, and never shown again."
            })
            .error(at(MailField::Password)),
            Field::new("Sent from", draft.from.clone(), |typed| {
                Msg::From(typed).into()
            })
            .placeholder("havn@example.com")
            .help("The address people see. The server must allow the user to send from it.")
            .error(at(MailField::From)),
        ],
        submit: Button::send("Save", Msg::Save).primary().busy_if(busy),
        cancel: Some(Button::new("Cancel", Msg::Cancel).quiet()),
        note: Some(text(
            "Alerts go to each admin's own address. The links of invitations are sent through it too.",
        )),
    }
}

fn address_form(kind: ChannelKind, address: &str, editing: &Editing, busy: bool) -> Form {
    let problem = address_problem(kind, address.trim())
        .filter(|_| editing.tried)
        .or_else(|| editing.refused.clone());
    let name = kind.label();
    Form {
        fields: vec![
            Field::new("Address", address.to_owned(), |typed| {
                Msg::Address(typed).into()
            })
            .kind(FieldKind::Secret)
            .placeholder(kind.example())
            .help(match kind {
                ChannelKind::Slack | ChannelKind::Mattermost => format!(
                    "In {name}, add an incoming webhook to the channel alerts should go to, and copy its address."
                ),
                ChannelKind::Teams => "In Teams, add a workflow that posts to the channel when a webhook request is received, and copy its address.".to_owned(),
                ChannelKind::Email | ChannelKind::Webhook => {
                    "A program of yours that takes a POST with JSON.".to_owned()
                }
            })
            .error(problem),
        ],
        submit: Button::send("Save", Msg::Save).primary().busy_if(busy),
        cancel: Some(Button::new("Cancel", Msg::Cancel).quiet()),
        note: Some(text(
            "Whoever has the address can post there, so it is stored locked with the encryption key and never shown in full again.",
        )),
    }
}

fn state_chip(channel: &Channel) -> Chip {
    if !channel.is_set_up() {
        Chip::new(Tone::Quiet, "Not set up")
    } else if !channel.on {
        Chip::new(Tone::Quiet, "Off")
    } else if channel.failing.is_empty() {
        Chip::new(Tone::Good, "On")
    } else {
        Chip::new(Tone::Bad, "Failing")
    }
}

fn row(channel: &Channel, state: &State, v: &View) -> Option<Row> {
    let kind = channel.kind()?;
    let name = channel.name.clone();
    let busy = v.sending(|command| about(command) == Some(&name));
    let tested = match channel.tested {
        _ if !channel.failing.is_empty() => Text::new().toned(Tone::Warn, channel.failing.clone()),
        Some((at, true)) => Text::new().and(format!("arrived at {}", v.at(at))),
        Some((at, false)) => Text::new()
            .toned(Tone::Warn, format!("did not arrive at {}: ", v.at(at)))
            .and(channel.test_failure.clone()),
        None if channel.is_set_up() => Text::new().muted("never tested"),
        None => Text::new(),
    };
    let target = if !channel.is_set_up() {
        Text::new().muted("nowhere yet")
    } else {
        let target = Text::new().mono(channel.target.clone());
        if channel.at_start {
            target.muted(", given with --alert-webhook")
        } else {
            target
        }
    };
    let change = |label| {
        Button::new(label, Msg::Edit(kind)).unless(
            channel.at_start,
            "It was given when Havn started. Change --alert-webhook and start Havn again.",
        )
    };
    let buttons = if channel.is_set_up() {
        vec![
            Button::send("Send a test", Msg::Test(name.clone())).busy_if(busy),
            if channel.on {
                Button::send("Switch off", Msg::Switch(name.clone(), false)).quiet()
            } else {
                Button::send("Switch on", Msg::Switch(name.clone(), true))
            }
            .busy_if(busy),
            change("Change").quiet(),
            Button::new("Remove", Msg::Remove(kind)).quiet().unless(
                channel.at_start,
                "It was given when Havn started. Leave out --alert-webhook and start Havn again.",
            ),
        ]
    } else {
        vec![change("Set up")]
    };
    let mut row = Row::new(name.clone())
        .cell(Text::new().strong(name))
        .cell(target)
        .cell(state_chip(channel))
        .cell(tested)
        .cell(buttons);
    if let Some(editing) = &state.editing
        && editing.draft.kind() == kind
    {
        let form = match &editing.draft {
            Draft::Mail(draft) => mail_form(draft, editing, busy, v),
            Draft::Address(kind, address) => address_form(*kind, address, editing, busy),
        };
        row = row.detail(vec![form.into()]);
    }
    Some(row)
}

/// The channels, each with where it goes; `below` is said under them.
pub(super) fn card(state: &State, below: Text, v: &View) -> Block {
    let channels = v.data.alerts.channels.iter();
    Card::new("Where alerts go")
        .aside(
            Text::new().muted(
                "Each admin chooses on their account page whether email and chat are for them.",
            ),
        )
        .with(
            Table::new(["Channel", "Goes to", "State", "Last test", ""])
                .rows(channels.filter_map(|channel| row(channel, state, v)))
                .empty(Empty::new(
                    "No channels",
                    "A fresh installation gets its channels within a second of starting.",
                )),
        )
        .with(below)
        .into()
}

pub(super) fn dialog(state: &State, v: &View) -> Option<Dialog> {
    let kind = state.removing?;
    let channel = v.data.alerts.channel(kind).filter(|it| it.is_set_up())?;
    let name = kind.label();
    let mut rows = vec![(
        "Forgotten",
        text(if kind == ChannelKind::Email {
            "The email server, its password and the sender. To send email again, all of it has to be typed again."
        } else {
            "Its address. To post there again, the address has to be given again."
        }),
    )];
    if kind == ChannelKind::Email {
        rows.push((
            "Stops",
            text("Alerts by email, and sending the links of invitations: whoever invites passes the link on."),
        ));
    }
    let others = v.data.alerts.channels.iter();
    if !others
        .filter(|other| other.name != channel.name)
        .any(|other| other.on && other.is_set_up())
    {
        rows.push((
            "Then",
            Text::new().toned(Tone::Warn, "No channel is left that is on. Alerts are still raised and listed here, and nobody is told."),
        ));
    }
    Some(Dialog {
        title: format!("Remove {name} from where alerts go?"),
        body: vec![facts(rows)],
        confirm: Button::send(format!("Remove {name}"), Msg::Yes).danger(),
        cancel: Button::new("Keep it", Msg::No).quiet(),
    })
}

//! Tokens for machines and AI agents.

use std::collections::BTreeSet;

use crate::clock;
use crate::data::admin::{AGENTS_AT, Cmd, Scope, Token, TokenKind, UNUSED_DAYS};
use crate::data::{Command, Outcome};
use crate::kit::{
    Block, Button, Card, Cell, Dialog, Empty, Field, Form, Notice, Page, Row, Switch, Table, Text,
    Tone, facts, text,
};
use crate::route::{AdminTab, Route};
use crate::ui::{Cx, View};

/// The scope chosen in the form, before the apps are known.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScopeChoice {
    #[default]
    ReadOnly,
    Deploy,
    Full,
}

impl ScopeChoice {
    const ALL: [(ScopeChoice, &'static str, &'static str); 3] = [
        (Self::ReadOnly, "read", "Read only"),
        (Self::Deploy, "deploy", "Deploy to chosen apps"),
        (Self::Full, "full", "Full"),
    ];

    fn slug(self) -> &'static str {
        Self::ALL
            .iter()
            .find(|(choice, ..)| *choice == self)
            .map_or("read", |(_, slug, _)| *slug)
    }
}

/// The lifetimes on offer: days, the value forms carry, and the words.
const EXPIRY: [(Option<u32>, &str, &str); 4] = [
    (Some(30), "30", "30 days"),
    (Some(90), "90", "90 days"),
    (Some(365), "365", "1 year"),
    (None, "never", "Never"),
];

/// The token being written.
#[derive(Clone, Debug, PartialEq)]
pub struct Draft {
    pub name: String,
    pub kind: TokenKind,
    pub scope: ScopeChoice,
    pub apps: BTreeSet<String>,
    /// Days until it expires; `None` never does.
    pub days: Option<u32>,
    /// What the server said was wrong, if it refused.
    pub refused: Option<String>,
    /// Create was pressed; from then on what is missing is called out.
    pub tried: bool,
}

impl Default for Draft {
    fn default() -> Self {
        Self {
            name: String::new(),
            kind: TokenKind::Ci,
            scope: ScopeChoice::default(),
            apps: BTreeSet::new(),
            days: Some(90),
            refused: None,
            tried: false,
        }
    }
}

/// The secret of a token that was just made, as the answer brought it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Secret {
    pub name: String,
    pub secret: String,
}

#[derive(Clone, Debug, Default)]
pub struct State {
    pub draft: Option<Draft>,
    /// The token this page asked for and has not heard back about.
    pub awaiting: Option<String>,
    /// The secret on screen. It came with the answer to creating the token
    /// and lives here and nowhere else: the server keeps only a hash, so
    /// leaving the page throws it away for good.
    pub secret: Option<Secret>,
    /// The token the open question is about.
    pub asking: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    New,
    Name(String),
    Kind(String),
    Scope(String),
    ToggleApp(String),
    Expiry(String),
    Create,
    Cancel,
    Copied,
    Ask(String),
    Yes,
    No,
}

/// The apps of the draft that still exist, in order.
fn chosen_apps(draft: &Draft, v_apps: &[crate::data::apps::App]) -> Vec<String> {
    v_apps
        .iter()
        .filter(|app| draft.apps.contains(&app.name))
        .map(|app| app.name.clone())
        .collect()
}

fn apps_problem(draft: &Draft, apps: &[crate::data::apps::App]) -> Option<String> {
    (draft.scope == ScopeChoice::Deploy && chosen_apps(draft, apps).is_empty())
        .then(|| "Choose at least one app, or pick another scope.".to_owned())
}

pub fn update(state: &mut State, msg: Msg, cx: &mut Cx) {
    let snapshot = cx.data;
    match msg {
        Msg::New => state.draft = Some(Draft::default()),
        Msg::Name(name) => {
            if let Some(draft) = &mut state.draft {
                // Lower case is the only thing changed while typing: a space
                // is called out, not quietly dropped.
                draft.name = name.to_lowercase();
                draft.refused = None;
            }
        }
        Msg::Kind(slug) => {
            if let (Some(draft), Some(kind)) = (&mut state.draft, TokenKind::from_slug(&slug)) {
                draft.kind = kind;
            }
        }
        Msg::Scope(slug) => {
            if let (Some(draft), Some((scope, ..))) = (
                &mut state.draft,
                ScopeChoice::ALL.iter().find(|(_, known, _)| *known == slug),
            ) {
                draft.scope = *scope;
                draft.refused = None;
            }
        }
        Msg::ToggleApp(app) => {
            if let Some(draft) = &mut state.draft
                && !draft.apps.remove(&app)
            {
                draft.apps.insert(app);
            }
        }
        Msg::Expiry(value) => {
            if let (Some(draft), Some((days, ..))) = (
                &mut state.draft,
                EXPIRY.iter().find(|(_, known, _)| *known == value),
            ) {
                draft.days = *days;
            }
        }
        Msg::Create => {
            if let Some(draft) = &mut state.draft {
                draft.tried = true;
                let name = draft.name.trim().to_owned();
                let sound = snapshot.admin.token_name_problem(&name).is_none()
                    && apps_problem(draft, &snapshot.apps).is_none();
                if sound {
                    state.awaiting = Some(name.clone());
                    cx.send(Cmd::CreateToken {
                        name,
                        kind: draft.kind,
                        scope: match draft.scope {
                            ScopeChoice::ReadOnly => Scope::ReadOnly,
                            ScopeChoice::Full => Scope::Full,
                            // An app deleted while the form was open is left out.
                            ScopeChoice::Deploy => {
                                Scope::Deploy(chosen_apps(draft, &snapshot.apps))
                            }
                        },
                        days: draft.days,
                    });
                }
            }
        }
        Msg::Cancel => state.draft = None,
        Msg::Copied => state.secret = None,
        Msg::Ask(name) => state.asking = Some(name),
        Msg::No => state.asking = None,
        Msg::Yes => {
            if let Some(name) = state.asking.take() {
                // Revoking the token whose secret is on screen takes the secret away too.
                if state
                    .secret
                    .as_ref()
                    .is_some_and(|issued| issued.name == name)
                {
                    state.secret = None;
                }
                cx.send(Cmd::RevokeToken { name });
            }
        }
    }
}

pub fn done(state: &mut State, command: &Command, outcome: &Outcome, cx: &mut Cx) {
    let Command::Admin(Cmd::CreateToken { name, .. }) = command else {
        return;
    };
    // An answer for a page that was left meanwhile: the secret came back
    // with it and nobody can see it now. Nothing keeps a copy, so the token
    // can only be replaced; that is said where the person is.
    if state.awaiting.as_deref() != Some(name.as_str()) {
        if let Ok(receipt) = outcome
            && receipt.value.is_some()
        {
            cx.say(
                Tone::Bad,
                format!(
                    "The token {name} was made after you left its page, so its secret was never shown, and Havn keeps no copy. Revoke {name} under Tokens and create another."
                ),
            );
        }
        return;
    }
    state.awaiting = None;
    match outcome {
        Ok(receipt) => {
            state.draft = None;
            state.secret = receipt.value.clone().map(|secret| Secret {
                name: name.clone(),
                secret,
            });
        }
        Err(refusal) => {
            if let Some(draft) = &mut state.draft {
                draft.refused = Some(refusal.message.clone());
            }
        }
    }
}

pub fn view(state: &State, v: &View) -> Page {
    let mut page = super::admin_page(AdminTab::Tokens).summary(
        "Tokens are for machines and AI agents, never for people. Each can do what its scope says and nothing more, until it expires or is revoked.",
    );
    if state.draft.is_none() {
        page = page.action(Button::new("Create a token", Msg::New).primary().unless(
            state.secret.is_some(),
            "Copy the secret that is on screen first. It is gone as soon as another token is made.",
        ));
    }
    if let Some(issued) = &state.secret {
        page = page.with(secret_card(issued));
    }
    if let Some(draft) = &state.draft {
        page = page.with(create_form(draft, v));
    }
    page.with(tokens(v))
        .with(connect(v))
        .with(agents())
        .dialog(dialog(state, v))
}

fn secret_card(issued: &Secret) -> Block {
    Card::new(format!("The secret of {}", issued.name))
        .tone(Tone::Warn)
        .with(Notice::new(
            Tone::Warn,
            Text::new()
                .toned(Tone::Warn, "Copy it now. ")
                .and("This is the only time it is shown: Havn keeps no copy it could show again. If you leave this page without it, revoke the token and make a new one."),
        ))
        .with(Block::Code(issued.secret.clone()))
        .with(vec![Button::new("I have copied it", Msg::Copied).primary()])
        .into()
}

fn create_form(draft: &Draft, v: &View) -> Block {
    let data = &v.data.admin;
    let name_problem = if draft.name.trim().is_empty() && !draft.tried {
        None
    } else {
        draft
            .refused
            .clone()
            .or_else(|| data.token_name_problem(draft.name.trim()))
    };
    let busy = v.sending(|command| matches!(command, Command::Admin(Cmd::CreateToken { .. })));
    let expiry = EXPIRY
        .iter()
        .find(|(days, ..)| *days == draft.days)
        .map_or("90", |(_, value, _)| *value);

    let mut card = Card::new("Create a token").with(Form {
        fields: vec![
            Field::new("Name", draft.name.clone(), |typed| Msg::Name(typed).into())
                .placeholder("ci-shop")
                .help("Say what uses it. The name is what the audit log shows for everything done with it.")
                .error(name_problem),
            Field::new("For", draft.kind.slug(), |typed| Msg::Kind(typed).into())
                .select(TokenKind::ALL.map(|kind| (kind.slug(), kind.label()))),
            Field::new("May", draft.scope.slug(), |typed| Msg::Scope(typed).into())
                .select(ScopeChoice::ALL.map(|(_, slug, label)| (slug, label))),
            Field::new("Expires after", expiry, |typed| Msg::Expiry(typed).into())
                .select(EXPIRY.map(|(_, value, label)| (value, label))),
        ],
        submit: Button::send("Create token", Msg::Create).primary().busy_if(busy),
        cancel: Some(Button::new("Cancel", Msg::Cancel).quiet()),
        note: Some(text(
            "The secret is shown once, right after creating. Most of what deletes or overwrites something waits for a person, if the token may ask for it at all. So does a command that an AI agent wants to run. No token changes who may sign in.",
        )),
    });

    match draft.scope {
        ScopeChoice::ReadOnly => {}
        ScopeChoice::Full => {
            card = card.with(Notice::new(
                Tone::Warn,
                "Full means everything an admin can do, on every app, except what stays with a person: people, tokens and approvals. Choose it only for something you would hand your own login.",
            ));
        }
        ScopeChoice::Deploy => {
            if v.data.apps.is_empty() {
                card = card.with(Notice::new(
                    Tone::Warn,
                    "There are no apps yet, so there is nothing such a token could deploy to. Create an app first, or pick another scope.",
                ));
            } else {
                card = card
                    .with(Text::new().strong("Which apps it may deploy to"))
                    .with(Block::Grid(
                        v.data
                            .apps
                            .iter()
                            .map(|app| {
                                Block::Switch(Switch {
                                    on: draft.apps.contains(&app.name),
                                    button: Button::new(
                                        app.name.clone(),
                                        Msg::ToggleApp(app.name.clone()),
                                    ),
                                    note: None,
                                })
                            })
                            .collect(),
                    ));
            }
            if draft.tried
                && let Some(problem) = apps_problem(draft, &v.data.apps)
            {
                card = card.with(Notice::new(Tone::Bad, problem));
            }
        }
    }
    if draft.days.is_none() {
        card = card.with(Notice::new(
            Tone::Warn,
            "A token that never expires is a key nobody ever changes. Prefer 90 days and a reminder to replace it.",
        ));
    }
    card.into()
}

fn scope_cell(token: &Token, v: &View) -> Cell {
    match &token.scope {
        Scope::Full => Cell::Lines(vec![
            text("Everything"),
            Text::new().muted("most of what destroys something waits for a person"),
        ]),
        Scope::ReadOnly => text("Read only").into(),
        Scope::Deploy(apps) => {
            let mut line = Text::new().and("Deploy to ");
            for (index, app) in apps.iter().enumerate() {
                if index > 0 {
                    line = line.and(", ");
                }
                line = if v.data.app(app).is_some() {
                    line.link(app.clone(), Route::app(app))
                } else {
                    line.muted(format!("{app} (deleted)"))
                };
            }
            if apps.iter().all(|app| v.data.app(app).is_none()) {
                Cell::Lines(vec![
                    line,
                    Text::new().toned(Tone::Warn, "nothing any more: its apps are gone"),
                ])
            } else {
                line.into()
            }
        }
    }
}

fn tokens(v: &View) -> Block {
    const SOON_SECS: u64 = 7 * 86_400;
    let now = v.now();
    let rows = v.data.admin.tokens.iter().map(|token| {
        let expires: Cell = match token.expires {
            None => Text::new().toned(Tone::Warn, "never").into(),
            Some(at) if token.expired(now) => {
                let mut lines =
                    vec![Text::new().toned(Tone::Bad, format!("expired {}", v.ago(at)))];
                lines.extend(token.trouble.clone().map(text));
                Cell::Lines(lines)
            }
            Some(at) => {
                let left = at.duration_since(now).as_secs();
                let date = v.clock().date(at);
                if left <= SOON_SECS {
                    Cell::Lines(vec![
                        Text::new().toned(Tone::Warn, format!("in {}", clock::span(left.max(60)))),
                        Text::new().muted(format!("{date}. Replace it before then.")),
                    ])
                } else {
                    text(date).into()
                }
            }
        };
        let used: Cell = match token.last_used {
            None => Text::new().muted("never used").into(),
            Some(at) if now.duration_since(at).as_secs() >= UNUSED_DAYS * 86_400 => {
                Cell::Lines(vec![
                    Text::new().toned(Tone::Warn, v.ago(at)),
                    Text::new().muted("Revoke it if nothing needs it."),
                ])
            }
            Some(at) => text(v.ago(at)).into(),
        };
        Row::new(token.name.clone())
            .cell(Text::new().mono(token.name.clone()))
            .cell(token.kind.label())
            .cell(scope_cell(token, v))
            .cell(Cell::Lines(vec![
                text(token.by.clone()),
                // A token outlives the person who made it.
                if v.data.admin.person(&token.by).is_some() {
                    Text::new().muted(v.ago(token.created))
                } else {
                    Text::new().muted(format!("{}, no longer here", v.ago(token.created)))
                },
            ]))
            .cell(expires)
            .cell(used)
            .cell(Button::new("Revoke", Msg::Ask(token.name.clone())))
            .tone(if token.expired(now) {
                Tone::Quiet
            } else {
                Tone::Plain
            })
    });

    Card::new("Tokens")
        .with(
            Table::new(["Token", "For", "May", "Made by", "Expires", "Last used", ""])
                .rows(rows)
                .empty(Empty::new(
                    "No tokens yet",
                    text("A token lets a CI system, a monitoring service or an AI agent act on Havn without a person's login."),
                )),
        )
        .into()
}

/// How an AI agent gets to use Havn: where, and what its program is given.
fn connect(v: &View) -> Block {
    let address = format!("{}{AGENTS_AT}", v.data.system.installation.url);
    let configuration = format!(
        r#"{{
  "mcpServers": {{
    "havn": {{
      "type": "http",
      "url": "{address}",
      "headers": {{ "Authorization": "Bearer <token>" }}
    }}
  }}
}}"#
    );
    Card::new("Connect an agent")
        .aside(Text::new().muted("For every AI agent that speaks the Model Context Protocol (MCP)."))
        .with(facts([
            ("Address", Text::new().mono(address)),
            (
                "Token",
                text("Make one here for an AI agent, one for each agent. With Read only it can look at everything and change nothing."),
            ),
            (
                "Configuration",
                text("Give this to the agent's program, with the token's secret in place of <token>. Some programs name the parts a little differently."),
            ),
        ]))
        .with(Block::Code(configuration))
        .into()
}

fn agents() -> Block {
    Card::new("What an agent may do")
        .aside(Text::new().muted("The same as any other token, inside its scope."))
        .with(facts([
            (
                "Without asking",
                text("Read state and logs, deploy, restart, save variables, back up a database, and scale within the bounds an app sets. What it deploys runs with the app's secrets, so the code or image it chooses can read them."),
            ),
            (
                "Only after a person approves",
                text("Stopping or deleting something, going back to an older release, releasing variables, restoring over live data, a query that may change data, and loosening the rules. Running a command, and changing what a job, a process or the release command runs: a command can read the app's secrets. Linking a database or a bucket to an app, and restoring a backup to a new volume. The request waits under People until someone decides."),
            ),
            (
                "Never",
                text("Approve a request, its own or another agent's. Ask Havn for a secret value, make a storage key, or see what somebody else's command printed. Create or change tokens. Change who may sign in."),
            ),
        ]))
        .into()
}

fn dialog(state: &State, v: &View) -> Option<Dialog> {
    let name = state.asking.as_ref()?;
    let token = v.data.admin.token(name)?;
    let stops = match (&token.scope, token.kind) {
        (_, TokenKind::Agent) => "The agent that uses it can do nothing more, and what it asked for and still waits is dropped.".to_owned(),
        (Scope::Deploy(apps), _) => format!("Deploys to {} with this token are refused from now on.", apps.join(", ")),
        _ => "Whatever uses it is refused from now on.".to_owned(),
    };
    Some(Dialog {
        title: format!("Revoke {name}?"),
        body: vec![facts([
            ("Stops at once", text(stops)),
            (
                "Cannot be undone",
                text("A revoked token never works again. Make a new one to replace it."),
            ),
            (
                "Stays",
                text("Everything done with it, in the audit log, under its name."),
            ),
        ])],
        confirm: Button::send(format!("Revoke {name}"), Msg::Yes).danger(),
        cancel: Button::new("Cancel", Msg::No),
    })
}

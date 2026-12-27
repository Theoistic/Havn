//! What can start an app's deploys besides a person pressing "Deploy now":
//! the token Havn reads a private repository with, and the deploy hook, a
//! secret address that CI or a Git host's push webhook posts to. Part of
//! the Deploy page.

use crate::data::deploys::{Cmd, Source, Upstream};
use crate::data::{Command, Outcome};
use crate::kit::{Block, Button, Card, Field, FieldKind, Form, Notice, Text, Tone, facts, text};
use crate::ui::{Cx, View};

#[derive(Clone, Debug, Default)]
pub struct State {
    /// The token being typed, with the app it is for, while its form is
    /// open.
    pub token: Option<(String, String)>,
    /// The app a new deploy hook was asked for, until the answer comes.
    pub awaiting: Option<String>,
    /// A deploy hook that was just made: its app and its address. The
    /// address came with the answer, is kept nowhere else, and is shown
    /// until the person says they copied it.
    pub hook: Option<(String, String)>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    EditToken { app: String },
    TokenTyped(String),
    KeepToken,
    DropToken,
    ForgetToken { app: String },
    NewHook { app: String },
    RemoveHook { app: String },
    Copied,
}

pub fn update(state: &mut State, msg: Msg, cx: &mut Cx) {
    match msg {
        Msg::EditToken { app } => state.token = Some((app, String::new())),
        Msg::TokenTyped(typed) => {
            if let Some((_, token)) = &mut state.token {
                typed.trim().clone_into(token);
            }
        }
        Msg::KeepToken => {
            if let Some((app, token)) = &state.token
                && !token.is_empty()
            {
                cx.send(Cmd::SetToken {
                    app: app.clone(),
                    token: token.clone(),
                });
            }
        }
        Msg::DropToken => state.token = None,
        Msg::ForgetToken { app } => cx.send(Cmd::SetToken {
            app,
            token: String::new(),
        }),
        Msg::NewHook { app } => {
            state.hook = None;
            state.awaiting = Some(app.clone());
            cx.send(Cmd::NewHook { app });
        }
        Msg::RemoveHook { app } => {
            if state.hook.as_ref().is_some_and(|(shown, _)| *shown == app) {
                state.hook = None;
            }
            cx.send(Cmd::RemoveHook { app });
        }
        Msg::Copied => state.hook = None,
    }
}

pub fn done(state: &mut State, command: &Command, outcome: &Outcome, cx: &mut Cx) {
    match command {
        Command::Deploys(Cmd::SetToken { app, token }) if !token.is_empty() => {
            if outcome.is_ok() && state.token.as_ref().is_some_and(|(typed, _)| typed == app) {
                state.token = None;
            }
        }
        Command::Deploys(Cmd::NewHook { app }) => {
            let address = outcome
                .as_ref()
                .ok()
                .and_then(|receipt| receipt.value.clone());
            // An answer for a page that was left meanwhile: the address
            // came with it and nobody can see it now. Nothing keeps a copy.
            if state.awaiting.as_deref() != Some(app.as_str()) {
                if address.is_some() {
                    cx.say(
                        Tone::Bad,
                        format!(
                            "The deploy hook of {app} was made after you left its page, so its address was never shown, and Havn keeps no copy. Make a new one on the Deploy page of {app}."
                        ),
                    );
                }
                return;
            }
            state.awaiting = None;
            state.hook = address.map(|address| (app.clone(), address));
        }
        _ => {}
    }
}

/// The cards for `app`'s Deploy page, whose source is `source`.
pub fn cards(state: &State, app: &str, source: Source, v: &View) -> Vec<Block> {
    let upstream = v.data.work.upstream(app);
    let mut cards = Vec::new();
    if let Some((_, address)) = state.hook.as_ref().filter(|(made, _)| made == app) {
        cards.push(new_hook(address));
    }
    if source == Source::Repository {
        cards.push(token(state, app, &upstream, v));
    }
    cards.push(hook(app, source, &upstream, v));
    cards
}

fn token(state: &State, app: &str, upstream: &Upstream, v: &View) -> Block {
    let sending =
        v.sending(|c| matches!(c, Command::Deploys(Cmd::SetToken { app: to, .. }) if to == app));
    let card = Card::new("Private repository");
    if let Some((_, typed)) = state.token.as_ref().filter(|(to, _)| to == app) {
        return card
            .with(Form {
                fields: vec![
                    Field::new("Access token", typed.clone(), |typed| Msg::TokenTyped(typed).into())
                        .kind(FieldKind::Secret)
                        .help("A token that may read the repository. Write user:token where the host wants a user name with it, as Bitbucket does."),
                ],
                submit: Button::send("Keep the token", Msg::KeepToken)
                    .primary()
                    .busy_if(sending)
                    .unless(typed.is_empty(), "Type or paste the token first."),
                cancel: Some(Button::new("Cancel", Msg::DropToken).quiet()),
                note: Some(text("It is locked with Havn's key and never shown again, here or anywhere.")),
            })
            .into();
    }
    let edit = Msg::EditToken {
        app: app.to_owned(),
    };
    if upstream.token {
        card.with(text("A token is kept, locked with Havn's key. It is never shown again; give a new one to replace it."))
            .action(Button::new("Replace", edit))
            .action(Button::send("Forget it", Msg::ForgetToken { app: app.to_owned() }).busy_if(sending))
            .into()
    } else {
        card.with(text("No token: Havn reads the repository as anyone may. A private repository needs a token that may read it."))
            .action(Button::new("Give a token", edit))
            .into()
    }
}

fn hook(app: &str, source: Source, upstream: &Upstream, v: &View) -> Block {
    let sending = v.sending(|c| {
        matches!(c, Command::Deploys(Cmd::NewHook { app: of } | Cmd::RemoveHook { app: of }) if of == app)
    });
    let card = Card::new("Deploy hook");
    let new = Msg::NewHook {
        app: app.to_owned(),
    };
    match upstream.hook {
        Some(made) => card
            .with(facts([
                ("Made", text(v.at(made))),
                ("Address", text("Shown once, when it was made. If it is lost, make a new one: the old one stops working.")),
            ]))
            .with(Text::new().muted(if source == Source::Image {
                "A POST to it deploys the image above. A push webhook from GitHub, GitLab or Gitea does so too, whichever branch was pushed."
            } else {
                "A POST to it deploys the source above. A push webhook from GitHub, GitLab or Gitea about another branch than the one deployed is answered and ignored."
            }))
            .action(Button::send("Make a new address", new).busy_if(sending))
            .action(Button::send("Remove", Msg::RemoveHook { app: app.to_owned() }).busy_if(sending))
            .into(),
        None => card
            .with(text(
                "A secret address that deploys this app when something posts to it: a CI job that has pushed an image, or a push webhook from GitHub, GitLab or Gitea.",
            ))
            .action(Button::send("Make a deploy hook", new).busy_if(sending))
            .into(),
    }
}

fn new_hook(address: &str) -> Block {
    Card::new("The new deploy hook")
        .tone(Tone::Warn)
        .with(Notice::new(
            Tone::Warn,
            Text::new()
                .toned(Tone::Warn, "Copy it now. ")
                .and("This is the only time the address is shown: Havn keeps no copy it could show again."),
        ))
        .with(Block::Code(address.to_owned()))
        .with(Text::new().muted("From CI, or anything else that can send a request:"))
        .with(Block::Code(format!("curl -X POST {address}")))
        .with(vec![Button::new("I have copied it", Msg::Copied).primary()])
        .into()
}

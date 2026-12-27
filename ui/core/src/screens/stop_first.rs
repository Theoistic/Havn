//! Whether the old containers of an app stop before the new ones start: the
//! switch for that on the Deploy page, and what other pages say because of it.

use crate::data::apps::App;
use crate::data::config::Cmd;
use crate::data::deploys::stop_first::MEANWHILE;
use crate::data::{Command, Outcome};
use crate::kit::{Block, Button, Card, Notice, Switch, Tone, text};
use crate::ui::{Cx, View};

#[derive(Clone, Debug, Default)]
pub struct State;

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    Set { app: String, on: bool },
}

pub fn update(_state: &mut State, msg: Msg, cx: &mut Cx) {
    match msg {
        Msg::Set { app, on } => cx.send(Cmd::SetStopFirst { app, on }),
    }
}

pub fn done(_state: &mut State, _command: &Command, _outcome: &Outcome, _cx: &mut Cx) {}

/// The card for `app`'s Deploy page.
pub fn card(app: &str, v: &View) -> Block {
    let on = v.data.config.stops_first(app);
    let sending = v.sending(|command| {
        matches!(command, Command::Config(Cmd::SetStopFirst { app: to, .. }) if to == app)
    });
    let button = Button::send(
        "Stop the old containers first",
        Msg::Set {
            app: app.to_owned(),
            on: !on,
        },
    );
    let note = if on {
        format!(
            "On: each deploy stops the old containers and then starts the new ones. {MEANWHILE} If the new release fails, the old one starts again."
        )
    } else {
        "Off: the new containers start beside the old ones, and take over once they are healthy. Turn it on for a program that does not start while another copy has its files open.".to_owned()
    };
    Card::new("The old release")
        .with(Switch {
            on,
            button: button.busy_if(sending),
            note: Some(text(note)),
        })
        .into()
}

/// Whether the next deploy of `app` stops what runs before it starts the new
/// release.
pub fn stops(app: &App, v: &View) -> bool {
    app.runs() && v.data.config.stops_first(&app.name)
}

/// Said before something that restarts `apps` with a new release: which of
/// them nobody can use meanwhile.
pub fn warning(apps: &[String], v: &View) -> Option<Notice> {
    let down: Vec<&str> = apps
        .iter()
        .filter_map(|name| v.data.app(name))
        .filter(|app| stops(app, v))
        .map(|app| app.name.as_str())
        .collect();
    if down.is_empty() {
        return None;
    }
    let (stop, its) = if down.len() == 1 {
        ("stops", "its")
    } else {
        ("stop", "their")
    };
    let line = format!(
        "{} {stop} before {its} new release starts. {MEANWHILE}",
        down.join(" and ")
    );
    Some(Notice::new(Tone::Warn, line))
}

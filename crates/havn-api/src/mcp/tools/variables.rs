//! An app's variables. The value of a secret goes in and never comes out.

use std::collections::BTreeMap;

use havn_ui_contract::clock::iso;
use havn_ui_contract::data::Snapshot;
use havn_ui_contract::data::admin::RequestState;
use havn_ui_contract::data::config::{AppConfig, Change, Cmd, Staged, Variable};
use serde::Serialize;

use super::super::answer::{Answer, Cuts, Reply, short};
use super::super::args::{Kind, Param};
use super::{APP, Call, Effect, REASON, Run, Tool};

const MOST: usize = 200;

pub(super) const LIST: Tool = Tool {
    name: "list_variables",
    title: "List an app's variables",
    says: "The variables an app runs with, and the changes that were saved and wait to be released. Of a secret only the name is told, never the value.",
    params: &[APP],
    effect: Effect::Reads,
    run: Run::AtOnce(list),
};

pub(super) const SET: Tool = Tool {
    name: "set_variables",
    title: "Change an app's variables",
    says: "Saves changes to an app's variables. The app goes on with the old values until release_variables makes them live. Several changes belong in one call.",
    params: &[
        APP,
        Param::optional(
            "variables",
            Kind::Texts,
            "Names and their new values. A secret stays one, and a new name that looks like one, such as API_KEY, is kept as a secret; the answer says which.",
        ),
        Param::optional(
            "secrets",
            Kind::Texts,
            "The same, for values to keep secret: Havn seals them and shows them to no agent again.",
        ),
        Param::optional("remove", Kind::Names, "Names of variables to remove."),
    ],
    effect: Effect::Changes,
    run: Run::AtOnce(set),
};

pub(super) const RELEASE: Tool = Tool {
    name: "release_variables",
    title: "Make changed variables live",
    says: "Makes every saved change to an app's variables live, those of other people too, with a new release of the app. list_variables shows them. Waits for a person to approve it.",
    params: &[APP, REASON],
    effect: Effect::Interrupts,
    run: Run::AtOnce(release),
};

#[derive(Serialize)]
struct Variables<'a> {
    app: &'a str,
    variables: Vec<Line<'a>>,
    waiting_for_release: Vec<Pending<'a>>,
}

#[derive(Serialize)]
struct Line<'a> {
    name: &'a str,
    /// Left out for a secret.
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<String>,
    secret: bool,
    /// Why Havn sets it itself, if it does.
    #[serde(skip_serializing_if = "Option::is_none")]
    set_by_havn: Option<&'a str>,
    changed_by: &'a str,
    changed: String,
}

#[derive(Serialize)]
struct Pending<'a> {
    name: &'a str,
    change: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<String>,
    by: &'a str,
    saved: String,
}

fn list(call: &Call<'_>) -> Reply {
    let data = call.see();
    let app = call.known_app(&data)?.name.as_str();
    let config = data.config.get(app);
    let mut cuts = Cuts::default();
    let body = Variables {
        app,
        variables: cuts.first("variables", config.variables.iter().map(line), MOST),
        waiting_for_release: cuts.first(
            "waiting_for_release",
            config.staged.iter().map(pending),
            MOST,
        ),
    };
    Answer::new(&data, body)
        .outside("the values were written by people and programs")
        .cut(cuts)
        .reply()
}

fn line(variable: &Variable) -> Line<'_> {
    Line {
        name: &variable.name,
        value: (!variable.secret).then(|| short(&variable.value)),
        secret: variable.secret,
        set_by_havn: variable.managed.as_deref(),
        changed_by: &variable.changed_by,
        changed: iso(variable.changed_at),
    }
}

fn pending(staged: &Staged) -> Pending<'_> {
    let (change, value) = match &staged.change {
        Change::Set { secret: true, .. } => ("set a secret", None),
        Change::Set { value, .. } => ("set", Some(short(value))),
        Change::Remove { .. } => ("remove", None),
    };
    Pending {
        name: staged.change.name(),
        change,
        value,
        by: &staged.by,
        saved: iso(staged.at),
    }
}

fn set(call: &Call<'_>) -> Reply {
    let app = call.app();
    let before = call.see();
    let config = before.config.get(app);
    // By name, so that one given twice is changed once, as the last says.
    let mut changes = BTreeMap::new();
    for (name, value) in call.args.texts("variables") {
        changes.insert(name, set_to(name, value, config.is_kept_secret(name)));
    }
    for (name, value) in call.args.texts("secrets") {
        changes.insert(name, set_to(name, value, true));
    }
    for name in call.args.names("remove") {
        let name = name.trim();
        changes.insert(
            name,
            Change::Remove {
                name: name.to_owned(),
            },
        );
    }
    let names: Vec<&str> = changes.keys().copied().collect();
    let mut receipt = call.send(Cmd::Stage {
        app: app.to_owned(),
        changes: changes.into_values().collect(),
    })?;

    let after = call.see();
    let pending = after.config.get(app);
    let is_secret = |name: &&str| {
        let staged = pending.staged(name);
        staged.is_some_and(|staged| matches!(staged.change, Change::Set { secret: true, .. }))
    };
    let given = call.args.texts("variables").map(|(name, _)| name);
    let kept_secret: Vec<&str> = given.filter(is_secret).collect();
    let mut said: Vec<String> = receipt.note.take().into_iter().collect();
    said.extend(became_of(&names, &config, &pending));
    if !kept_secret.is_empty() {
        said.push(format!(
            "Kept as a secret, never shown again: {}.",
            kept_secret.join(", ")
        ));
    }
    said.extend(no_longer_asked(call, &before, &after));
    receipt.note = Some(said.join(" "));
    call.became(receipt, "Saved.")
}

fn set_to(name: &str, value: &str, secret: bool) -> Change {
    Change::Set {
        name: name.to_owned(),
        value: value.to_owned(),
        secret,
    }
}

/// What the changes to `names` came to, from the settings `before` them and
/// `after`: one that leaves a variable as it is live is not kept.
fn became_of(names: &[&str], before: &AppConfig, after: &AppConfig) -> Vec<String> {
    let (waiting, live): (Vec<&str>, Vec<&str>) =
        names.iter().partition(|name| after.staged(name).is_some());
    let (dropped, unchanged): (Vec<&str>, Vec<&str>) =
        live.iter().partition(|name| before.staged(name).is_some());
    [
        (
            waiting,
            "Saved, for the app to use once release_variables made it live",
        ),
        (
            dropped,
            "The pending change is taken back, and the app keeps what it has",
        ),
        (
            unchanged,
            "Nothing was saved, because the app has it like this already",
        ),
    ]
    .into_iter()
    .filter(|(names, _)| !names.is_empty())
    .map(|(names, what)| format!("{what}: {}.", names.join(", ")))
    .collect()
}

/// The requests of this token that ended with what it just changed: a person
/// would have released something else than it asked for.
fn no_longer_asked(call: &Call<'_>, before: &Snapshot, after: &Snapshot) -> Vec<String> {
    let own = before
        .admin
        .waiting()
        .filter(|request| request.agent == call.actor.name);
    own.filter_map(|request| match &after.admin.request(request.id)?.state {
        RequestState::Lapsed { why } => {
            Some(format!("Request {} no longer stands: {why}", request.id))
        }
        _ => None,
    })
    .collect()
}

fn release(call: &Call<'_>) -> Reply {
    let app = call.app().to_owned();
    let seen = call.see().config.get(&app).staged_rev;
    call.ask(Cmd::Release { app, seen }, |data, app| {
        data.may_release(&app.name, seen, &call.actor.name)
    })
}

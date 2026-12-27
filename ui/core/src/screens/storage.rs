//! Object storage: buckets and access keys.

mod copies;
mod dialogs;

use havn_types::{ByteSize, Timestamp};

use crate::data::market::Category;
use crate::data::storage::{
    Bucket, Cmd, Data, Key, LIFECYCLE_DAYS, LIMIT_GIB, REGION, SECRET_SECS, UNREACHABLE_FROM_APPS,
    bucket_name_problem, key_label_problem,
};
use crate::data::{Command, Outcome, Why};
use crate::kit::{
    Block, Button, Card, Chip, Empty, Field, FieldKind, Form, Meter, Notice, Page, Row, Table,
    Text, Tone, facts, text,
};
use crate::route::Route;
use crate::screens::stop_first;
use crate::ui::{Cx, View};
use crate::{Pressure, format};

use self::dialogs::dialog;
use super::app_links;
use super::system::held_back;

/// Days without use after which a key is called out.
const UNUSED_DAYS: u64 = 90;

/// A question that is open. Each names the bucket or key it is about, so
/// it can never be answered for another one.
#[derive(Clone, Debug, PartialEq)]
pub enum Asking {
    /// Make the bucket public (`true`) or private.
    Public(String, bool),
    Empty(String),
    Delete(String),
    /// Delete objects of the bucket once they are this many days old.
    Lifecycle(String, u32),
    Rotate(String),
    Revoke(String),
    /// Copy the bucket no more.
    StopCopying(String),
    /// Put the bucket back to how it was then.
    PutBack(String, Timestamp),
    /// Take the bucket's key and variables away from the app.
    Unlink {
        bucket: String,
        app: String,
    },
}

#[derive(Clone, Debug, Default)]
pub struct State {
    /// The name typed for a new bucket.
    pub name: String,
    pub name_tried: bool,
    pub name_refused: Option<String>,
    /// The bucket whose settings are open.
    pub managing: Option<String>,
    /// Days typed for the lifecycle rule.
    pub days: String,
    pub days_tried: bool,
    /// GiB typed for the size limit.
    pub limit: String,
    pub limit_tried: bool,
    pub asking: Option<Asking>,
    /// What was typed to confirm emptying a bucket.
    pub typed: String,
    pub key_label: String,
    /// The bucket a new key opens; empty for every bucket.
    pub key_bucket: String,
    /// A new key may only read and list.
    pub key_read_only: bool,
    pub key_tried: bool,
    /// The app picked to link to the bucket whose settings are open.
    pub link: String,
    /// The key whose new secret was asked for on this visit. A secret is
    /// only ever shown to the visit that made it.
    pub made_here: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    Name(String),
    CreateBucket,
    Manage(String),
    CloseManage,
    Days(String),
    AskLifecycle {
        name: String,
    },
    ClearLifecycle {
        name: String,
    },
    Limit(String),
    SaveLimit {
        name: String,
    },
    ClearLimit {
        name: String,
    },
    Ask(Asking),
    Typed(String),
    Yes,
    No,
    KeyLabel(String),
    KeyBucket(String),
    /// `read` or `write`.
    KeyAccess(String),
    CreateKey,
    Copied,
    PickApp(String),
    Link {
        bucket: String,
        app: String,
    },
    /// Copy the bucket every night from now on.
    CopyNightly(String),
    CopyNow(String),
}

fn days_problem(typed: &str) -> Result<u32, String> {
    match typed.trim().parse::<u32>() {
        Ok(days) if LIFECYCLE_DAYS.contains(&days) => Ok(days),
        _ => Err(format!(
            "A whole number of days, from {} to {}.",
            LIFECYCLE_DAYS.start(),
            LIFECYCLE_DAYS.end()
        )),
    }
}

/// The limit typed for `bucket`, in GiB, or why it will not do.
fn limit_problem(typed: &str, bucket: &Bucket) -> Result<u64, String> {
    let range = format!(
        "A whole number of GiB, from {} to {}.",
        LIMIT_GIB.start(),
        LIMIT_GIB.end()
    );
    match typed.trim().parse::<u64>() {
        Ok(gib) if !LIMIT_GIB.contains(&gib) => Err(range),
        Ok(gib) if ByteSize::gib(gib) < bucket.size => Err(format!(
            "It already holds {}, so the limit cannot be below that.",
            format::bytes(bucket.size)
        )),
        Ok(gib) => Ok(gib),
        Err(_) => Err(range),
    }
}

pub fn update(state: &mut State, msg: Msg, cx: &mut Cx) {
    let snapshot = cx.data;
    let data = &snapshot.storage;
    match msg {
        Msg::Limit(limit) => state.limit = limit,
        Msg::SaveLimit { name } => {
            state.limit_tried = true;
            if let Some(bucket) = data.bucket(&name)
                && let Ok(gib) = limit_problem(&state.limit, bucket)
            {
                cx.send(Cmd::SetLimit {
                    name,
                    gib: Some(gib),
                });
            }
        }
        Msg::ClearLimit { name } => cx.send(Cmd::SetLimit { name, gib: None }),
        Msg::Name(name) => {
            state.name = name.trim().to_lowercase();
            state.name_refused = None;
        }
        Msg::CreateBucket => {
            state.name_tried = true;
            if bucket_name_problem(&state.name, data).is_none() {
                cx.send(Cmd::CreateBucket {
                    name: state.name.clone(),
                });
            }
        }
        Msg::Manage(name) => {
            state.managing = Some(name);
            state.days.clear();
            state.days_tried = false;
            state.limit.clear();
            state.limit_tried = false;
        }
        Msg::CloseManage => state.managing = None,
        Msg::Days(days) => state.days = days,
        Msg::AskLifecycle { name } => {
            state.days_tried = true;
            if let Ok(days) = days_problem(&state.days) {
                state.asking = Some(Asking::Lifecycle(name, days));
            }
        }
        Msg::ClearLifecycle { name } => cx.send(Cmd::SetLifecycle { name, days: None }),
        Msg::CopyNightly(name) => cx.send(Cmd::SetCopied { name, on: true }),
        Msg::CopyNow(name) => cx.send(Cmd::CopyNow { name }),
        Msg::Ask(asking) => {
            state.asking = Some(asking);
            state.typed.clear();
        }
        Msg::Typed(typed) => state.typed = typed,
        Msg::No => {
            state.asking = None;
            state.typed.clear();
        }
        Msg::Yes => {
            let Some(asking) = state.asking.take() else {
                return;
            };
            let typed = std::mem::take(&mut state.typed);
            match asking {
                Asking::Public(name, on) => cx.send(Cmd::SetPublic { name, on }),
                Asking::Empty(name) => {
                    // Emptying wants the name typed, whatever the button looked like.
                    if typed.trim() == name {
                        cx.send(Cmd::EmptyBucket { name });
                    } else {
                        state.asking = Some(Asking::Empty(name));
                    }
                }
                Asking::Delete(name) => cx.send(Cmd::DeleteBucket { name }),
                Asking::Lifecycle(name, days) => cx.send(Cmd::SetLifecycle {
                    name,
                    days: Some(days),
                }),
                Asking::Rotate(id) => cx.send(Cmd::RotateKey { id }),
                Asking::Revoke(id) => cx.send(Cmd::RevokeKey { id }),
                Asking::StopCopying(name) => cx.send(Cmd::SetCopied { name, on: false }),
                Asking::PutBack(name, to) => cx.send(Cmd::PutBack { name, to }),
                Asking::Unlink { bucket, app } => cx.send(Cmd::Unlink { bucket, app }),
            }
        }
        Msg::KeyLabel(label) => state.key_label = label,
        Msg::KeyBucket(bucket) => state.key_bucket = bucket,
        Msg::KeyAccess(access) => state.key_read_only = access == "read",
        Msg::PickApp(app) => state.link = app,
        Msg::Link { bucket, app } => cx.send(Cmd::Link { bucket, app }),
        Msg::CreateKey => {
            state.key_tried = true;
            // A bucket deleted while the form was open is not asked for.
            let bucket = if data.bucket(&state.key_bucket).is_some() {
                state.key_bucket.clone()
            } else {
                String::new()
            };
            if key_label_problem(&state.key_label).is_none() {
                cx.send(Cmd::CreateKey {
                    label: state.key_label.trim().to_owned(),
                    bucket,
                    read_only: state.key_read_only,
                });
            }
        }
        Msg::Copied => {
            state.made_here = None;
            cx.send(Cmd::ForgetSecret);
        }
    }
}

pub fn done(state: &mut State, command: &Command, outcome: &Outcome, cx: &mut Cx) {
    let Command::Storage(command) = command else {
        return;
    };
    match (command, outcome) {
        (Cmd::CreateBucket { .. }, Ok(_)) => {
            state.name.clear();
            state.name_tried = false;
        }
        (Cmd::CreateBucket { .. }, Err(refusal)) => {
            if matches!(refusal.why, Why::Conflict | Why::Invalid) {
                state.name_refused = Some(refusal.message.clone());
            }
        }
        (Cmd::CreateKey { .. } | Cmd::RotateKey { .. }, Ok(_)) => {
            // The snapshot that came with the answer carries the secret.
            state.made_here = cx.data.storage.fresh.as_ref().map(|fresh| fresh.id.clone());
            state.key_label.clear();
            state.key_read_only = false;
            state.key_tried = false;
        }
        (Cmd::DeleteBucket { name }, Ok(_)) => {
            if state.managing.as_deref() == Some(name.as_str()) {
                state.managing = None;
            }
        }
        (Cmd::SetLifecycle { .. }, Ok(_)) => {
            state.days.clear();
            state.days_tried = false;
        }
        (Cmd::SetLimit { .. }, Ok(_)) => {
            state.limit.clear();
            state.limit_tried = false;
        }
        _ => {}
    }
}

fn size_cell(bucket: &Bucket) -> crate::kit::Cell {
    match (bucket.limit, bucket.fullness()) {
        (Some(limit), Some(share)) => Meter {
            ratio: share,
            label: format!("{} of {}", format::bytes(bucket.size), format::bytes(limit)),
            tone: Pressure::of(Some(share)).tone(),
        }
        .into(),
        _ => text(format::bytes(bucket.size)).into(),
    }
}

/// Whether this server serves no object storage.
fn off(v: &View) -> bool {
    v.data.capabilities.server && v.data.storage.endpoint.is_none()
}

pub fn view(state: &State, v: &View) -> Page {
    let data = &v.data.storage;
    let mut page = Page::new("Object storage")
        .crumb("Databases", Route::Databases)
        .summary("Buckets for files, pictures and exports, spoken to with the S3 protocol.")
        .action(Button::go(
            "Marketplace",
            Route::Market(Some(Category::Files)),
        ));
    if let Some(notice) = held_back(v) {
        page = page.notice(notice);
    }
    if off(v) {
        page = page.notice(Notice::new(
            Tone::Warn,
            Text::new()
                .toned(Tone::Warn, "Object storage is off on this server. ")
                .and("Start Havn with ")
                .mono("--storage")
                .and(", or set ")
                .mono("storage_listen")
                .and(" in havn.toml, to turn it on."),
        ));
    }

    if let Some(notice) = copies::cannot_tidy(data, v) {
        page = page.notice(notice);
    }

    for bucket in &data.buckets {
        if bucket.fullness().is_some_and(|share| share >= 1.0) {
            page = page.notice(
                Notice::new(
                    Tone::Bad,
                    Text::new().toned(Tone::Bad, format!("{} is full. ", bucket.name)).and(
                        "Uploads to it are refused until something is deleted or its limit is raised. What is in it is safe.",
                    ),
                )
                .action(Button::new("Raise its limit", Msg::Manage(bucket.name.clone()))),
            );
        } else if bucket.nearly_full() {
            page = page.notice(
                Notice::new(
                    Tone::Warn,
                    Text::new()
                        .toned(Tone::Warn, format!("{} is nearly full: ", bucket.name))
                        .and(format!(
                            "{} of {}. When it is full, uploads are refused.",
                            format::bytes(bucket.size),
                            bucket.limit.map_or_else(String::new, format::bytes)
                        )),
                )
                .action(Button::new(
                    "Raise its limit",
                    Msg::Manage(bucket.name.clone()),
                )),
            );
        }
        if bucket.public {
            page = page.notice(
                Notice::new(
                    Tone::Warn,
                    Text::new()
                        .toned(Tone::Warn, format!("{} is public. ", bucket.name))
                        .and(format!(
                            "Anyone who has the address can read all {} objects in it, without a key. That is right for pictures on a web page and wrong for almost everything else.",
                            bucket.objects
                        )),
                )
                .action(Button::new("Manage", Msg::Manage(bucket.name.clone()))),
            );
        }
    }

    let mut wide = Vec::new();
    // A secret is shown once, and only on the visit that made it.
    if let Some(fresh) = data
        .fresh
        .as_ref()
        .filter(|fresh| state.made_here.as_deref() == Some(fresh.id.as_str()))
    {
        wide.push(
            Card::new(format!("The secret of {}", fresh.id))
                .aside(Text::new().toned(Tone::Warn, "Shown this once"))
                .with(Block::Code(format!("Access key: {}\nSecret:     {}", fresh.id, fresh.secret)))
                .with(text(format!(
                    "Copy it now: this card goes away after {} minutes. Havn keeps the secret locked with its key and does not show it again: if it is lost, rotate the key to get a new one.",
                    SECRET_SECS / 60
                )))
                .with(vec![Button::send("I have copied it", Msg::Copied).primary()])
                .into(),
        );
    }
    wide.push(buckets(state, data, v));
    if let Some(bucket) = state.managing.as_deref().and_then(|name| data.bucket(name)) {
        wide.push(manage(state, bucket, v));
    }
    wide.push(keys(state, data, v));

    let mut side = vec![new_bucket(state, data, v)];
    side.extend(connecting(data));
    side.push(whereabouts(data, v));
    page.with(Block::Columns { wide, side })
        .dialog(dialog(state, data, v))
}

fn buckets(state: &State, data: &Data, v: &View) -> Block {
    let rows = data.buckets.iter().map(|bucket| {
        Row::new(bucket.name.clone())
            .cell(Text::new().mono(bucket.name.clone()))
            .cell(size_cell(bucket))
            .cell(bucket.objects.to_string())
            .cell(app_links(&bucket.apps, "no app", v))
            .cell(if bucket.public {
                Chip::new(Tone::Warn, "Public")
            } else {
                Chip::new(Tone::Quiet, "Private")
            })
            .cell(copies::last(bucket, v))
            .cell(
                Button::new("Manage", Msg::Manage(bucket.name.clone())).unless(
                    state.managing.as_deref() == Some(bucket.name.as_str()),
                    "Its settings are open below.",
                ),
            )
            .tone(if state.managing.as_deref() == Some(bucket.name.as_str()) {
                Tone::Info
            } else {
                Tone::Plain
            })
    });
    let columns = [
        "Bucket",
        "Size",
        "Objects",
        "Used by",
        "Access",
        "Last copy",
        "",
    ];
    Card::new("Buckets")
        .with(
            Table::new(columns)
                .numbers(&[2])
                .rows(rows)
                .empty(Empty::new(
                    "No buckets yet",
                    Text::new()
                        .and("A bucket holds files for an app: uploads, pictures, exports. Create one beside this, or with ")
                        .mono("havn storage:create <name>")
                        .and("."),
                )),
        )
        .into()
}

fn new_bucket(state: &State, data: &Data, v: &View) -> Block {
    let sending =
        v.sending(|command| matches!(command, Command::Storage(Cmd::CreateBucket { .. })));
    let problem = if state.name.is_empty() && !state.name_tried {
        None
    } else {
        state
            .name_refused
            .clone()
            .or_else(|| bucket_name_problem(&state.name, data))
    };
    Card::new("New bucket")
        .with(Form {
            fields: vec![
                Field::new("Name", state.name.clone(), |typed| Msg::Name(typed).into())
                    .placeholder("invoice-pdfs")
                    .help("3 to 63 lower-case letters, digits and dashes. It is part of every object's address and cannot be changed.")
                    .error(problem),
            ],
            submit: Button::send("Create bucket", Msg::CreateBucket)
                .primary()
                .busy_if(sending)
                .unless(off(v), "Object storage is off on this server."),
            cancel: None,
            note: Some(text("A new bucket is private and empty. An app needs a key to use it.")),
        })
        .into()
}

fn manage(state: &State, bucket: &Bucket, v: &View) -> Block {
    let name = &bucket.name;
    let users = v.data.still_there(&bucket.apps);
    let age_days = v.now().duration_since(bucket.created).as_secs() / 86_400;
    let days_error = if state.days_tried || !state.days.trim().is_empty() {
        days_problem(&state.days).err()
    } else {
        None
    };

    let mut card = Card::new(format!("Settings of {name}"))
        .aside(Text::new().muted(format!("Created {} days ago", age_days)))
        .action(Button::new("Close", Msg::CloseManage).quiet())
        .with(facts([
            (
                "Access",
                if bucket.public {
                    Text::new().toned(Tone::Warn, "Public: ").and(
                        "anyone with the address reads its objects. Writing still needs a key.",
                    )
                } else {
                    text("Private: nothing is read or written without a key.")
                },
            ),
            (
                "Deleted by age",
                match bucket.expire_days {
                    Some(days) => text(format!(
                        "Objects are deleted once they are {days} days old, every night."
                    )),
                    None => text("Nothing is deleted by itself."),
                },
            ),
        ]))
        .with(vec![Button::new(
            if bucket.public {
                "Make it private"
            } else {
                "Make it public"
            },
            Msg::Ask(Asking::Public(name.clone(), !bucket.public)),
        )]);
    if let Some(why) = &bucket.expiry_failing {
        card = card.with(Notice::new(
            Tone::Bad,
            Text::new()
                .toned(Tone::Bad, "Deleting by age did not work last night: ")
                .and(format!("{why}. What is left is tried again tonight.")),
        ));
    }
    card = card.with(Form {
        fields: vec![
            Field::new(
                "Delete objects older than, in days",
                state.days.clone(),
                |typed| Msg::Days(typed).into(),
            )
            .kind(FieldKind::Number)
            .placeholder("365")
            .error(days_error),
        ],
        submit: Button::new("Set the rule", Msg::AskLifecycle { name: name.clone() }),
        cancel: bucket.expire_days.map(|_| {
            Button::send(
                "Stop deleting by age",
                Msg::ClearLifecycle { name: name.clone() },
            )
            .quiet()
        }),
        note: Some(text("You are asked once more before the rule is set.")),
    });

    let limit_error = if state.limit_tried || !state.limit.trim().is_empty() {
        limit_problem(&state.limit, bucket).err()
    } else {
        None
    };
    let saving = v.sending(
        |command| matches!(command, Command::Storage(Cmd::SetLimit { name: n, .. }) if n == name),
    );
    card = card.with(Form {
        fields: vec![
            Field::new("Size limit, in GiB", state.limit.clone(), |typed| Msg::Limit(typed).into())
                .kind(FieldKind::Number)
                .placeholder(match bucket.limit {
                    Some(limit) => format!("now {}", format::bytes(limit)),
                    None => "no limit now".to_owned(),
                })
                .help("Uploads past the limit are refused. Nothing that is in the bucket is ever deleted for it.")
                .error(limit_error),
        ],
        submit: Button::send("Save the limit", Msg::SaveLimit { name: name.clone() }).busy_if(saving),
        cancel: bucket
            .limit
            .map(|_| Button::send("Remove the limit", Msg::ClearLimit { name: name.clone() }).quiet()),
        note: None,
    });
    card = linking(card, state, bucket, v);
    card = copies::card(card, bucket, v);

    card = card.with(vec![
        Button::new("Empty it", Msg::Ask(Asking::Empty(name.clone())))
            .danger()
            .unless(off(v), "Object storage is off on this server.")
            .unless(bucket.objects == 0, "It is already empty."),
        Button::new("Delete the bucket", Msg::Ask(Asking::Delete(name.clone())))
            .danger()
            .unless(off(v), "Object storage is off on this server.")
            .unless(
                !users.is_empty(),
                format!(
                    "{} uses it. A bucket cannot be deleted while an app uses it.",
                    users.join(" and ")
                ),
            )
            .unless(
                bucket.objects > 0,
                format!("It still holds {} objects. Empty it first.", bucket.objects),
            ),
    ]);
    card.into()
}

/// The apps linked to `bucket`, and a way to link another.
fn linking(card: Card, state: &State, bucket: &Bucket, v: &View) -> Card {
    let name = &bucket.name;
    let rows = v.data.still_there(&bucket.apps).into_iter().map(|app| {
        Row::new(app.clone())
            .cell(Text::new().link(app.clone(), Route::app(&app)))
            .cell(Button::new(
                "Unlink",
                Msg::Ask(Asking::Unlink {
                    bucket: name.clone(),
                    app,
                }),
            ))
    });
    let mut card = card.with(Table::new(["Apps using it", ""]).rows(rows).empty(Empty::new(
        "No app uses it",
        text("Link one and it gets its own key and S3_ENDPOINT, S3_BUCKET, S3_ACCESS_KEY_ID and S3_SECRET_ACCESS_KEY, with the AWS_* names beside them, on its next release."),
    )));
    if !v.data.storage.reachable_from_apps() {
        card = card.with(Notice::new(Tone::Warn, UNREACHABLE_FROM_APPS));
    }
    // An app is linked to one bucket at most.
    let candidates: Vec<String> = v
        .data
        .apps
        .iter()
        .filter(|app| v.data.storage.linked(&app.name).is_none())
        .map(|app| app.name.clone())
        .collect();
    let Some(first) = candidates.first() else {
        return card
            .with(Text::new().muted("Every app uses a bucket already, or there are no apps."));
    };
    let picked = candidates
        .iter()
        .find(|app| **app == state.link)
        .unwrap_or(first)
        .clone();
    let sending = v.sending(
        |command| matches!(command, Command::Storage(Cmd::Link { bucket: b, .. }) if b == name),
    );
    if let Some(warning) = stop_first::warning(std::slice::from_ref(&picked), v) {
        card = card.with(warning);
    }
    card.with(Form {
        fields: vec![
            Field::new("Link an app", picked.clone(), |typed| {
                Msg::PickApp(typed).into()
            })
            .select(candidates.iter().map(|app| (app.clone(), app.clone()))),
        ],
        submit: Button::send(
            "Link",
            Msg::Link {
                bucket: name.clone(),
                app: picked,
            },
        )
        .busy_if(sending)
        .unless(off(v), "Object storage is off on this server."),
        cancel: None,
        note: Some(text("The app is restarted to pick the key up.")),
    })
}

fn keys(state: &State, data: &Data, v: &View) -> Block {
    let rows = data.keys.iter().map(|key| {
        let last_used = match key.last_used {
            None => Text::new().toned(Tone::Warn, "never"),
            Some(at) if v.now().duration_since(at).as_secs() > UNUSED_DAYS * 86_400 => Text::new()
                .toned(Tone::Warn, v.ago(at))
                .muted("  not needed any more?"),
            Some(at) => text(v.ago(at)),
        };
        Row::new(key.id.clone())
            .cell(Text::new().mono(key.id.clone()))
            .cell(key.label.clone())
            .cell(opens(key, data))
            .cell(format!("{}, by {}", v.at(key.created), key.by))
            .cell(last_used)
            .cell(vec![
                Button::new("Rotate", Msg::Ask(Asking::Rotate(key.id.clone()))),
                Button::new("Revoke", Msg::Ask(Asking::Revoke(key.id.clone())))
                    .quiet()
                    .unless(
                        key.app.is_some(),
                        format!(
                            "It is the key of {}. Unlink the app from the bucket instead.",
                            key.app.clone().unwrap_or_default()
                        ),
                    ),
            ])
    });

    let sending = v.sending(|command| matches!(command, Command::Storage(Cmd::CreateKey { .. })));
    let label_problem = if state.key_label.is_empty() && !state.key_tried {
        None
    } else {
        key_label_problem(&state.key_label)
    };
    // A bucket that was deleted while the form was open is no longer offered.
    let picked = if data.bucket(&state.key_bucket).is_some() {
        state.key_bucket.clone()
    } else {
        String::new()
    };
    let mut choices = vec![(String::new(), "Every bucket".to_owned())];
    choices.extend(
        data.buckets
            .iter()
            .map(|bucket| (bucket.name.clone(), bucket.name.clone())),
    );

    Card::new("Access keys")
        .aside(Text::new().muted("An app proves who it is with a key and its secret"))
        .with(
            Table::new(["Key", "For", "Opens", "Made", "Last used", ""])
                .rows(rows)
                .empty(Empty::new(
                    "No keys",
                    text("Without a key nothing can read or write a private bucket. Create one below and give it to the app."),
                )),
        )
        .with(Form {
            fields: vec![
                Field::new("What it is for", state.key_label.clone(), |typed| Msg::KeyLabel(typed).into())
                    .placeholder("billing, invoice uploads")
                    .error(label_problem),
                Field::new("Opens", picked, |typed| Msg::KeyBucket(typed).into())
                    .select(choices)
                    .help("A key for one bucket cannot touch the others. Prefer that."),
                Field::new("It may", if state.key_read_only { "read" } else { "write" }, |typed| Msg::KeyAccess(typed).into())
                    .select([("write", "Read and write"), ("read", "Only read and list")]),
            ],
            submit: Button::send("Create key", Msg::CreateKey).busy_if(sending),
            cancel: None,
            note: Some(text("The secret is shown once, right after creating, and never again.")),
        })
        .into()
}

fn opens(key: &Key, data: &Data) -> Text {
    let opens = if key.bucket.is_empty() {
        Text::new().toned(Tone::Warn, "every bucket")
    } else if data.bucket(&key.bucket).is_some() {
        Text::new().mono(key.bucket.clone())
    } else {
        Text::new().mono(key.bucket.clone()).muted("  deleted")
    };
    if key.read_only {
        opens.muted("  read only")
    } else {
        opens
    }
}

/// How S3 clients reach the buckets, while object storage is on.
fn connecting(data: &Data) -> Option<Block> {
    let endpoint = data.endpoint.as_ref()?;
    let example = data
        .buckets
        .first()
        .map_or("my-bucket", |bucket| bucket.name.as_str());
    Some(
        Card::new("Connecting")
            .with(facts([
                ("Endpoint", Text::new().mono(endpoint.clone())),
                ("Region", Text::new().mono(REGION)),
                (
                    "Addressing",
                    text("Path style: the bucket is the first part of the path."),
                ),
            ]))
            .with(Block::Code(format!(
                "aws --endpoint-url {endpoint} s3 ls s3://{example}/"
            )))
            .with(text(
                "Any S3 client works, with an access key from this page and the endpoint above.",
            ))
            .into(),
    )
}

fn whereabouts(data: &Data, v: &View) -> Block {
    let total: u64 = data.buckets.iter().map(|bucket| bucket.size.bytes()).sum();
    let node = if data.node.is_empty() {
        "the server Havn runs on".to_owned()
    } else {
        data.node.clone()
    };
    Card::new("Where the bytes are")
        .with(facts([
            (
                "On",
                Text::new()
                    .and("The disk of ")
                    .mono(node.clone())
                    .and(format!(", {} in all.", format::bytes(ByteSize(total)))),
            ),
            ("Copied elsewhere", copies::elsewhere(&node, v)),
        ]))
        .with_all(copies::left_of_deleted(data, v))
        .into()
}

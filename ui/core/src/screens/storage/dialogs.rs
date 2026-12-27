//! The questions asked before something that cannot be taken back.

use havn_types::Timestamp;

use super::{Asking, Msg, State};
use crate::data::databases::KEEP_DAYS;
use crate::data::storage::{Bucket, Data, Key};
use crate::format;
use crate::kit::{Button, Dialog, Field, Notice, Text, Tone, facts, text};
use crate::ui::View;

/// The open question, unless what it is about is gone.
pub(super) fn dialog(state: &State, data: &Data, v: &View) -> Option<Dialog> {
    Some(match state.asking.as_ref()? {
        Asking::Public(name, true) => make_public(data.bucket(name)?),
        Asking::Public(name, false) => make_private(&data.bucket(name)?.name),
        Asking::Empty(name) => empty(state, data.bucket(name)?, v),
        Asking::Delete(name) => delete(&data.bucket(name)?.name),
        Asking::Lifecycle(name, days) => lifecycle(data.bucket(name)?, *days),
        Asking::Rotate(id) => rotate(data.key(id)?),
        Asking::Unlink { bucket, app } => unlink(&data.bucket(bucket)?.name, app),
        Asking::Revoke(id) => revoke(data.key(id)?),
        Asking::StopCopying(name) => stop_copying(data.bucket(name)?),
        Asking::PutBack(name, to) => put_back(data.bucket(name)?, *to, v),
    })
}

fn cancel() -> Button {
    Button::new("Cancel", Msg::No)
}

fn make_public(bucket: &Bucket) -> Dialog {
    let name = &bucket.name;
    Dialog {
        title: format!("Make {name} public?"),
        body: vec![facts([
            (
                "Opens",
                Text::new()
                    .toned(
                        Tone::Warn,
                        format!("All {} objects in it, ", bucket.objects),
                    )
                    .and("to anyone who has or guesses an address. No key is asked for."),
            ),
            (
                "Still closed",
                text("Writing and deleting, which keep needing a key. The other buckets."),
            ),
        ])],
        confirm: Button::send("Make it public", Msg::Yes).danger(),
        cancel: cancel(),
    }
}

fn make_private(name: &str) -> Dialog {
    Dialog {
        title: format!("Make {name} private?"),
        body: vec![facts([
            (
                "Breaks",
                text(
                    "Every link to an object in it that is out there now: pictures on pages, files in emails. They answer with an error from now on.",
                ),
            ),
            ("Keeps working", text("Apps that use a key.")),
        ])],
        confirm: Button::send("Make it private", Msg::Yes).danger(),
        cancel: cancel(),
    }
}

fn empty(state: &State, bucket: &Bucket, v: &View) -> Dialog {
    let name = &bucket.name;
    let users = v.data.still_there(&bucket.apps);
    let mut body = vec![facts([
        (
            "Deleted",
            Text::new()
                .toned(
                    Tone::Bad,
                    format!(
                        "All {} objects, {}. ",
                        bucket.objects,
                        format::bytes(bucket.size)
                    ),
                )
                .and(match bucket.copies.first() {
                    Some(at) => format!(
                        "What the last copy has, of {}, can be put back for {KEEP_DAYS} days.",
                        v.clock().stamp(*at)
                    ),
                    None => "There is no undo and no copy of them.".to_owned(),
                }),
        ),
        ("Kept", text("The bucket, its settings and its keys.")),
    ])];
    if !users.is_empty() {
        body.push(
            Notice::new(
                Tone::Warn,
                format!(
                    "{} uses this bucket and will find its files gone.",
                    users.join(" and ")
                ),
            )
            .into(),
        );
    }
    body.push(
        Field::new(
            format!("Type {name} to confirm"),
            state.typed.clone(),
            |typed| Msg::Typed(typed).into(),
        )
        .placeholder(name.clone())
        .into(),
    );
    Dialog {
        title: format!("Delete everything in {name}?"),
        body,
        confirm: Button::send("Empty the bucket", Msg::Yes).danger().unless(
            state.typed.trim() != name,
            format!("Type {name} to confirm."),
        ),
        cancel: cancel(),
    }
}

fn delete(name: &str) -> Dialog {
    Dialog {
        title: format!("Delete the bucket {name}?"),
        body: vec![facts([
            (
                "Gone",
                text("The bucket, which is empty, and the keys that open only it."),
            ),
            ("Free again", text("Its name.")),
        ])],
        confirm: Button::send("Delete the bucket", Msg::Yes).danger(),
        cancel: cancel(),
    }
}

fn lifecycle(bucket: &Bucket, days: u32) -> Dialog {
    let name = &bucket.name;
    Dialog {
        title: format!("Delete objects in {name} after {days} days?"),
        body: vec![facts([
            (
                "Tonight",
                Text::new()
                    .toned(
                        Tone::Warn,
                        "Every object last written longer ago than that ",
                    )
                    .and(format!(
                        "goes in the first pass. It holds {} now.",
                        bucket.objects
                    )),
            ),
            (
                "From then on",
                text(format!(
                    "Every night, whatever has turned {days} days old. Only a copy of the bucket brings it back."
                )),
            ),
        ])],
        confirm: Button::send("Set the rule", Msg::Yes).danger(),
        cancel: cancel(),
    }
}

fn rotate(key: &Key) -> Dialog {
    let id = &key.id;
    Dialog {
        title: format!("Give {id} a new secret?"),
        body: vec![facts([
            (
                "Stops at once",
                Text::new()
                    .toned(Tone::Warn, "The secret it has now. ")
                    .and(format!(
                        "Whatever uses it ({}) is refused until it has the new one.",
                        key.label
                    )),
            ),
            (
                "Then",
                text(match &key.app {
                    Some(app) => {
                        format!("{app} is restarted with the new secret. Nobody needs to copy it.")
                    }
                    None => {
                        "The new secret is shown once. Put it where the old one was.".to_owned()
                    }
                }),
            ),
        ])],
        confirm: Button::send("Rotate the key", Msg::Yes).danger(),
        cancel: cancel(),
    }
}

fn unlink(bucket: &str, app: &str) -> Dialog {
    Dialog {
        title: format!("Unlink {app} from {bucket}?"),
        body: vec![facts([
            (
                "Taken away",
                text(format!(
                    "Its key to {bucket}, which stops working at once, and the S3_* and AWS_* variables. {app} restarts without them."
                )),
            ),
            ("Kept", text("Everything in the bucket.")),
        ])],
        confirm: Button::send("Unlink", Msg::Yes).danger(),
        cancel: cancel(),
    }
}

fn stop_copying(bucket: &Bucket) -> Dialog {
    let name = &bucket.name;
    Dialog {
        title: format!("Stop copying {name}?"),
        body: vec![facts([
            (
                "From then on",
                text("What is in it is on this server only, and lost with it."),
            ),
            (
                "Kept",
                text(format!(
                    "The copies made so far, until {KEEP_DAYS} days after the last one."
                )),
            ),
        ])],
        confirm: Button::send("Stop copying", Msg::Yes).danger(),
        cancel: cancel(),
    }
}

fn put_back(bucket: &Bucket, to: Timestamp, v: &View) -> Dialog {
    let name = &bucket.name;
    let when = v.clock().stamp(to);
    let mut rows = vec![
        (
            "Comes back",
            text(format!(
                "Every object that was deleted since, or changed, as it was on {when}."
            )),
        ),
        (
            "Lost",
            Text::new()
                .toned(Tone::Warn, "What was written over since: ")
                .and("those objects are as they were then again."),
        ),
        ("Stays", text("Every object that was added since.")),
    ];
    if let Some(warning) = bucket.put_back_warning() {
        rows.push(("Goes again", Text::new().toned(Tone::Warn, warning)));
    }
    Dialog {
        title: format!("Put {name} back to {when}?"),
        body: vec![facts(rows)],
        confirm: Button::send("Put it back", Msg::Yes).danger(),
        cancel: cancel(),
    }
}

fn revoke(key: &Key) -> Dialog {
    let id = &key.id;
    Dialog {
        title: format!("Revoke {id}?"),
        body: vec![facts([
            (
                "Stops at once",
                text(format!(
                    "Whatever uses it ({}) is refused from now on.",
                    key.label
                )),
            ),
            (
                "No way back",
                text(
                    "A revoked key cannot be brought back. Make a new one if it turns out to be needed.",
                ),
            ),
        ])],
        confirm: Button::send("Revoke the key", Msg::Yes).danger(),
        cancel: cancel(),
    }
}

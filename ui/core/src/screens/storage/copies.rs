//! What the page says of the copies of buckets at the backup target, and the
//! way back from them.

use super::{Asking, Msg, off};
use crate::data::databases::KEEP_DAYS;
use crate::data::storage::{Bucket, Cmd, Data};
use crate::data::{Command, databases};
use crate::kit::{Block, Button, Card, Cell, Empty, Notice, Row, Table, Text, Tone, facts, text};
use crate::route::Route;
use crate::screens::target as target_form;
use crate::ui::View;

fn target<'a>(v: &'a View) -> Option<&'a str> {
    databases::Data::elsewhere(&v.data.databases)
}

/// When the bucket was copied last, for its row in the list.
pub(super) fn last(bucket: &Bucket, v: &View) -> Cell {
    match bucket.copies.first() {
        _ if bucket.copy_failing.is_some() => Text::new().toned(Tone::Bad, "failing").into(),
        Some(at) => text(v.ago(*at)).into(),
        None if !bucket.copied => Text::new().muted("not copied").into(),
        None if target(v).is_none() => Text::new().toned(Tone::Warn, "nowhere to copy it").into(),
        None => Text::new().muted("none yet").into(),
    }
}

/// Whether what is in the buckets is anywhere but on `node`.
pub(super) fn elsewhere(node: &str, v: &View) -> Text {
    let Some(address) = target(v) else {
        return Text::new()
            .toned(Tone::Warn, "No. ")
            .and(format!(
                "Havn's own backups leave what is in buckets out: if {node} is lost, so is that. "
            ))
            .link("Say where backups go", Route::Databases)
            .and(" and buckets are copied there every night.");
    };
    let left_out = v.data.storage.buckets.iter();
    let left_out: Vec<&str> = left_out
        .filter(|bucket| !bucket.copied)
        .map(|bucket| bucket.name.as_str())
        .collect();
    let every_night = Text::new()
        .and("Every night, to ")
        .mono(address)
        .and(format!(", kept {KEEP_DAYS} days."));
    if left_out.is_empty() {
        every_night
    } else {
        every_night
            .toned(Tone::Warn, " Not copied: ")
            .and(format!("{}.", left_out.join(", ")))
    }
}

/// The deleted buckets that can still be brought back.
pub(super) fn left_of_deleted(data: &Data, v: &View) -> Option<Block> {
    let kept = data.kept.iter().filter(|kept| !kept.copies.is_empty());
    let lines: Vec<String> = kept
        .map(|kept| {
            format!(
                "{}, deleted {}: its copies stay until {}.",
                kept.name,
                v.ago(kept.deleted),
                v.at(kept.until)
            )
        })
        .collect();
    (!lines.is_empty()).then(|| {
        Notice::new(
            Tone::Info,
            Text::new()
                .strong("Deleted buckets. ")
                .and(lines.join(" "))
                .and(" Create a bucket of the same name to put one back."),
        )
        .into()
    })
}

/// That copies which are no longer kept cannot be deleted, if so.
pub(super) fn cannot_tidy(data: &Data, v: &View) -> Option<Notice> {
    let (since, why) = data.tidying_failing.as_ref()?;
    Some(target_form::cannot_tidy(target(v)?, *since, why, v))
}

/// The part of a bucket's settings about its copies.
pub(super) fn card(card: Card, bucket: &Bucket, v: &View) -> Card {
    let name = &bucket.name;
    let state = match (target(v), &bucket.copy_failing) {
        (None, _) => Text::new()
            .toned(Tone::Warn, "Nowhere to. ")
            .link("Say where backups go", Route::Databases)
            .and(" first."),
        (Some(_), _) if !bucket.copied => Text::new().toned(Tone::Warn, "Off: ").and(format!(
            "if {} is lost, so is what is in it.",
            v.data.storage.node
        )),
        (Some(address), None) => Text::new()
            .and("Every night, to ")
            .mono(address)
            .and(". Only what is new or changed is sent."),
        (Some(address), Some((since, why))) => Text::new()
            .toned(
                Tone::Bad,
                format!(
                    "It cannot be copied to {address} since {}: {why}. ",
                    v.at(*since)
                ),
            )
            .and("Havn tries again every 10 minutes."),
    };
    let mut card = card.with(facts([("Copied elsewhere", state)]));
    if let Some(ended) = &bucket.put_back {
        let tone = if ended.ok { Tone::Good } else { Tone::Bad };
        card = card.with(Notice::new(tone, ended.text.clone()));
    }
    if let Some(to) = bucket.putting_back {
        card = card.with(Notice::new(
            Tone::Info,
            format!(
                "It is being put back to how it was on {}. It can be used meanwhile.",
                v.clock().stamp(to)
            ),
        ));
    }
    let sending = v.sending(|command| {
        matches!(command, Command::Storage(Cmd::CopyNow { name: n } | Cmd::SetCopied { name: n, .. }) if n == name)
    });
    let switch = if bucket.copied {
        Button::new(
            "Stop copying it",
            Msg::Ask(Asking::StopCopying(name.clone())),
        )
        .quiet()
    } else {
        Button::send("Copy it every night", Msg::CopyNightly(name.clone())).busy_if(sending)
    };
    let rows = bucket.copies.iter().map(|at| {
        let when = v.clock().stamp(*at);
        Row::new(at.as_millis().to_string()).cell(when).cell(
            Button::new("Put back", Msg::Ask(Asking::PutBack(name.clone(), *at)))
                .unless(off(v), "Object storage is off on this server.")
                .unless(
                    bucket.putting_back.is_some(),
                    "It is being put back already.",
                ),
        )
    });
    card.with(vec![
        Button::send("Copy it now", Msg::CopyNow(name.clone()))
            .busy_if(sending || (bucket.copying && bucket.copy_failing.is_none()))
            .unless(off(v), "Object storage is off on this server.")
            .blocked_by(v.data.copies_go_to().err())
            .unless(!bucket.copied, "It is not copied."),
        switch,
    ])
    .with(Table::new(["Copies", ""]).rows(rows).empty(Empty::new(
        "No copies",
        text(
            "What the bucket held can be put back from each copy, for as long as the copy is kept.",
        ),
    )))
}

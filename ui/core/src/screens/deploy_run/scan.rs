//! What the scan of a deploy's image found, and the question whether to
//! deploy an image that it stopped.

use super::Msg;
use crate::data::deploys::Deploy;
use crate::data::deploys::scan::{Finding, Found, Scan, Severity};
use crate::kit::{Block, Button, Card, Cell, Chip, Dialog, Row, Table, Text, Tone, facts, text};
use crate::ui::View;

/// What whoever approves `deploy` is told about its scan. That nobody could
/// look into the image is not to be taken for an image where nothing is.
pub fn waiting(deploy: &Deploy, v: &View) -> String {
    match v.data.scan_of(deploy.id).map(|scan| &scan.result) {
        Some(Ok(_)) => "What the scan of it found is listed below. ".to_owned(),
        Some(Err(why)) => format!("It was not scanned: {why} "),
        None => String::new(),
    }
}

/// Every finding that is kept, worst first. None before the image is
/// scanned, and none when it could not be: the top of the page says that.
pub fn card(deploy: &Deploy, v: &View) -> Option<Block> {
    let scan = v.data.scan_of(deploy.id)?;
    let found = scan.result.as_ref().ok()?;
    let mut card = Card::new("Scan of the image")
        .aside(Text::new().muted(format!("Scanned {}", v.at(scan.at))))
        .with(text(found.summary()));
    if !found.worst.is_empty() {
        card = card.with(table(found, v));
    }
    if let Some(left_out) = found.left_out() {
        card = card.with(Text::new().muted(left_out));
    }
    Some(card.into())
}

fn table(found: &Found, v: &View) -> Table {
    let stopping: Vec<&Finding> = found.blocking(&v.data.system).collect();
    let mut table = Table::new(["Severity", "Finding", "Where", "Fixed in"]);
    table.rows = (found.worst.iter().enumerate())
        .map(|(place, finding)| row(place, finding, stopping.contains(&finding)))
        .collect();
    table
}

fn row(place: usize, finding: &Finding, stops: bool) -> Row {
    let row = Row::new(place.to_string());
    match finding {
        Finding::Secret(secret) => row
            .cell(Chip::new(tone(None, stops), "Secret"))
            .cell(secret.kind.clone())
            .cell(Text::new().mono(secret.place()))
            .cell("A new secret, and an image without it"),
        Finding::Hole(hole) => row
            .cell(Chip::new(
                tone(Some(hole.severity), stops),
                hole.severity.label(),
            ))
            .cell(Cell::Lines(vec![
                Text::new().mono(hole.id.clone()),
                Text::new().muted(hole.title.clone()),
            ]))
            .cell(Text::new().mono(format!("{} {}", hole.package, hole.version)))
            .cell(match &hole.fixed {
                Some(version) => Text::new().mono(version.clone()),
                None => Text::new().muted("No fix yet"),
            }),
    }
}

/// Red is for what stops a deploy by the rules that are on.
fn tone(severity: Option<Severity>, stops: bool) -> Tone {
    match severity {
        _ if stops => Tone::Bad,
        None | Some(Severity::Critical | Severity::High) => Tone::Warn,
        Some(_) => Tone::Quiet,
    }
}

/// Asked before the image of `deploy`, which `scan` stopped, is deployed
/// after all.
pub fn anyway_dialog(deploy: &Deploy, scan: &Scan, v: &View) -> Dialog {
    let mut about = vec![
        (
            "Stopped for",
            text(scan.stops(&v.data.system).unwrap_or_else(|| scan.summary())),
        ),
        (
            "Runs",
            text(format!(
                "{}, in a new deploy. It is not built again.",
                if scan.result.is_ok() {
                    "Exactly the image that was looked at"
                } else {
                    "The image that this deploy was to run, which nobody has looked into"
                }
            )),
        ),
    ];
    let live = v.data.app(&deploy.app).and_then(|app| app.live);
    if let Some(live) = live.filter(|live| *live > deploy.release) {
        about.push((
            "Older",
            Text::new()
                .toned(Tone::Warn, format!("v{live} went live since. "))
                .and("This image is older, and takes its place."),
        ));
    }
    if let Some((window, until)) = super::super::freeze(v) {
        about.push((
            "Frozen",
            Text::new()
                .toned(Tone::Warn, format!("{window}, until {until}. "))
                .and("This goes ahead during the freeze."),
        ));
    }
    about.push((
        "Written down",
        text("The audit log records that you deployed it anyway, with your name."),
    ));
    Dialog {
        title: format!("Deploy the image of deploy {} anyway?", deploy.id),
        body: vec![facts(about)],
        confirm: Button::send("Deploy anyway", Msg::Yes).danger(),
        cancel: Button::new("Leave it", Msg::No),
    }
}

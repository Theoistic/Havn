//! Drawing without a browser. Each test turns a frame into HTML and checks
//! that everything a person could read or use in the frame is in it.

#![allow(clippy::unwrap_used)]

use dioxus::prelude::*;
use havn_ui_core::kit::{
    Bars, Block, Button, Card, Cell, Chart, Chip, Choice, Empty, Field, FieldKind, Form, Frame,
    LogLine, Mark, Meter, Notice, Page, Part, Ready, Row, Series, Spark, Step, StepState, Stepper,
    Strip, Switch, Table, Text, Tile, Tone, facts, text,
};
use havn_ui_core::route::AttentionTab;
use havn_ui_core::route::{AdminTab, AppTab};
use havn_ui_core::{Action, Route, shell};
use havn_ui_demo::{Harness, Scenario, World};
use havn_ui_dioxus::{FrameView, Shared};

#[component]
fn Drawn(frame: Shared<Frame>) -> Element {
    rsx! {
        FrameView { frame, on_action: |_| {} }
    }
}

fn draw(frame: &Frame) -> String {
    let mut dom = VirtualDom::new_with_props(
        Drawn,
        DrawnProps {
            frame: Shared::new(frame.clone()),
        },
    );
    dom.rebuild_in_place();
    dioxus_ssr::render(&dom)
}

/// HTML with its character references turned back into characters:
/// `&lt;`, `&#60;` and `&#x3c;` all become `<`.
fn unescape(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(start) = rest.find('&') {
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        let reference = rest
            .find(';')
            .filter(|end| *end <= 8)
            .map(|end| &rest[1..end]);
        let character = reference.and_then(|name| match name {
            "lt" => Some('<'),
            "gt" => Some('>'),
            "amp" => Some('&'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => {
                let number = name.strip_prefix('#')?;
                let code = match number.strip_prefix(['x', 'X']) {
                    Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                    None => number.parse().ok()?,
                };
                char::from_u32(code)
            }
        });
        match (character, reference) {
            (Some(character), Some(name)) => {
                out.push(character);
                rest = &rest[name.len() + 2..];
            }
            _ => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[test]
fn character_references_are_read_back() {
    assert_eq!(
        unescape("a &lt;b&gt; &amp;&amp; &#34;c&#34; &#x27;d&#x27; &#60;"),
        "a <b> && \"c\" 'd' <"
    );
    assert_eq!(unescape("R&D & more &unknown; &"), "R&D & more &unknown; &");
}

/// The words alone, as a person reads them.
fn words(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    for character in html.chars() {
        match character {
            '<' => in_tag = true,
            '>' => in_tag = false,
            other if !in_tag => out.push(other),
            _ => {}
        }
    }
    unescape(&out)
}

/// Draws `frame` and checks that every part of it made it into the HTML.
/// Returns the HTML for further checks.
fn drawn(frame: &Frame) -> String {
    let html = draw(frame);
    let raw = unescape(&html);
    let read = words(&html);
    let mut missing = Vec::new();
    let mut need = |what: &str, there: bool| {
        if !there {
            missing.push(what.to_owned());
        }
    };
    frame.walk(&mut |part| match part {
        // A label may be on the button or, for a button drawn as a sign,
        // in its accessible name.
        Part::Button(button) => {
            need(
                &format!("button \"{}\"", button.label),
                raw.contains(&button.label),
            );
            if let Ready::No(reason) = &button.ready {
                need(
                    &format!("reason \"{reason}\""),
                    read.contains(reason.as_str()),
                );
            }
        }
        Part::Field(field) => {
            need(
                &format!("field \"{}\"", field.label),
                read.contains(&field.label),
            );
            if let Some(error) = &field.error {
                need(&format!("error \"{error}\""), read.contains(error.as_str()));
            }
            if let Some(help) = &field.help {
                need(&format!("help \"{help}\""), read.contains(help.as_str()));
            }
        }
        Part::Text(text) => need(
            &format!("text \"{}\"", text.plain()),
            read.contains(&text.plain()),
        ),
        Part::Label(label) => need(&format!("label \"{label}\""), raw.contains(label)),
        Part::Link(route) => {
            let href = format!("href=\"{}\"", route.path());
            need(&href, raw.contains(&href));
        }
        Part::Empty(empty) => need(
            &format!("empty \"{}\"", empty.title),
            read.contains(&empty.title),
        ),
        Part::Dialog(dialog) => need(
            &format!("dialog \"{}\"", dialog.title),
            read.contains(&dialog.title),
        ),
        Part::Table(table) => {
            let rows = raw.matches("<tr").count();
            need(
                &format!("{} rows of a table", table.rows.len()),
                rows > table.rows.len(),
            );
        }
    });
    assert!(missing.is_empty(), "not drawn: {missing:#?}\n\n{html}");
    html
}

#[test]
fn the_seeded_fleet_is_drawn_whole() {
    let html = drawn(&Harness::new().frame());
    assert!(html.contains("<h1>Fleet</h1>"), "{html}");
    assert!(html.contains("aria-current=\"page\""));
    assert!(
        html.contains("class=\"spark\""),
        "containers have trend lines"
    );
    assert!(html.contains("role=\"meter\""));
    assert!(!html.contains("role=\"dialog\""));
}

#[test]
fn the_apps_list_and_an_app_are_drawn_whole() {
    drawn(&Harness::at(Route::Apps).frame());

    let html = drawn(&Harness::at(Route::app("booking-api")).frame());
    assert!(html.contains("class=\"stepper\""));
    assert!(html.contains("class=\"tabs\""));
    // A button that opens a place is a real link, with the look it asked for.
    assert!(
        html.contains("href=\"/apps/booking-api/deploy\" data-look=\"primary\""),
        "{html}"
    );
}

#[test]
fn a_form_is_a_form_and_its_errors_show() {
    let mut h = Harness::at(Route::Apps);
    h.press("New app")
        .type_into("Name", "Not valid!")
        .press("Create app");
    let html = drawn(&h.frame());
    assert!(html.contains("<form"));
    assert!(html.contains("type=\"submit\""));
    assert!(html.contains("role=\"alert\""));
    assert!(html.contains("aria-invalid=\"true\""));
}

#[test]
fn a_question_is_a_modal_dialog_over_a_page_that_cannot_be_used() {
    let mut h = Harness::at(Route::app("shop"));
    h.press("Stop the app");
    let html = drawn(&h.frame());
    assert!(html.contains("role=\"dialog\""));
    assert!(html.contains("aria-modal=\"true\""));
    assert!(html.contains("aria-label=\"Stop shop?\""));
    assert!(html.contains("<main class=\"page\" inert"), "{html}");
    assert!(html.contains("<header class=\"topbar\" inert"));
}

#[test]
fn search_is_drawn_with_its_hits_in_groups() {
    let mut h = Harness::new();
    h.press("Search or jump to").type_into("Search", "tor");
    let html = drawn(&h.frame());
    assert!(html.contains("class=\"palette\""));
    assert!(html.contains("type=\"search\""));
    assert!(html.contains("class=\"palette-group\">Servers<"), "{html}");
    assert!(html.contains("href=\"/nodes/tor-2\""));

    h.type_into("Search", "zzz");
    let html = drawn(&h.frame());
    assert!(words(&html).contains("Nothing called \"zzz\""));
}

#[test]
fn a_first_run_is_drawn_whole() {
    let html = drawn(&Harness::with(World::first_run(), Route::Fleet).frame());
    assert!(html.contains("class=\"steps\""));
    assert!(html.contains("data-state=\"done\""));
    assert!(html.contains("data-state=\"now\""));
    drawn(&Harness::with(World::first_run(), Route::Apps).frame());
}

#[test]
fn what_cannot_be_pressed_is_switched_off_and_says_why_in_words() {
    let mut h = Harness::at(Route::app("shop"));
    h.happen(Scenario::ConnectionLost);
    let frame = h.frame();
    let html = drawn(&frame);
    assert!(html.contains("disabled"));
    assert!(words(&html).contains("No connection to Havn. Nothing is sent until it is back."));
    assert!(words(&html).contains("Connection lost."));

    let mut h = Harness::at(Route::app("crm-sync"));
    h.wait(1);
    let read = words(&drawn(&h.frame()));
    assert!(read.contains("is the fewest allowed"), "{read}");
}

#[test]
fn a_request_on_its_way_shows_on_its_button() {
    let mut h = Harness::at(Route::app("shop"));
    h.press_in("web", "More");
    let html = drawn(&h.frame());
    assert!(html.contains("aria-busy=\"true\""), "{html}");
}

#[test]
fn toasts_and_banners_are_drawn() {
    let mut h = Harness::at(Route::app("reports"));
    h.press_in("web", "More").wait(1);
    h.happen(Scenario::NodeStopsReporting("tor-2".into()))
        .wait(1);
    let html = drawn(&h.frame());
    assert!(html.contains("class=\"toast\""), "{html}");
    assert!(html.contains("class=\"banners\""));
    assert!(words(&html).contains("No server has room"));
}

#[test]
fn every_address_draws_something() {
    let world = World::seeded();
    let mut routes = vec![
        Route::Fleet,
        Route::Apps,
        Route::Attention(AttentionTab::Now),
        Route::Attention(AttentionTab::Advice),
        Route::Attention(AttentionTab::Now),
        Route::Databases,
        Route::DatabaseNew(None),
        Route::Database("pg-shop".into()),
        Route::Storage,
        Route::Volume("reports-var-cache-reports".into()),
        Route::Analytics,
        Route::Account,
        Route::SignIn,
        Route::Node("tor-1".into()),
        Route::Node("win-1".into()),
        Route::Container("shop-web-r31-0".into()),
        Route::Deploy("booking-api".into(), 41),
        Route::NotFound("/nope".into()),
        Route::app("ghost"),
    ];
    routes.extend(AdminTab::ALL.map(Route::Admin));
    routes.extend(AppTab::ALL.map(|tab| Route::App("shop".into(), tab)));
    for route in routes {
        let frame = Harness::with(world.clone(), route.clone()).frame();
        let html = drawn(&frame);
        assert!(html.contains("<h1>"), "{}", route.path());
    }
}

#[test]
fn a_page_without_a_menu_has_none() {
    let html = drawn(&Harness::at(Route::SignIn).frame());
    assert!(html.contains("data-chrome=\"false\""));
    assert!(!html.contains("class=\"topbar\""));
}

fn go(label: &str) -> Button {
    Button::go(label, Route::Attention(AttentionTab::Now))
}

fn local(label: &str) -> Button {
    Button::new(label, shell::Msg::OpenSearch)
}

fn typed(text: String) -> Action {
    Action::Shell(shell::Msg::Search(text))
}

/// One of everything the vocabulary has.
fn everything() -> Page {
    let chart = Chart {
        title: "CPU".into(),
        unit: "cores".into(),
        series: vec![
            Series {
                label: "web".into(),
                points: vec![Some(0.2), Some(0.3), None, None, Some(0.25), Some(0.4)],
                tone: Tone::Plain,
            },
            Series {
                label: "worker".into(),
                points: vec![Some(0.1), None, None, None, Some(0.1), Some(0.1)],
                tone: Tone::Warn,
            },
        ],
        limit: Some(0.5),
        marks: vec![Mark {
            at: 4,
            label: "v14 deployed".into(),
            tone: Tone::Warn,
        }],
        times: vec!["15:00".into(), "15:30".into(), "16:00".into()],
        point_times: (0..6).map(|minute| format!("15:{minute:02}")).collect(),
    };
    let steps = [
        (StepState::Done, "Built"),
        (StepState::Now, "Starting"),
        (StepState::Waiting, "Health check"),
        (StepState::Failed, "Migration"),
        (StepState::Skipped, "Stop old"),
    ]
    .map(|(state, title)| Step {
        title: title.into(),
        state,
        detail: Some(text("What happened in this step")),
        time: Some("15:58:03".into()),
    });
    let table = Table::new(["Name", "State", "Load", "Trend", "Replicas", "Lines", ""])
        .numbers(&[4])
        .rows([
            Row::new("one")
                .cell(Text::new().mono("one").link(" open", Route::Apps))
                .cell(Chip::new(Tone::Good, "running"))
                .cell(Meter {
                    ratio: 1.4,
                    label: "over the limit".into(),
                    tone: Tone::Bad,
                })
                .cell(Spark {
                    values: vec![0.1, 0.4, 0.2],
                    ceiling: Some(1.0),
                    tone: Tone::Warn,
                })
                .cell(Stepper {
                    value: "2".into(),
                    less: local("Fewer").unless(true, "One is the fewest allowed"),
                    more: local("More"),
                })
                .cell(Cell::Lines(vec![
                    text("first line"),
                    Text::new().muted("second line"),
                ]))
                .cell(vec![local("Restart one"), go("See alerts")])
                .tone(Tone::Warn)
                .detail(vec![text("More about the first row").into()]),
            Row::new("two")
                .cell("two")
                .cell(Chip::new(Tone::Quiet, "stopped"))
                .cell(Meter {
                    ratio: f64::NAN,
                    label: "not known".into(),
                    tone: Tone::Quiet,
                })
                .cell(Spark {
                    values: vec![],
                    ceiling: None,
                    tone: Tone::Quiet,
                })
                .cell("0")
                .cell("–")
                .cell(Vec::<Button>::new()),
        ])
        .foot(Notice::new(Tone::Plain, "Showing 2 of 9").action(local("Show more rows")));
    let form = Form {
        fields: vec![
            Field::new("Plain text", "a <b> & \"c\"", typed)
                .placeholder("Type here")
                .help("Help for the field"),
            Field::new("A secret", "hunter2", typed).kind(FieldKind::Secret),
            Field::new("A number", "3", typed)
                .kind(FieldKind::Number)
                .error(Some("Must be at least 5".into())),
            Field::new("Several lines", "one\ntwo", typed).kind(FieldKind::Area),
            Field::new("One of", "b", typed).select([("a", "First"), ("b", "Second")]),
            Field::new("Tick me", "true", typed).kind(FieldKind::Check),
            Field::new("Slide", "40", typed).kind(FieldKind::Range { min: 0, max: 100 }),
            Field::new("When", "2026-12-19T15:58", typed).kind(FieldKind::DateTime),
            Field::new("Locked", "x", typed).unless(true, "Locked while a deploy runs"),
        ],
        submit: Button::send("Send it", shell::Msg::TryNow).primary(),
        cancel: Some(local("Never mind").quiet()),
        note: Some(text("A note under the form")),
    };

    Page::new("Everything")
        .crumb("Apps", Route::Apps)
        .status(Chip::new(Tone::Info, "Deploying"))
        .summary(
            Text::new()
                .and("A summary with ")
                .link("a link", Route::Attention(AttentionTab::Now)),
        )
        .action(go("Go somewhere").primary())
        .action(go("Cannot go").unless(true, "Not while this is closed"))
        .notice(Notice::new(Tone::Bad, "A notice on the page").action(local("Act on it")))
        .with(Block::Tiles(vec![
            Tile::new("Plain tile", "12").note("a note"),
            Tile::new("Linked tile", "3")
                .tone(Tone::Bad)
                .to(Route::Attention(AttentionTab::Now))
                .note("another note"),
        ]))
        .with(Block::Columns {
            wide: vec![
                Card::new("A card")
                    .aside("beside the title")
                    .action(local("Card action").quiet())
                    .tone(Tone::Bad)
                    .with(table)
                    .with(form)
                    .into(),
                chart.into(),
            ],
            side: vec![
                facts([
                    ("Image", Text::new().mono("registry/app:v1")),
                    ("By", text("Marin J.")),
                ]),
                Block::Grid(vec![
                    text("in a grid").into(),
                    text("also in the grid").into(),
                ]),
                Block::Steps(steps.to_vec()),
            ],
        })
        .with(Block::Buttons(vec![
            local("Loose button").danger(),
            local("Busy button").busy_if(true),
        ]))
        .with(Field::new("Type the name to confirm", "", typed))
        .with(
            Choice::new("Show")
                .option("All", true, shell::Msg::OpenSearch)
                .option("Some", false, shell::Msg::CloseSearch),
        )
        .with(Switch {
            on: true,
            button: local("Apply advice by itself"),
            note: Some(text("At most once every ten minutes")),
        })
        .with(Block::Meter(Meter {
            ratio: 0.4,
            label: "Disk: 40 of 100 GiB".into(),
            tone: Tone::Plain,
        }))
        .with(Block::Bars(Bars {
            label: "Use of each core".into(),
            bars: (0..4)
                .map(|core| Meter {
                    ratio: f64::from(core) / 4.0,
                    label: format!("core {core}"),
                    tone: Tone::Plain,
                })
                .collect(),
        }))
        .with(Block::Strips(vec![Strip {
            label: Text::new().mono("shop"),
            cells: vec![Tone::Plain, Tone::Warn, Tone::Bad, Tone::Quiet],
            note: "99.2%".into(),
        }]))
        .with(Block::Code(
            "havn restore --from \"s3://bucket\" <target>".into(),
        ))
        .with(Block::Log(vec![
            LogLine {
                time: "15:58:01".into(),
                source: "web-0".into(),
                tone: Tone::Plain,
                text: "GET /healthz 200".into(),
            },
            LogLine {
                time: "15:58:02".into(),
                source: "worker-0".into(),
                tone: Tone::Bad,
                text: "panic: out of memory\n  at worker.rs:42".into(),
            },
        ]))
        .with(Empty::new("Nothing here", "And why not").action(local("Do the first thing")))
        .with(
            Table::new(["An", "Empty", "Table"]).empty(Empty::new("No rows", "Nothing was found")),
        )
}

#[test]
fn every_kind_of_block_cell_and_field_is_drawn() {
    let mut frame = Harness::new().frame();
    frame.page = everything();
    let html = drawn(&frame);
    let read = words(&html);

    for kind in [
        "password",
        "number",
        "checkbox",
        "range",
        "datetime-local",
        "text",
    ] {
        assert!(
            html.contains(&format!("type=\"{kind}\"")),
            "an input of type {kind}"
        );
    }
    assert!(html.contains("<textarea"));
    assert!(html.contains("<select"));
    assert!(html.contains("role=\"switch\""));
    assert!(html.contains("aria-checked=\"true\""));
    assert!(html.contains("aria-pressed=\"true\"") && html.contains("aria-pressed=\"false\""));
    for state in ["done", "now", "waiting", "failed", "skipped"] {
        assert!(
            html.contains(&format!("data-state=\"{state}\"")),
            "a step that is {state}"
        );
    }
    for tone in ["good", "warn", "bad", "info", "quiet", "plain"] {
        assert!(
            html.contains(&format!("data-tone=\"{tone}\"")),
            "something toned {tone}"
        );
    }
    for look in ["primary", "danger", "quiet", "plain"] {
        assert!(
            html.contains(&format!("data-look=\"{look}\"")),
            "a button that looks {look}"
        );
    }
    assert!(html.contains("class=\"row-detail\""));
    assert!(html.contains("aria-busy=\"true\""));
    assert!(
        html.contains("aria-disabled=\"true\""),
        "a link that cannot be followed is not a link"
    );
    assert!(read.contains("Not while this is closed"));
    assert!(read.contains("Locked while a deploy runs"));
    assert!(read.contains("One is the fewest allowed"));
    assert!(read.contains("Copy"), "a code block can be copied");
    assert!(
        unescape(&html).contains("value=\"a <b> & \"c\"\""),
        "what is typed is kept"
    );
    assert!(!html.contains("<b>"), "and never becomes markup");

    // The chart: a limit, a mark, a gap that is not bridged, values up the side.
    assert!(html.contains("class=\"chart-limit\""));
    assert!(html.contains("class=\"chart-mark\""));
    assert!(html.contains("class=\"chart-gap\""));
    assert!(read.contains("no data"));
    assert!(read.contains("v14 deployed"));
    assert!(read.contains("0.5 cores"));
    assert!(read.contains("15:30"));
    assert_eq!(
        html.matches("class=\"chart-line\"").count(),
        4,
        "two runs for each of two series"
    );
    assert_eq!(
        html.matches("class=\"chart-column\"").count(),
        6,
        "one place to point at per value"
    );
    assert!(
        !html.contains("NaN"),
        "a share that is not a number is drawn as nothing"
    );
}

#[test]
fn a_chart_with_nothing_in_it_says_so() {
    let mut frame = Harness::new().frame();
    frame.page = Page::new("Charts").with(Chart {
        title: "Memory".into(),
        unit: "MiB".into(),
        series: vec![Series {
            label: "web".into(),
            points: vec![None, None, None],
            tone: Tone::Plain,
        }],
        limit: None,
        marks: Vec::new(),
        times: Vec::new(),
        point_times: Vec::new(),
    });
    let html = drawn(&frame);
    assert!(words(&html).contains("No data for this time."));
    assert!(!html.contains("class=\"chart-line\""));

    frame.page = Page::new("Charts").with(Chart {
        title: "Nothing at all".into(),
        unit: String::new(),
        series: Vec::new(),
        limit: None,
        marks: Vec::new(),
        times: Vec::new(),
        point_times: Vec::new(),
    });
    drawn(&frame);
}

//! Availability, incidents and performance over time.
//!
//! System analytics: was it up, what went wrong, how fast did it answer.
//! Every figure on the page is worked out here from the one incident list,
//! so a strip, a tile and a table row can never tell different stories.

use havn_types::Timestamp;

use crate::clock;
use crate::data::analytics::{Cause, Effect, Incident, TrafficHour};
use crate::data::apps::App;
use crate::data::{Command, Outcome};
use crate::format::MISSING;
use crate::kit::{
    Bars, Block, Button, Card, Chart, Chip, Choice, Empty, Mark, Meter, Notice, Page, Row, Series,
    Strip, Table, Text, Tile, Tone, text,
};
use crate::route::Route;
use crate::ui::{Cx, View};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Period {
    #[default]
    Week,
    Month,
    Quarter,
    Year,
}

impl Period {
    pub const ALL: [Period; 4] = [Self::Week, Self::Month, Self::Quarter, Self::Year];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Week => "7 days",
            Self::Month => "30 days",
            Self::Quarter => "90 days",
            Self::Year => "13 months",
        }
    }

    const fn days(self) -> i64 {
        match self {
            Self::Week => 7,
            Self::Month => 30,
            Self::Quarter => 90,
            Self::Year => 395,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct State {
    pub period: Period,
    /// Only incidents with this cause; `None` lists them all.
    pub cause: Option<Cause>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    Period(Period),
    Cause(Option<Cause>),
}

pub fn update(state: &mut State, msg: Msg, _cx: &mut Cx) {
    match msg {
        Msg::Period(period) => state.period = period,
        Msg::Cause(cause) => state.cause = cause,
    }
}

pub fn done(_state: &mut State, _command: &Command, _outcome: &Outcome, _cx: &mut Cx) {}

/// Cells in a strip and points in a chart.
const BUCKETS: usize = 60;
const DAY_MS: i64 = 86_400_000;

/// The stretch of time the page looks at, in milliseconds.
struct Window {
    start: i64,
    end: i64,
    /// From when there are figures at all: the later of the start and the
    /// day Havn was installed.
    data_from: i64,
}

impl Window {
    fn bucket_ms(&self) -> i64 {
        ((self.end - self.start) / BUCKETS as i64).max(1)
    }

    fn bucket(&self, index: usize) -> (i64, i64) {
        let from = self.start + self.bucket_ms() * index as i64;
        (
            from,
            if index + 1 == BUCKETS {
                self.end
            } else {
                from + self.bucket_ms()
            },
        )
    }

    fn bucket_of(&self, at: i64) -> usize {
        (((at - self.start) / self.bucket_ms()).max(0) as usize).min(BUCKETS - 1)
    }
}

/// The incident's time span, with "still going on" ending now.
fn span_of(incident: &Incident, now: i64) -> (i64, i64) {
    let from = incident.from.as_millis();
    (
        from,
        incident.to.map_or(now, Timestamp::as_millis).max(from),
    )
}

fn overlap(a: (i64, i64), b: (i64, i64)) -> i64 {
    (a.1.min(b.1) - a.0.max(b.0)).max(0)
}

fn touches(a: (i64, i64), b: (i64, i64)) -> bool {
    a.0 < b.1 && b.0 < a.1.max(a.0 + 1)
}

/// What one app went through in the window.
#[derive(Default)]
struct Stats {
    existed: i64,
    down: i64,
    unknown: i64,
    slow: i64,
    incidents: usize,
    restarts: u32,
}

impl Stats {
    fn up_share(&self) -> Option<f64> {
        (self.existed > 0).then(|| {
            1.0 - (self.down + self.unknown).min(self.existed) as f64 / self.existed as f64
        })
    }
}

fn stats(app: &str, from: i64, incidents: &[&Incident], window: &Window) -> Stats {
    let life = (from.max(window.data_from), window.end);
    let mut stats = Stats {
        existed: (life.1 - life.0).max(0),
        ..Stats::default()
    };
    for incident in incidents {
        let span = span_of(incident, window.end);
        let mut mine = false;
        for (name, effect) in &incident.affected {
            if name != app {
                continue;
            }
            mine = true;
            let lasted = overlap(span, life);
            match effect {
                Effect::Down => stats.down += lasted,
                Effect::NoData => stats.unknown += lasted,
                Effect::Slow => stats.slow += lasted,
            }
        }
        // A restart loop names its process in its key: `restarts:app/process`.
        let loops_here = incident.cause == Cause::RestartLoop
            && (mine
                || incident
                    .key
                    .strip_prefix("restarts:")
                    .is_some_and(|rest| rest.split('/').next() == Some(app)));
        if loops_here {
            stats.restarts += incident.restarts;
            mine = true;
        }
        if mine {
            stats.incidents += 1;
        }
    }
    stats
}

fn share(ratio: Option<f64>) -> String {
    match ratio {
        // Never rounded up to a hundred while something went wrong.
        Some(ratio) if ratio < 1.0 => format!("{:.2}%", (ratio * 100.0).min(99.99)),
        Some(_) => "100%".to_owned(),
        None => MISSING.to_owned(),
    }
}

fn lasted(millis: i64) -> String {
    if millis <= 0 {
        "none".to_owned()
    } else {
        clock::span((millis / 1_000).max(1) as u64)
    }
}

fn effect_tone(effect: Effect) -> Tone {
    match effect {
        Effect::Down => Tone::Bad,
        Effect::NoData => Tone::Quiet,
        Effect::Slow => Tone::Warn,
    }
}

/// What is shown where nothing measures requests.
const NOT_MEASURED: &str = "not measured";

/// The p95 of `hours`, each weighted by its requests, and the share of
/// failed requests in percent. `None` for either when nothing was asked.
fn requests_of(hours: &[&TrafficHour]) -> (Option<f64>, Option<f64>) {
    let requests: u64 = hours.iter().map(|hour| hour.requests).sum();
    let errors: u64 = hours.iter().map(|hour| hour.errors).sum();
    let timed: Vec<(f64, f64)> = hours
        .iter()
        .filter_map(|hour| Some((f64::from(hour.p95_ms?), hour.requests.max(1) as f64)))
        .collect();
    let weight: f64 = timed.iter().map(|(_, weight)| weight).sum();
    let p95 =
        (weight > 0.0).then(|| timed.iter().map(|(ms, weight)| ms * weight).sum::<f64>() / weight);
    let failed = (requests > 0).then_some(errors as f64 / requests as f64 * 100.0);
    (p95, failed)
}

/// What every card is worked out from.
struct Facts<'a> {
    v: &'a View<'a>,
    window: Window,
    /// The incidents that reach into the window.
    incidents: Vec<&'a Incident>,
    /// Each app that runs, and what it went through.
    apps: Vec<(&'a App, Stats)>,
    /// What the reverse proxy measured; without it, nothing.
    traffic: Vec<&'a TrafficHour>,
    measuring: bool,
    /// A real server does not notice slow answers yet, nor what a release
    /// did to them, so there nothing here speaks of either.
    knows_slow: bool,
}

impl<'a> Facts<'a> {
    fn new(v: &'a View<'a>, window: Window) -> Self {
        let analytics = &v.data.analytics;
        let looked_at = (window.data_from, window.end);
        let incidents: Vec<&Incident> = analytics
            .incidents
            .iter()
            .filter(|incident| touches(span_of(incident, window.end), looked_at))
            .collect();
        let apps = v.data.apps.iter().filter(|app| app.live.is_some());
        let apps = apps
            .map(|app| {
                let created = app.created.as_millis();
                (app, stats(&app.name, created, &incidents, &window))
            })
            .collect();
        let traffic: Vec<&TrafficHour> = analytics
            .traffic
            .iter()
            .filter(|hour| hour.hour.as_millis() + 3_600_000 > window.data_from)
            .collect();
        Self {
            v,
            window,
            incidents,
            apps,
            measuring: analytics.measuring_since.is_some() || !traffic.is_empty(),
            traffic,
            knows_slow: !v.data.capabilities.server,
        }
    }

    fn span(&self, incident: &Incident) -> (i64, i64) {
        span_of(incident, self.window.end)
    }

    /// How long servers that `incidents` say went silent did so.
    fn silent_for(&self, incidents: &[&Incident]) -> i64 {
        incidents
            .iter()
            .map(|incident| {
                overlap(
                    self.span(incident),
                    (self.window.data_from, self.window.end),
                )
            })
            .sum()
    }

    /// The times servers did not report; only those of `server` if given.
    fn silences(&self, server: Option<&str>) -> Vec<&'a Incident> {
        self.incidents
            .iter()
            .copied()
            .filter(|incident| incident.cause == Cause::ServerSilent)
            .filter(|incident| server.is_none() || incident.server.as_deref() == server)
            .collect()
    }

    /// The usual response time of an app, in milliseconds.
    fn usual_ms(&self, app: &App) -> Option<u32> {
        let usual = &self.v.data.analytics.response_ms;
        let (_, ms) = usual.iter().find(|(name, _)| *name == app.name)?;
        Some(*ms)
    }

    /// What is shown for a figure of requests that is not there.
    fn unmeasured(&self, asked: &str) -> String {
        if self.measuring {
            asked.to_owned()
        } else {
            NOT_MEASURED.to_owned()
        }
    }
}

/// How bad an incident was, by what it did to the apps it reached.
fn incident_tone(incident: &Incident) -> Tone {
    let effects = incident.affected.iter().map(|(_, effect)| *effect);
    effects.max().map_or(Tone::Info, effect_tone)
}

pub fn view(state: &State, v: &View) -> Page {
    let now = v.now().as_millis();
    let mut page = Page::new("Analytics").summary("Track uptime, incidents and response times. Unknown periods are shown separately from downtime.");

    let Some(since) = v.data.analytics.since else {
        return page.with(Empty::new(
            "No figures yet",
            "Havn starts keeping them the moment it runs. Come back in a minute.",
        ));
    };
    let mut choice = Choice::new("Period");
    for period in Period::ALL {
        choice = choice.option(period.label(), state.period == period, Msg::Period(period));
    }
    page = page.with(choice);

    let start = now - state.period.days() * DAY_MS;
    let facts = Facts::new(
        v,
        Window {
            start,
            end: now,
            data_from: start.max(since.as_millis()).min(now),
        },
    );
    if facts.apps.is_empty() && facts.incidents.is_empty() {
        return page.with(
            Empty::new(
                "Nothing to show yet",
                "Once an app runs, this page shows how much of the time it was up, every incident, and how fast it answered.",
            )
            .action(Button::go("Go to the apps", Route::Apps)),
        );
    }
    if facts.window.data_from > facts.window.start {
        let missing = (facts.window.data_from - facts.window.start) / DAY_MS;
        page = page.notice(Notice::new(
            Tone::Info,
            format!(
                "Havn has kept figures here since {}. The first {missing} days of this period have none: charts begin there, and every share is worked out from that day on.",
                v.clock().date(since)
            ),
        ));
    }
    page = page.with(tiles(&facts));
    let open = facts
        .incidents
        .iter()
        .filter(|incident| incident.to.is_none())
        .count();
    if open > 0 {
        page = page.notice(Notice::new(
            Tone::Warn,
            format!(
                "{open} {} still going on. Duration includes time elapsed so far.",
                if open == 1 {
                    "incident is"
                } else {
                    "incidents are"
                }
            ),
        ));
    }

    page.with(availability(&facts))
        .with(Card::new("By app").with(by_app(&facts)))
        .with(charts(&facts, state.period))
        .with(incidents(&facts, state.cause))
        .with_all(facts.knows_slow.then(|| releases(&facts).into()))
        .with(load(&v.data.analytics.load))
}

fn tiles(facts: &Facts) -> Block {
    let sum = |of: fn(&Stats) -> i64| facts.apps.iter().map(|(_, stats)| of(stats)).sum::<i64>();
    let (existed, down, unknown) = (sum(|s| s.existed), sum(|s| s.down), sum(|s| s.unknown));
    let overall =
        (existed > 0).then(|| 1.0 - (down + unknown).min(existed) as f64 / existed as f64);
    let silences = facts.silences(None);
    let mut kinds = Vec::new();
    for cause in Cause::ALL {
        let of_kind = facts
            .incidents
            .iter()
            .filter(|incident| incident.cause == cause);
        let count = of_kind.count();
        if count > 0 {
            kinds.push(format!("{count} {}", cause.label().to_lowercase()));
        }
    }
    let goes_on = facts.incidents.iter().any(|incident| incident.to.is_none());
    let usual: Vec<f64> = facts
        .apps
        .iter()
        .filter_map(|(app, _)| facts.usual_ms(app).map(f64::from))
        .collect();
    let usual_ms = (!usual.is_empty()).then(|| usual.iter().sum::<f64>() / usual.len() as f64);
    let (_, failed_share) = requests_of(&facts.traffic);

    Block::Tiles(vec![
        Tile::new("Known to be up", share(overall))
            .note(format!(
                "down {}, not known {}",
                lasted(down),
                lasted(unknown)
            ))
            .tone(if down > 0 { Tone::Warn } else { Tone::Plain }),
        Tile::new("Incidents", facts.incidents.len().to_string())
            .note(if kinds.is_empty() {
                "none in this period".to_owned()
            } else {
                kinds.join(", ")
            })
            .tone(if goes_on { Tone::Warn } else { Tone::Plain }),
        Tile::new("Servers not reporting", silences.len().to_string())
            .note(format!("{} in all", lasted(facts.silent_for(&silences)))),
        Tile::new(
            "Response time, p95",
            usual_ms.map_or_else(|| facts.unmeasured(MISSING), |ms| format!("{ms:.0} ms")),
        )
        .note(if facts.measuring {
            "on a normal day, across the apps"
        } else {
            "measured by the reverse proxy, which is off"
        }),
        Tile::new(
            "Failed requests",
            failed_share.map_or_else(
                || facts.unmeasured("no requests"),
                |share| format!("{share:.2}%"),
            ),
        )
        .note(if facts.measuring {
            "answers with a server error"
        } else {
            "measured by the reverse proxy, which is off"
        }),
    ])
}

/// A strip per app and per server: when each was up.
fn availability(facts: &Facts) -> Card {
    let (v, window) = (facts.v, &facts.window);
    let app_strips: Vec<Strip> = facts
        .apps
        .iter()
        .map(|(app, stats)| {
            let worst = |bucket: (i64, i64)| {
                facts
                    .incidents
                    .iter()
                    .filter(|incident| touches(facts.span(incident), bucket))
                    .flat_map(|incident| incident.affected.iter())
                    .filter(|(name, _)| *name == app.name)
                    .map(|(_, effect)| *effect)
                    .max()
            };
            let young = app.created.as_millis() > window.data_from;
            Strip {
                label: Text::new().link(app.name.clone(), Route::app(&app.name)),
                cells: strip_cells(window, app.created.as_millis(), worst),
                note: format!(
                    "{} up{}",
                    share(stats.up_share()),
                    if young {
                        format!(", since {}", v.clock().date(app.created))
                    } else {
                        String::new()
                    }
                ),
            }
        })
        .collect();
    let nodes = v.data.cluster.nodes.iter();
    let server_strips: Vec<Strip> = nodes
        .map(|node| {
            let silences = facts.silences(Some(&node.name));
            let silent = |bucket: (i64, i64)| {
                silences
                    .iter()
                    .any(|incident| touches(facts.span(incident), bucket))
                    .then_some(Effect::NoData)
            };
            let quiet = facts.silent_for(&silences);
            Strip {
                label: Text::new().link(node.name.clone(), Route::Node(node.name.clone())),
                cells: strip_cells(window, window.data_from, silent),
                note: if quiet > 0 {
                    format!("not reporting for {}", lasted(quiet))
                } else {
                    "always reporting".to_owned()
                },
            }
        })
        .collect();
    let legend = Text::new().muted(format!(
        "Left is the start of the period, right is now. Green: up. {}Red: known to be down. Grey: no data, because its server said nothing. Blank: it did not exist yet.",
        if facts.knows_slow { "Amber: answering slowly. " } else { "" }
    ));
    let mut card = Card::new("Availability").aside(Text::new().muted(format!(
        "Each cell is {}",
        clock::span((window.bucket_ms() / 1_000).max(1) as u64)
    )));
    if app_strips.is_empty() {
        card = card.with(Empty::new(
            "No app is running",
            "Strips appear once an app has been deployed.",
        ));
    } else {
        card = card.with(Block::Strips(app_strips));
    }
    card.with(Block::Strips(server_strips)).with(legend)
}

/// A cell per bucket. Blank before `from`, when it did not exist yet.
fn strip_cells(
    window: &Window,
    from: i64,
    effect_at: impl Fn((i64, i64)) -> Option<Effect>,
) -> Vec<Tone> {
    (0..BUCKETS)
        .map(|index| {
            let bucket = window.bucket(index);
            if bucket.1 <= from.max(window.data_from) {
                // Before it existed, or before there were figures.
                Tone::Plain
            } else {
                effect_at(bucket).map_or(Tone::Good, effect_tone)
            }
        })
        .collect()
}

fn by_app(facts: &Facts) -> Table {
    let mut columns = vec![
        "App",
        "Up",
        "Down",
        "Not known",
        "Slow",
        "Incidents",
        "Restarts",
        "Usual p95",
    ];
    columns.retain(|column| facts.knows_slow || *column != "Slow");
    Table::new(columns)
        .numbers(&[1, 2, 3, 4, 5, 6, 7])
        .rows(facts.apps.iter().map(|(app, stats)| {
            let p95 = facts
                .usual_ms(app)
                .map_or_else(|| facts.unmeasured(MISSING), |ms| format!("{ms} ms"));
            let mut row = Row::new(app.name.clone())
                .cell(Text::new().link(app.name.clone(), Route::app(&app.name)))
                .cell(share(stats.up_share()))
                .cell(lasted(stats.down))
                .cell(lasted(stats.unknown));
            if facts.knows_slow {
                row = row.cell(lasted(stats.slow));
            }
            row.cell(stats.incidents.to_string())
                .cell(stats.restarts.to_string())
                .cell(p95)
        }))
        .empty(Empty::new(
            "No app is running",
            "Figures appear once an app has been deployed.",
        ))
}

/// Requests and restarts over time.
fn charts(facts: &Facts, period: Period) -> Block {
    let (v, window) = (facts.v, &facts.window);
    // Only what was measured is drawn: a bucket without figures is a gap.
    let mut p95 = Vec::with_capacity(BUCKETS);
    let mut failed = Vec::with_capacity(BUCKETS);
    let mut restarts = vec![0.0; BUCKETS];
    for index in 0..BUCKETS {
        let bucket = window.bucket(index);
        let hours: Vec<&TrafficHour> = facts
            .traffic
            .iter()
            .copied()
            .filter(|hour| (bucket.0..bucket.1).contains(&hour.hour.as_millis()))
            .collect();
        let (time, share) = requests_of(&hours);
        p95.push(time);
        failed.push(share);
    }
    let mut marks = Vec::new();
    for incident in &facts.incidents {
        let at = window.bucket_of(incident.from.as_millis().max(window.data_from));
        if incident.cause == Cause::RestartLoop {
            restarts[at] += f64::from(incident.restarts);
        }
        if marks.len() < 12 && incident.cause != Cause::DeployFailed {
            marks.push(Mark {
                at,
                label: incident.cause.label().to_owned(),
                tone: incident_tone(incident),
            });
        }
    }
    let stamp = |index: usize| {
        let at = Timestamp::from_millis(window.bucket(index).0);
        match period {
            Period::Week => v.clock().stamp(at),
            _ => v.clock().date(at),
        }
    };
    let times: Vec<String> = [0, 15, 30, 45, 59]
        .into_iter()
        .map(|index| {
            v.clock()
                .date(Timestamp::from_millis(window.bucket(index).0))
        })
        .collect();
    let point_times: Vec<String> = (0..BUCKETS).map(stamp).collect();
    let chart = |title: &str, unit: &str, points: Vec<Option<f64>>, tone: Tone| {
        Block::Chart(Chart {
            title: title.to_owned(),
            unit: unit.to_owned(),
            series: vec![Series {
                label: title.to_owned(),
                points,
                tone,
            }],
            limit: None,
            marks: marks.clone(),
            times: times.clone(),
            point_times: point_times.clone(),
        })
    };
    let restarts = chart(
        "Container restarts",
        "restarts",
        restarts.into_iter().map(Some).collect(),
        Tone::Plain,
    );
    if facts.measuring {
        Block::Grid(vec![
            chart("Response time, p95", "ms", p95, Tone::Info),
            chart("Failed requests", "%", failed, Tone::Warn),
            restarts,
        ])
    } else {
        Block::Grid(vec![
            Card::new("Response time and failed requests")
                .with(Empty::new(
                    "Not measured",
                    "The reverse proxy measures requests, and it is off on this server (havn server --proxy turns it on). Havn shows nothing rather than make figures up.",
                ))
                .into(),
            restarts,
        ])
    }
}

/// Everything that went wrong, newest first; only what `cause` caused if
/// one is chosen.
fn incidents(facts: &Facts, cause: Option<Cause>) -> Card {
    let mut listed = facts.incidents.clone();
    listed.retain(|incident| cause.is_none_or(|cause| incident.cause == cause));
    listed.sort_by(|a, b| b.from.cmp(&a.from).then(b.id.cmp(&a.id)));
    let mut causes = Choice::new("Cause").option("All", cause.is_none(), Msg::Cause(None));
    for one in Cause::ALL
        .into_iter()
        .filter(|cause| facts.knows_slow || *cause != Cause::Slow)
    {
        causes = causes.option(one.label(), cause == Some(one), Msg::Cause(Some(one)));
    }
    Card::new("Incidents")
        .aside(Text::new().muted("The list every figure above is worked out from"))
        .with(causes)
        .with(
            Table::new(["Began", "What happened", "Lasted", "Cause"])
                .rows(listed.iter().map(|incident| incident_row(facts, incident)))
                .empty(
                    Empty::new(
                        "No incidents",
                        if cause.is_some() {
                            "None with this cause in this period."
                        } else {
                            "Nothing went wrong in this period."
                        },
                    )
                    .action(Button::new("Show every cause", Msg::Cause(None))),
                ),
        )
}

fn incident_row(facts: &Facts, incident: &Incident) -> Row {
    let (from, to) = facts.span(incident);
    let mut touched = Text::new();
    for (index, (app, effect)) in incident.affected.iter().enumerate() {
        if index > 0 {
            touched = touched.and(", ");
        }
        // An app in an old incident may be long gone.
        touched = if facts.v.data.app(app).is_some() {
            touched.link(app.clone(), Route::app(app))
        } else {
            touched.mono(app.clone()).muted(" (deleted since)")
        };
        touched = touched.muted(match effect {
            Effect::Down => " down",
            Effect::NoData => " not known",
            Effect::Slow => " slow",
        });
    }
    if incident.affected.is_empty() {
        touched = touched.muted("no app stopped answering");
    }
    Row::new(incident.id.to_string())
        .cell(facts.v.at(incident.from))
        .cell(crate::kit::Cell::Lines(vec![
            text(incident.what.clone()),
            touched,
        ]))
        .cell(match incident.to {
            Some(_) => text(lasted(to - from)),
            None => Text::new()
                .toned(Tone::Warn, "still going on")
                .muted(format!(", {} so far", lasted(to - from))),
        })
        .cell(Chip::new(incident_tone(incident), incident.cause.label()))
}

/// What each release did to response times.
fn releases(facts: &Facts) -> Card {
    let v = facts.v;
    let rows = v
        .data
        .analytics
        .impacts
        .iter()
        .filter(|impact| {
            impact.at.as_millis() >= facts.window.data_from && v.data.app(&impact.app).is_some()
        })
        .map(|impact| {
            let (after, verdict) = match impact.after_ms {
                None => (
                    Text::new().muted("still measuring"),
                    Chip::new(Tone::Info, "Too new to say"),
                ),
                Some(after) => {
                    let change = f64::from(after) / f64::from(impact.before_ms.max(1));
                    let verdict = if change <= 0.9 {
                        Chip::new(Tone::Good, "Faster")
                    } else if change >= 1.1 {
                        Chip::new(Tone::Warn, "Slower")
                    } else {
                        Chip::new(Tone::Quiet, "About the same")
                    };
                    (text(format!("{after} ms")), verdict)
                }
            };
            Row::new(format!("{}-{}", impact.app, impact.version))
                .cell(Text::new().link(impact.app.clone(), Route::app(&impact.app)))
                .cell(format!("v{}", impact.version))
                .cell(v.at(impact.at))
                .cell(format!("{} ms", impact.before_ms))
                .cell(after)
                .cell(verdict)
        });
    Card::new("What each release did to response times")
        .aside(Text::new().muted("p95 in the hour before and the hour after it went live"))
        .with(
            Table::new(["App", "Release", "Went live", "Before", "After", ""])
                .numbers(&[3, 4])
                .rows(rows)
                .empty(Empty::new(
                    "No release in this period",
                    "A release shows up here once it has been live for a while.",
                )),
        )
}

/// How busy each hour of the week usually is.
fn load(week: &[Vec<f64>]) -> Card {
    let days = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    let mut card = Card::new("Load by weekday and hour").aside(Text::new().muted(
        "Each bar is an hour, midnight on the left, as a share of the busiest hour of the week",
    ));
    for (day, hours) in days.iter().zip(week) {
        card = card.with(Block::Bars(Bars {
            label: (*day).to_owned(),
            bars: hours
                .iter()
                .enumerate()
                .map(|(hour, share)| Meter {
                    ratio: share.clamp(0.0, 1.0),
                    label: format!(
                        "{day} {hour:02}:00: {:.0}% of the busiest hour",
                        share * 100.0
                    ),
                    tone: if *share >= 0.7 {
                        Tone::Info
                    } else {
                        Tone::Quiet
                    },
                })
                .collect(),
        }));
    }
    if week.is_empty() {
        card = card.with(Empty::new(
            "No load figures yet",
            "They build up over the first week.",
        ));
    }
    card
}

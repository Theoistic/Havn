//! Driving the UI the way a person would, without a browser.
//!
//! A [`Harness`] is a UI wired to a simulated cluster. Tests press buttons
//! by their label, type into fields by their label, let time pass and read
//! what is on screen:
//!
//! ```ignore
//! let mut h = Harness::at(Route::Apps);
//! h.press("New app").type_into("Name", "billing").press("Create app").wait(1);
//! assert!(h.sees("Nothing deployed yet"));
//! ```
//!
//! Two things look for trouble nobody thought to test for:
//!
//! - [`Harness::problems`] checks what is on screen against rules that hold
//!   for every screen (a button that is off says why, a table has as many
//!   cells as columns, every link leads somewhere);
//! - [`Harness::explore`] presses everything it can reach, to a depth,
//!   checking those rules and a few about behaviour after every step.

use std::collections::{BTreeSet, HashSet, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use havn_ui_core::data::{Backend, Command, Describe, Snapshot};
use havn_ui_core::kit::{
    Block, Button, Cell, Effect, Field, FieldKind, Frame, Part, Table, walk_blocks,
};
use havn_ui_core::screens::Screens;
use havn_ui_core::{Action, Route, Ui, View};

use crate::{Scenario, World};

/// Something that should not be.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Problem {
    /// Where: the address of the page.
    pub at: String,
    /// What was done to get there, from where the search began.
    pub path: Vec<String>,
    pub what: String,
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.at, self.what)?;
        if !self.path.is_empty() {
            write!(f, "\n    after: {}", self.path.join(" > "))?;
        }
        Ok(())
    }
}

/// What an exploration saw.
#[derive(Clone, Debug, Default)]
pub struct Report {
    pub states: usize,
    pub steps: usize,
    pub problems: BTreeSet<Problem>,
    /// Every command that was sent, by its name.
    pub commands: BTreeSet<&'static str>,
    /// Every address that was opened.
    pub places: BTreeSet<String>,
}

impl Report {
    /// The problems, one per line, for an assertion message.
    pub fn list(&self) -> String {
        self.problems
            .iter()
            .map(|problem| format!("  {problem}"))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// The UI and what stands behind it: the simulated [`World`] unless said
/// otherwise. Any [`Backend`] will do for flows; exploring and crawling
/// need one that can be copied, which the simulation can.
#[derive(Clone)]
pub struct Harness<B = World> {
    pub ui: Ui,
    /// What the UI talks to. Named for the simulation, the usual one.
    pub world: B,
    /// Commands sent since the last call to [`Harness::sent`].
    outbox: Vec<Command>,
}

impl Default for Harness {
    fn default() -> Self {
        Self::new()
    }
}

/// One thing a person could do next.
#[derive(Clone, Debug)]
struct Move {
    label: String,
    action: Action,
    effect: Effect,
    /// Inside a dialog that asks before something happens.
    confirmed: bool,
}

impl Harness {
    /// The seeded cluster, opened on the fleet.
    pub fn new() -> Self {
        Self::with(World::seeded(), Route::Fleet)
    }

    pub fn at(route: Route) -> Self {
        Self::with(World::seeded(), route)
    }

    pub fn with(world: World, route: Route) -> Self {
        let data = world.data.now();
        Self::over(world, data, route)
    }

    /// Makes something happen in the cluster and lets the UI hear of it.
    pub fn happen(&mut self, scenario: Scenario) -> &mut Self {
        self.world.apply(scenario);
        self.deliver(0);
        self
    }
}

impl<B: Backend> Harness<B> {
    /// A UI at `route` in front of `backend`, starting from `data`.
    pub fn over(backend: B, data: impl Into<Arc<Snapshot>>, route: Route) -> Self {
        Self {
            ui: Ui::new(data, route),
            world: backend,
            outbox: Vec::new(),
        }
    }

    pub fn frame(&self) -> Frame {
        self.ui.frame()
    }

    /// Does one thing and sends what it produces.
    pub fn act(&mut self, action: Action) -> &mut Self {
        for outgoing in self.ui.dispatch(action) {
            self.outbox.push(outgoing.command.clone());
            self.world.submit(outgoing.id, outgoing.command);
        }
        self
    }

    pub fn open(&mut self, route: Route) -> &mut Self {
        self.act(Action::Go(route))
    }

    /// Lets time pass, a second at a time, delivering what the cluster says.
    pub fn wait(&mut self, seconds: u64) -> &mut Self {
        for _ in 0..seconds {
            self.deliver(1_000);
        }
        self
    }

    fn deliver(&mut self, millis: u64) {
        for event in self.world.advance(millis) {
            for outgoing in self.ui.apply(event) {
                self.outbox.push(outgoing.command.clone());
                self.world.submit(outgoing.id, outgoing.command);
            }
        }
    }

    /// The commands sent since this was last asked, oldest first.
    pub fn sent(&mut self) -> Vec<Command> {
        std::mem::take(&mut self.outbox)
    }

    // ---- reading the screen ----

    /// Everything a person can read, a piece per line.
    pub fn text(&self) -> String {
        let frame = self.frame();
        let mut lines = Vec::new();
        frame.walk(&mut |part| match part {
            Part::Text(text) => lines.push(text.plain()),
            Part::Label(label) => lines.push(label.to_owned()),
            Part::Button(button) => lines.push(button.label.clone()),
            Part::Field(field) => {
                lines.push(field.label.clone());
                lines.extend(field.error.clone());
            }
            _ => {}
        });
        lines.join("\n")
    }

    pub fn sees(&self, needle: &str) -> bool {
        self.text().contains(needle)
    }

    /// What can be done right now. While a question is open only its
    /// answers count, and while search is open only search, as on screen.
    fn moves(frame: &Frame) -> Vec<Move> {
        let mut moves = Vec::new();
        let mut add = |part: Part, confirmed: bool| {
            if let Part::Button(button) = part
                && button.is_enabled()
            {
                moves.push(Move {
                    label: button.label.clone(),
                    action: button.action.clone(),
                    effect: button.effect,
                    confirmed,
                });
            }
        };
        if let Some(dialog) = &frame.page.dialog {
            walk_blocks(&dialog.body, &mut |part| add(part, true));
            add(Part::Button(&dialog.confirm), true);
            add(Part::Button(&dialog.cancel), true);
        } else if let Some(palette) = &frame.palette {
            add(Part::Button(&palette.close), false);
            for hit in &palette.hits {
                add(Part::Button(&hit.button), false);
            }
        } else {
            frame.walk(&mut |part| add(part, false));
        }
        moves
    }

    fn fields(frame: &Frame) -> Vec<Field> {
        let mut fields = Vec::new();
        let mut add = |part: Part| {
            if let Part::Field(field) = part
                && field.ready.is_yes()
            {
                fields.push(field.clone());
            }
        };
        if let Some(dialog) = &frame.page.dialog {
            walk_blocks(&dialog.body, &mut add);
        } else if let Some(palette) = &frame.palette {
            add(Part::Field(&palette.field));
        } else {
            frame.walk(&mut add);
        }
        fields
    }

    /// The button with this label, whether or not it can be pressed.
    pub fn button(&self, label: &str) -> Option<Button> {
        let frame = self.frame();
        let mut found = None;
        frame.walk(&mut |part| {
            if let Part::Button(button) = part
                && button.label == label
                && found.is_none()
            {
                found = Some(button.clone());
            }
        });
        found
    }

    /// Presses the one button with this label that can be pressed.
    ///
    /// # Panics
    /// When no such button can be pressed, or several can: the message
    /// lists what is on screen.
    pub fn press(&mut self, label: &str) -> &mut Self {
        let frame = self.frame();
        let matching: Vec<Move> = Self::moves(&frame)
            .into_iter()
            .filter(|m| m.label == label)
            .collect();
        match matching.as_slice() {
            [one] => {
                let action = one.action.clone();
                self.act(action)
            }
            [] => {
                let off = self
                    .button(label)
                    .map(|button| format!("{:?}, busy: {}", button.ready, button.busy));
                let on_screen: Vec<String> =
                    Self::moves(&frame).into_iter().map(|m| m.label).collect();
                panic!(
                    "no button \"{label}\" can be pressed at {} (that button: {off:?}); pressable: {on_screen:?}",
                    self.ui.route.path()
                );
            }
            several => {
                // The same control drawn for each row: all must mean the
                // same for a bare label to be enough.
                let first = several[0].action.clone();
                assert!(
                    several.iter().all(|m| m.action == first),
                    "{} buttons are labelled \"{label}\" at {} and do different things; use press_in",
                    several.len(),
                    self.ui.route.path()
                );
                self.act(first)
            }
        }
    }

    /// Presses a button of the question that is open. Use it when the page
    /// behind has a button with the same label.
    pub fn press_in_dialog(&mut self, label: &str) -> &mut Self {
        let frame = self.frame();
        assert!(
            frame.page.dialog.is_some(),
            "no question is open at {}",
            self.ui.route.path()
        );
        self.press(label)
    }

    /// The moment the screen's figures are from.
    pub fn frame_time(&self) -> havn_types::Timestamp {
        self.ui.data.now
    }

    /// Presses a button in the table row with this key.
    pub fn press_in(&mut self, row: &str, label: &str) -> &mut Self {
        let frame = self.frame();
        let mut found: Option<Button> = None;
        let mut rows = Vec::new();
        frame.walk(&mut |part| {
            if let Part::Table(table) = part {
                for candidate in &table.rows {
                    rows.push(candidate.key.clone());
                    if candidate.key != row {
                        continue;
                    }
                    for cell in &candidate.cells {
                        let buttons: Vec<&Button> = match cell {
                            Cell::Buttons(buttons) => buttons.iter().collect(),
                            Cell::Stepper(stepper) => vec![&stepper.less, &stepper.more],
                            _ => Vec::new(),
                        };
                        if let Some(button) =
                            buttons.into_iter().find(|button| button.label == label)
                        {
                            found.get_or_insert_with(|| button.clone());
                        }
                    }
                }
            }
        });
        let Some(button) = found else {
            panic!(
                "no button \"{label}\" in a row \"{row}\" at {}; rows: {rows:?}",
                self.ui.route.path()
            );
        };
        assert!(
            button.is_enabled(),
            "\"{label}\" in row \"{row}\" cannot be pressed: {:?}",
            button.ready
        );
        self.act(button.action)
    }

    /// Types `text` into the field with this label, replacing what is there.
    pub fn type_into(&mut self, label: &str, text: &str) -> &mut Self {
        let frame = self.frame();
        let fields = Self::fields(&frame);
        let Some(field) = fields.iter().find(|field| field.label == label) else {
            let labels: Vec<&str> = fields.iter().map(|field| field.label.as_str()).collect();
            panic!(
                "no field \"{label}\" at {}; fields: {labels:?}",
                self.ui.route.path()
            );
        };
        let action = (field.on_input)(text.to_owned());
        self.act(action)
    }

    // ---- rules that hold on every screen ----

    /// Everything on screen right now that breaks a rule.
    pub fn problems(&self) -> Vec<Problem> {
        let frame = self.frame();
        let at = self.ui.route.path();
        let mut found = Vec::new();
        let mut say = |what: String| {
            found.push(Problem {
                at: at.clone(),
                path: Vec::new(),
                what,
            })
        };

        if frame.page.title.trim().is_empty() {
            say("the page has no title".to_owned());
        }
        let view = View {
            data: &self.ui.data,
            pending: &[],
            browser_offset: self.ui.browser_offset,
            session_ended: self.ui.session_ended,
        };
        // The sign-in page is where an ended session is dealt with, so its
        // controls work while everything else is switched off.
        let signing_in = (self.ui.route == Route::SignIn || !self.ui.data.session.signed_in())
            && self.ui.link == havn_ui_core::Link::Up;
        let fresh = Screens::default();
        let mut seen_links = HashSet::new();
        frame.walk(&mut |part| match part {
            Part::Button(button) => {
                if button.label.trim().is_empty() {
                    say("a button has no label".to_owned());
                }
                if let havn_ui_core::kit::Ready::No(reason) = &button.ready
                    && reason.trim().is_empty()
                {
                    say(format!(
                        "\"{}\" is switched off without saying why",
                        button.label
                    ));
                }
                if !self.ui.can_send()
                    && !signing_in
                    && button.effect == Effect::Sends
                    && button.is_enabled()
                {
                    say(format!(
                        "\"{}\" can be pressed although nothing can be sent",
                        button.label
                    ));
                }
            }
            Part::Field(field) => {
                if field.label.trim().is_empty() {
                    say("a field has no label".to_owned());
                }
                if let FieldKind::Select(options) = &field.kind {
                    if options.is_empty() {
                        say(format!(
                            "the list \"{}\" has nothing to choose from",
                            field.label
                        ));
                    } else if !options.iter().any(|(value, _)| *value == field.value) {
                        say(format!(
                            "the list \"{}\" shows \"{}\", which is not one of its choices",
                            field.label, field.value
                        ));
                    }
                }
            }
            Part::Text(text) => check_words(&text.plain(), &mut say),
            Part::Label(label) => check_words(label, &mut say),
            Part::Table(table) => check_table(table, &mut say),
            Part::Link(route) => {
                if seen_links.insert(route.clone()) && fresh.view(route, &view).missing {
                    say(format!(
                        "a link leads to {}, where there is nothing",
                        route.path()
                    ));
                }
            }
            Part::Empty(empty) => {
                if empty.title.trim().is_empty() || empty.text.is_empty() {
                    say("an empty state does not say what is missing or why".to_owned());
                }
            }
            Part::Dialog(dialog) => {
                if !dialog.cancel.is_enabled() || dialog.cancel.effect != Effect::Local {
                    say(format!(
                        "the question \"{}\" cannot simply be closed",
                        dialog.title
                    ));
                }
            }
        });
        check_numbers(&frame.page.body, &mut say);
        found
    }
}

impl<B: Backend + Clone> Harness<B> {
    /// Presses and types everything reachable from here, breadth first,
    /// until `most_states` different screens were seen or nothing is left
    /// within `depth` steps. Every screen on the way is checked.
    pub fn explore(&self, most_states: usize, depth: usize) -> Report {
        let mut report = Report::default();
        let mut seen = HashSet::new();
        let mut queue: VecDeque<(Harness<B>, Vec<String>)> = VecDeque::new();
        seen.insert(self.fingerprint());
        queue.push_back((self.clone(), Vec::new()));

        while let Some((state, path)) = queue.pop_front() {
            report.states += 1;
            report.places.insert(state.ui.route.path());
            for mut problem in state.problems() {
                problem.path = path.clone();
                report.problems.insert(problem);
            }
            if path.len() >= depth || report.states >= most_states {
                continue;
            }
            for (label, step) in state.next_steps() {
                report.steps += 1;
                let mut next = state.clone();
                let mut path = path.clone();
                path.push(label.clone());
                let outcome = catch_unwind(AssertUnwindSafe(|| {
                    let problems = step.run(&mut next);
                    (next, problems)
                }));
                let (next, problems) = match outcome {
                    Ok(result) => result,
                    Err(panic) => {
                        let message = panic
                            .downcast_ref::<String>()
                            .cloned()
                            .or_else(|| panic.downcast_ref::<&str>().map(|text| (*text).to_owned()))
                            .unwrap_or_else(|| "a panic".to_owned());
                        report.problems.insert(Problem {
                            at: state.ui.route.path(),
                            path,
                            what: format!("it crashed: {message}"),
                        });
                        continue;
                    }
                };
                for what in problems {
                    report.problems.insert(Problem {
                        at: state.ui.route.path(),
                        path: path.clone(),
                        what,
                    });
                }
                for command in next.outbox.iter() {
                    report.commands.insert(command.describe().action);
                }
                if seen.insert(next.fingerprint()) {
                    queue.push_back((next, path));
                }
            }
        }
        report
    }

    /// What tells two screens apart for the search: the place, what can be
    /// pressed, what is typed, which rows there are. Figures that move by
    /// themselves are left out, or no two moments would be the same.
    fn fingerprint(&self) -> u64 {
        let frame = self.frame();
        let mut hasher = DefaultHasher::new();
        self.ui.route.path().hash(&mut hasher);
        frame.page.title.hash(&mut hasher);
        frame
            .page
            .dialog
            .as_ref()
            .map(|dialog| dialog.title.clone())
            .hash(&mut hasher);
        frame.palette.is_some().hash(&mut hasher);
        self.ui.can_send().hash(&mut hasher);
        let mut rows = BTreeSet::new();
        frame.walk(&mut |part| match part {
            Part::Button(button) => (&button.label, button.is_enabled()).hash(&mut hasher),
            Part::Field(field) => {
                (&field.label, &field.value, field.error.is_some()).hash(&mut hasher)
            }
            Part::Table(table) => rows.extend(table.rows.iter().map(|row| row.key.clone())),
            Part::Empty(empty) => empty.title.hash(&mut hasher),
            _ => {}
        });
        rows.hash(&mut hasher);
        let mut settings = Vec::new();
        collect_settings(&frame.page.body, &mut settings);
        if let Some(dialog) = &frame.page.dialog {
            collect_settings(&dialog.body, &mut settings);
        }
        settings.hash(&mut hasher);
        hasher.finish()
    }

    fn next_steps(&self) -> Vec<(String, Step)> {
        let frame = self.frame();
        let mut steps = Vec::new();
        for m in Self::moves(&frame) {
            steps.push((format!("press \"{}\"", m.label), Step::Press(m)));
        }
        for field in Self::fields(&frame) {
            let samples: Vec<String> = match &field.kind {
                FieldKind::Select(options) => options
                    .iter()
                    .take(3)
                    .map(|(value, _)| value.clone())
                    .collect(),
                // Something plausible, something wrong, nothing, and the
                // name on the page, which is what "type the name" wants.
                _ => vec![
                    "billing".to_owned(),
                    "Not valid!".to_owned(),
                    String::new(),
                    frame
                        .page
                        .title
                        .split(':')
                        .next()
                        .unwrap_or_default()
                        .trim()
                        .to_owned(),
                    "x".repeat(300),
                ],
            };
            for sample in samples {
                if sample == field.value {
                    continue;
                }
                let shown: String = sample.chars().take(16).collect();
                steps.push((
                    format!("type \"{shown}\" into \"{}\"", field.label),
                    Step::Type((field.on_input)(sample)),
                ));
            }
        }
        // One link of each kind is enough to know the kind works.
        if frame.page.dialog.is_none() && frame.palette.is_none() {
            let mut kinds = HashSet::new();
            frame.walk(&mut |part| {
                if let Part::Link(route) = part
                    && kinds.insert(std::mem::discriminant(route))
                    && *route != self.ui.route
                {
                    steps.push((format!("open {}", route.path()), Step::Open(route.clone())));
                }
            });
        }
        if !self.ui.pending.is_empty()
            || self
                .ui
                .data
                .deploys
                .iter()
                .any(|deploy| deploy.state.is_active())
        {
            steps.push(("wait 10 s".to_owned(), Step::Wait(10)));
        }
        steps
    }
}

/// One step of an exploration.
enum Step {
    Press(Move),
    Type(Action),
    Open(Route),
    Wait(u64),
}

impl Step {
    /// Does the step and returns what went wrong in doing it.
    fn run<B: Backend>(self, harness: &mut Harness<B>) -> Vec<String> {
        let mut problems = Vec::new();
        harness.outbox.clear();
        match self {
            Step::Press(m) => {
                harness.act(m.action);
                for command in &harness.outbox {
                    let described = command.describe();
                    // Signing in again and "try now" are the way out of
                    // not being able to send, so they are let through.
                    let session = matches!(command, Command::Session(_));
                    if m.effect == Effect::Local && !session {
                        problems.push(format!(
                            "\"{}\" is marked as changing only the screen, but sent {}",
                            m.label, described.action
                        ));
                    }
                    if described.destructive && !m.confirmed {
                        problems.push(format!(
                            "\"{}\" sent {} ({}) without asking first",
                            m.label, described.action, described.target
                        ));
                    }
                }
            }
            Step::Type(action) => {
                harness.act(action);
                if let Some(command) = harness.outbox.first() {
                    problems.push(format!("typing sent {}", command.describe().action));
                }
            }
            Step::Open(route) => {
                harness.open(route);
            }
            Step::Wait(seconds) => {
                harness.wait(seconds);
            }
        }
        // Answers arrive within a second while the connection is up. A
        // step that asked for nothing needs no waiting.
        if !harness.ui.pending.is_empty() {
            harness.wait(1);
        }
        if harness.ui.can_send() && !harness.ui.pending.is_empty() {
            harness.wait(2);
            if let Some(stuck) = harness.ui.pending.first() {
                problems.push(format!(
                    "{} was never answered",
                    stuck.command.describe().action
                ));
            }
        }
        problems
    }
}

/// Words that only reach a screen by mistake.
fn check_words(words: &str, say: &mut dyn FnMut(String)) {
    for marker in [
        "NaN", "Some(", "None)", "Option<", "{:", "Err(", "Ok(", "\u{fffd}", "inf ",
    ] {
        if words.contains(marker) {
            let shown: String = words.chars().take(60).collect();
            say(format!(
                "\"{shown}\" shows \"{marker}\", which no person should see"
            ));
        }
    }
}

fn check_table(table: &Table, say: &mut dyn FnMut(String)) {
    let name = table
        .columns
        .first()
        .map_or("a table", |column| column.label.as_str())
        .to_owned();
    if table.columns.is_empty() {
        say("a table has no columns".to_owned());
    }
    let mut keys = HashSet::new();
    for row in &table.rows {
        if row.cells.len() != table.columns.len() {
            say(format!(
                "the row \"{}\" of the table \"{name}\" has {} cells for {} columns",
                row.key,
                row.cells.len(),
                table.columns.len()
            ));
        }
        if !keys.insert(&row.key) {
            say(format!(
                "two rows of the table \"{name}\" share the key \"{}\"",
                row.key
            ));
        }
    }
    if table.rows.is_empty() && table.empty.is_none() {
        say(format!(
            "the table \"{name}\" can be empty and does not say why"
        ));
    }
}

fn check_meter(ratio: f64, label: &str, say: &mut dyn FnMut(String)) {
    if !ratio.is_finite() || ratio < 0.0 {
        say(format!(
            "the bar \"{label}\" has the impossible share {ratio}"
        ));
    }
}

/// Bars and lines must be drawn from real numbers.
fn check_numbers(blocks: &[Block], say: &mut dyn FnMut(String)) {
    for block in blocks {
        match block {
            Block::Card(card) => check_numbers(&card.body, say),
            Block::Columns { wide, side } => {
                check_numbers(wide, say);
                check_numbers(side, say);
            }
            Block::Grid(blocks) => check_numbers(blocks, say),
            Block::Meter(m) => check_meter(m.ratio, &m.label, say),
            Block::Bars(bars) => bars
                .bars
                .iter()
                .for_each(|m| check_meter(m.ratio, &m.label, say)),
            Block::Table(table) => {
                for row in &table.rows {
                    for cell in &row.cells {
                        match cell {
                            Cell::Meter(m) => check_meter(m.ratio, &m.label, say),
                            Cell::Spark(spark)
                                if spark.values.iter().any(|value| !value.is_finite()) =>
                            {
                                say(format!(
                                    "a trend line in the row \"{}\" has a value that is not a number",
                                    row.key
                                ));
                            }
                            _ => {}
                        }
                    }
                    check_numbers(&row.detail, say);
                }
            }
            Block::Chart(chart) => {
                let broken = chart.series.iter().any(|series| {
                    series
                        .points
                        .iter()
                        .flatten()
                        .any(|point| !point.is_finite())
                });
                if broken {
                    say(format!(
                        "the chart \"{}\" has a value that is not a number",
                        chart.title
                    ));
                }
                if chart.marks.iter().any(|mark| {
                    chart
                        .series
                        .iter()
                        .any(|series| mark.at >= series.points.len().max(1))
                }) {
                    say(format!(
                        "the chart \"{}\" has a mark outside its time span",
                        chart.title
                    ));
                }
            }
            _ => {}
        }
    }
}

impl<B: Backend + Clone> Harness<B> {
    /// Follows every link from here to every page that can be reached, and
    /// checks each page once. Nothing is pressed except links, so this is
    /// quick enough to run in every situation the cluster can be in.
    pub fn crawl(&self) -> Report {
        /// More than any real installation has pages worth looking at.
        const MOST: usize = 1_500;
        let mut report = Report::default();
        let mut seen: HashSet<Route> = HashSet::from([self.ui.route.clone()]);
        let mut queue: VecDeque<(Route, Vec<String>)> =
            VecDeque::from([(self.ui.route.clone(), Vec::new())]);

        while let Some((route, path)) = queue.pop_front() {
            let mut page = self.clone();
            let opened = catch_unwind(AssertUnwindSafe(|| {
                page.open(route.clone());
                (page.problems(), page.frame())
            }));
            let (problems, frame) = match opened {
                Ok(result) => result,
                Err(_) => {
                    report.problems.insert(Problem {
                        at: route.path(),
                        path,
                        what: "opening it crashed".to_owned(),
                    });
                    continue;
                }
            };
            report.states += 1;
            report.places.insert(route.path());
            for mut problem in problems {
                problem.path = path.clone();
                report.problems.insert(problem);
            }
            if frame.page.missing {
                report.problems.insert(Problem {
                    at: route.path(),
                    path: path.clone(),
                    what: "a link led here, and there is nothing here".to_owned(),
                });
            }
            let mut next = Vec::new();
            frame.walk(&mut |part| match part {
                Part::Link(to) => next.push(to.clone()),
                Part::Button(button) => {
                    if let Action::Go(to) = &button.action {
                        next.push(to.clone());
                    }
                }
                _ => {}
            });
            for to in next {
                if seen.len() < MOST && seen.insert(to.clone()) {
                    let mut path = path.clone();
                    path.push(format!("open {}", to.path()));
                    queue.push_back((to, path));
                }
            }
        }
        report
    }
}

/// Which switches are on and which choices are picked, in page order.
fn collect_settings(blocks: &[Block], out: &mut Vec<bool>) {
    for block in blocks {
        match block {
            Block::Card(card) => collect_settings(&card.body, out),
            Block::Columns { wide, side } => {
                collect_settings(wide, out);
                collect_settings(side, out);
            }
            Block::Grid(blocks) => collect_settings(blocks, out),
            Block::Switch(switch) => out.push(switch.on),
            Block::Choice(choice) => out.extend(choice.options.iter().map(|option| option.on)),
            Block::Table(table) => {
                for row in &table.rows {
                    collect_settings(&row.detail, out);
                }
            }
            _ => {}
        }
    }
}

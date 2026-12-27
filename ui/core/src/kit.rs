//! The vocabulary every screen is written in.
//!
//! A screen is a function from state to a [`Page`]: plain data that says
//! what is on it (a table with these rows, a button that does this), never
//! how it is drawn. The rendering crate draws each kind of block once, for
//! every screen. Tests read the same data, so what they check is what a
//! person sees.
//!
//! Keep this vocabulary about meaning, not looks. If a screen needs
//! something new, add a block that names what it is.

use crate::action::Action;
use crate::route::Route;

/// What a colour means. The stylesheet decides the colour.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Tone {
    #[default]
    Plain,
    Good,
    Warn,
    Bad,
    Info,
    /// De-emphasised: secondary, stale or switched off.
    Quiet,
}

// ---- text ----

/// A run of text with one style, optionally a link.
#[derive(Clone, Debug)]
pub struct Span {
    pub text: String,
    pub tone: Tone,
    pub strong: bool,
    pub mono: bool,
    pub to: Option<Route>,
}

/// A line or paragraph made of spans.
#[derive(Clone, Debug, Default)]
pub struct Text(pub Vec<Span>);

impl Text {
    pub fn new() -> Self {
        Self::default()
    }

    fn with(mut self, text: impl Into<String>, edit: impl FnOnce(&mut Span)) -> Self {
        let mut span = Span {
            text: text.into(),
            tone: Tone::Plain,
            strong: false,
            mono: false,
            to: None,
        };
        edit(&mut span);
        self.0.push(span);
        self
    }

    pub fn and(self, text: impl Into<String>) -> Self {
        self.with(text, |_| {})
    }

    pub fn strong(self, text: impl Into<String>) -> Self {
        self.with(text, |span| span.strong = true)
    }

    /// Names, commands, ids: anything a person might copy.
    pub fn mono(self, text: impl Into<String>) -> Self {
        self.with(text, |span| span.mono = true)
    }

    pub fn muted(self, text: impl Into<String>) -> Self {
        self.with(text, |span| span.tone = Tone::Quiet)
    }

    pub fn toned(self, tone: Tone, text: impl Into<String>) -> Self {
        self.with(text, |span| {
            span.tone = tone;
            span.strong = true;
        })
    }

    pub fn link(self, text: impl Into<String>, to: Route) -> Self {
        self.with(text, |span| span.to = Some(to))
    }

    /// This, and then `more`.
    pub fn and_all(mut self, more: Text) -> Self {
        self.0.extend(more.0);
        self
    }

    /// The words alone, as a person would read them.
    pub fn plain(&self) -> String {
        self.0.iter().map(|span| span.text.as_str()).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.0.iter().all(|span| span.text.trim().is_empty())
    }
}

impl From<&str> for Text {
    fn from(text: &str) -> Self {
        Text::new().and(text)
    }
}

impl From<String> for Text {
    fn from(text: String) -> Self {
        Text::new().and(text)
    }
}

/// Shorthand for plain text.
pub fn text(text: impl Into<String>) -> Text {
    Text::new().and(text)
}

/// Shorthand for de-emphasised text.
pub fn muted(text: impl Into<String>) -> Text {
    Text::new().muted(text)
}

/// Shorthand for a name or command.
pub fn mono(text: impl Into<String>) -> Text {
    Text::new().mono(text)
}

// ---- controls ----

/// How much a button stands out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Look {
    #[default]
    Plain,
    /// The one thing the screen is for.
    Primary,
    /// Destroys or interrupts something.
    Danger,
    Quiet,
}

/// Whether pressing asks the server for something.
///
/// Buttons that do are switched off, with a reason, while the connection
/// is lost or the session has ended. Tests check that the marking is true.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Changes only what is on screen.
    Local,
    Sends,
}

/// Whether a control can be used, and if not, why. The reason is shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ready {
    Yes,
    No(String),
}

impl Ready {
    pub fn is_yes(&self) -> bool {
        matches!(self, Ready::Yes)
    }

    /// Ready unless `blocked`, with `reason` shown when it is.
    pub fn unless(blocked: bool, reason: impl Into<String>) -> Self {
        if blocked {
            Ready::No(reason.into())
        } else {
            Ready::Yes
        }
    }
}

#[derive(Clone, Debug)]
pub struct Button {
    pub label: String,
    pub action: Action,
    pub look: Look,
    pub effect: Effect,
    pub ready: Ready,
    /// The request this button sent has not been answered yet.
    pub busy: bool,
}

impl Button {
    /// A button that changes only what is on screen.
    pub fn new(label: impl Into<String>, action: impl Into<Action>) -> Self {
        Self {
            label: label.into(),
            action: action.into(),
            look: Look::Plain,
            effect: Effect::Local,
            ready: Ready::Yes,
            busy: false,
        }
    }

    /// A button that asks the server for something.
    pub fn send(label: impl Into<String>, action: impl Into<Action>) -> Self {
        Self {
            effect: Effect::Sends,
            ..Self::new(label, action)
        }
    }

    /// A button that opens another screen.
    pub fn go(label: impl Into<String>, to: Route) -> Self {
        Self::new(label, Action::Go(to))
    }

    pub fn primary(mut self) -> Self {
        self.look = Look::Primary;
        self
    }

    pub fn danger(mut self) -> Self {
        self.look = Look::Danger;
        self
    }

    pub fn quiet(mut self) -> Self {
        self.look = Look::Quiet;
        self
    }

    /// Switched off, with the reason shown, when `blocked`.
    pub fn unless(mut self, blocked: bool, reason: impl Into<String>) -> Self {
        if blocked && self.ready.is_yes() {
            self.ready = Ready::No(reason.into());
        }
        self
    }

    /// The same when there is a `reason`.
    pub fn blocked_by(self, reason: Option<impl Into<String>>) -> Self {
        match reason {
            Some(reason) => self.unless(true, reason),
            None => self,
        }
    }

    pub fn busy_if(mut self, busy: bool) -> Self {
        self.busy = busy;
        self
    }

    pub fn is_enabled(&self) -> bool {
        self.ready.is_yes() && !self.busy
    }
}

/// An on/off setting. The button's label names the setting.
#[derive(Clone, Debug)]
pub struct Switch {
    pub on: bool,
    pub button: Button,
    pub note: Option<Text>,
}

/// One of several, shown side by side.
#[derive(Clone, Debug)]
pub struct Choice {
    pub label: String,
    pub options: Vec<ChoiceOption>,
}

#[derive(Clone, Debug)]
pub struct ChoiceOption {
    pub on: bool,
    pub button: Button,
}

impl Choice {
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            options: Vec::new(),
        }
    }

    pub fn option(mut self, label: impl Into<String>, on: bool, action: impl Into<Action>) -> Self {
        self.options.push(ChoiceOption {
            on,
            button: Button::new(label, action),
        });
        self
    }
}

/// A number with a button on either side.
#[derive(Clone, Debug)]
pub struct Stepper {
    pub value: String,
    pub less: Button,
    pub more: Button,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldKind {
    Text,
    /// Shown as dots.
    Secret,
    Number,
    Search,
    /// Several lines.
    Area,
    /// One of a list: `(value, label)`.
    Select(Vec<(String, String)>),
    /// A tick box. The value is `true` or `false`.
    Check,
    /// A slider between two whole numbers. The value is the number.
    Range {
        min: i64,
        max: i64,
    },
    /// A date and time, written `2026-12-19T15:58`.
    DateTime,
}

/// A place to type. Typing changes only the screen; a button sends.
#[derive(Clone, Debug)]
pub struct Field {
    pub label: String,
    pub value: String,
    pub kind: FieldKind,
    /// The action that carries what was typed.
    pub on_input: fn(String) -> Action,
    pub placeholder: String,
    pub help: Option<String>,
    /// What is wrong with the value, shown under the field.
    pub error: Option<String>,
    pub ready: Ready,
}

impl Field {
    pub fn new(
        label: impl Into<String>,
        value: impl Into<String>,
        on_input: fn(String) -> Action,
    ) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
            kind: FieldKind::Text,
            on_input,
            placeholder: String::new(),
            help: None,
            error: None,
            ready: Ready::Yes,
        }
    }

    pub fn kind(mut self, kind: FieldKind) -> Self {
        self.kind = kind;
        self
    }

    pub fn select<V: Into<String>, L: Into<String>>(
        mut self,
        options: impl IntoIterator<Item = (V, L)>,
    ) -> Self {
        self.kind = FieldKind::Select(
            options
                .into_iter()
                .map(|(v, l)| (v.into(), l.into()))
                .collect(),
        );
        self
    }

    pub fn placeholder(mut self, placeholder: impl Into<String>) -> Self {
        self.placeholder = placeholder.into();
        self
    }

    pub fn help(mut self, help: impl Into<String>) -> Self {
        self.help = Some(help.into());
        self
    }

    pub fn error(mut self, error: Option<String>) -> Self {
        self.error = error;
        self
    }

    pub fn unless(mut self, blocked: bool, reason: impl Into<String>) -> Self {
        if blocked {
            self.ready = Ready::No(reason.into());
        }
        self
    }
}

/// Fields that are filled in and sent together. Enter presses `submit`.
#[derive(Clone, Debug)]
pub struct Form {
    pub fields: Vec<Field>,
    pub submit: Button,
    pub cancel: Option<Button>,
    pub note: Option<Text>,
}

// ---- small pieces ----

#[derive(Clone, Debug)]
pub struct Chip {
    pub label: String,
    pub tone: Tone,
}

impl Chip {
    pub fn new(tone: Tone, label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            tone,
        }
    }
}

/// A share of something, as a bar. `ratio` may pass 1 when over a limit.
#[derive(Clone, Debug)]
pub struct Meter {
    pub ratio: f64,
    pub label: String,
    pub tone: Tone,
}

/// A small trend line with no axes.
#[derive(Clone, Debug)]
pub struct Spark {
    pub values: Vec<f64>,
    /// The value at the top of the box, such as a limit.
    pub ceiling: Option<f64>,
    pub tone: Tone,
}

/// One big number.
#[derive(Clone, Debug)]
pub struct Tile {
    pub label: String,
    pub value: String,
    pub note: Option<Text>,
    pub tone: Tone,
    pub to: Option<Route>,
}

impl Tile {
    pub fn new(label: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
            note: None,
            tone: Tone::Plain,
            to: None,
        }
    }

    pub fn note(mut self, note: impl Into<Text>) -> Self {
        self.note = Some(note.into());
        self
    }

    pub fn tone(mut self, tone: Tone) -> Self {
        self.tone = tone;
        self
    }

    pub fn to(mut self, to: Route) -> Self {
        self.to = Some(to);
        self
    }
}

/// A named value in a list of facts.
#[derive(Clone, Debug)]
pub struct Fact {
    pub label: String,
    pub value: Text,
}

/// Something worth saying above or inside the content, with what to do.
#[derive(Clone, Debug)]
pub struct Notice {
    pub tone: Tone,
    pub text: Text,
    pub actions: Vec<Button>,
}

impl Notice {
    pub fn new(tone: Tone, text: impl Into<Text>) -> Self {
        Self {
            tone,
            text: text.into(),
            actions: Vec::new(),
        }
    }

    pub fn action(mut self, button: Button) -> Self {
        self.actions.push(button);
        self
    }
}

/// Shown where a list or a page has nothing in it: why, and what next.
#[derive(Clone, Debug)]
pub struct Empty {
    pub title: String,
    pub text: Text,
    pub action: Option<Button>,
}

impl Empty {
    pub fn new(title: impl Into<String>, text: impl Into<Text>) -> Self {
        Self {
            title: title.into(),
            text: text.into(),
            action: None,
        }
    }

    pub fn action(mut self, button: Button) -> Self {
        self.action = Some(button);
        self
    }
}

// ---- tables ----

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Align {
    #[default]
    Start,
    /// Numbers.
    End,
}

#[derive(Clone, Debug)]
pub struct Column {
    pub label: String,
    pub align: Align,
}

#[derive(Clone, Debug)]
pub enum Cell {
    Text(Text),
    /// Two or more short lines.
    Lines(Vec<Text>),
    Chip(Chip),
    Meter(Meter),
    Spark(Spark),
    /// Boxed: it holds two whole buttons, far more than the other cells.
    Stepper(Box<Stepper>),
    Buttons(Vec<Button>),
}

impl From<Text> for Cell {
    fn from(value: Text) -> Self {
        Cell::Text(value)
    }
}
impl From<&str> for Cell {
    fn from(value: &str) -> Self {
        Cell::Text(value.into())
    }
}
impl From<String> for Cell {
    fn from(value: String) -> Self {
        Cell::Text(value.into())
    }
}
impl From<Chip> for Cell {
    fn from(value: Chip) -> Self {
        Cell::Chip(value)
    }
}
impl From<Meter> for Cell {
    fn from(value: Meter) -> Self {
        Cell::Meter(value)
    }
}
impl From<Spark> for Cell {
    fn from(value: Spark) -> Self {
        Cell::Spark(value)
    }
}
impl From<Stepper> for Cell {
    fn from(value: Stepper) -> Self {
        Cell::Stepper(Box::new(value))
    }
}
impl From<Vec<Button>> for Cell {
    fn from(value: Vec<Button>) -> Self {
        Cell::Buttons(value)
    }
}
impl From<Button> for Cell {
    fn from(value: Button) -> Self {
        Cell::Buttons(vec![value])
    }
}

#[derive(Clone, Debug)]
pub struct Row {
    /// Unique within the table, and stable while the row lives.
    pub key: String,
    pub cells: Vec<Cell>,
    pub tone: Tone,
    /// More about this row, shown under it when opened.
    pub detail: Vec<Block>,
}

impl Row {
    pub fn new(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            cells: Vec::new(),
            tone: Tone::Plain,
            detail: Vec::new(),
        }
    }

    pub fn cell(mut self, cell: impl Into<Cell>) -> Self {
        self.cells.push(cell.into());
        self
    }

    pub fn tone(mut self, tone: Tone) -> Self {
        self.tone = tone;
        self
    }

    pub fn detail(mut self, blocks: Vec<Block>) -> Self {
        self.detail = blocks;
        self
    }
}

#[derive(Clone, Debug, Default)]
pub struct Table {
    pub columns: Vec<Column>,
    pub rows: Vec<Row>,
    /// What to show in place of the rows when there are none.
    pub empty: Option<Empty>,
    /// Under the rows: how many are shown, and a way to get more.
    pub foot: Option<Notice>,
}

impl Table {
    pub fn new<S: Into<String>>(columns: impl IntoIterator<Item = S>) -> Self {
        Self {
            columns: columns
                .into_iter()
                .map(|label| Column {
                    label: label.into(),
                    align: Align::Start,
                })
                .collect(),
            ..Self::default()
        }
    }

    /// Right-aligns the columns at these positions.
    pub fn numbers(mut self, columns: &[usize]) -> Self {
        for index in columns {
            if let Some(column) = self.columns.get_mut(*index) {
                column.align = Align::End;
            }
        }
        self
    }

    pub fn rows(mut self, rows: impl IntoIterator<Item = Row>) -> Self {
        self.rows.extend(rows);
        self
    }

    pub fn empty(mut self, empty: Empty) -> Self {
        self.empty = Some(empty);
        self
    }

    pub fn foot(mut self, foot: Notice) -> Self {
        self.foot = Some(foot);
        self
    }
}

// ---- larger pieces ----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepState {
    Done,
    Now,
    Waiting,
    Failed,
    Skipped,
}

/// One step of something that happens in order.
#[derive(Clone, Debug)]
pub struct Step {
    pub title: String,
    pub state: StepState,
    pub detail: Option<Text>,
    pub time: Option<String>,
}

/// One line of output.
#[derive(Clone, Debug)]
pub struct LogLine {
    pub time: String,
    /// Which container or step wrote it.
    pub source: String,
    pub tone: Tone,
    pub text: String,
}

/// A line over time. `None` is a moment with no data: drawn as a gap,
/// never as zero and never bridged.
#[derive(Clone, Debug)]
pub struct Series {
    pub label: String,
    pub points: Vec<Option<f64>>,
    pub tone: Tone,
}

/// Something that happened at a point on a chart, such as a deploy.
#[derive(Clone, Debug)]
pub struct Mark {
    /// Index into the points.
    pub at: usize,
    pub label: String,
    pub tone: Tone,
}

#[derive(Clone, Debug)]
pub struct Chart {
    pub title: String,
    pub unit: String,
    pub series: Vec<Series>,
    /// Drawn as a line across, such as a memory limit.
    pub limit: Option<f64>,
    pub marks: Vec<Mark>,
    /// Times along the bottom, first to last.
    pub times: Vec<String>,
    /// The time of each point, for the readout under the pointer.
    pub point_times: Vec<String>,
}

/// Several shares side by side, such as one bar per core.
#[derive(Clone, Debug)]
pub struct Bars {
    pub label: String,
    pub bars: Vec<Meter>,
}

/// A row of small cells over time, such as up / slow / down per hour.
#[derive(Clone, Debug)]
pub struct Strip {
    pub label: Text,
    pub cells: Vec<Tone>,
    pub note: String,
}

#[derive(Clone, Debug)]
pub struct Card {
    pub title: String,
    pub aside: Option<Text>,
    pub actions: Vec<Button>,
    /// `Bad` marks a danger zone.
    pub tone: Tone,
    pub body: Vec<Block>,
}

impl Card {
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            aside: None,
            actions: Vec::new(),
            tone: Tone::Plain,
            body: Vec::new(),
        }
    }

    pub fn aside(mut self, aside: impl Into<Text>) -> Self {
        self.aside = Some(aside.into());
        self
    }

    pub fn action(mut self, button: Button) -> Self {
        self.actions.push(button);
        self
    }

    pub fn tone(mut self, tone: Tone) -> Self {
        self.tone = tone;
        self
    }

    pub fn with(mut self, block: impl Into<Block>) -> Self {
        self.body.push(block.into());
        self
    }

    pub fn with_all(mut self, blocks: impl IntoIterator<Item = Block>) -> Self {
        self.body.extend(blocks);
        self
    }
}

/// Everything a page can hold.
#[derive(Clone, Debug)]
pub enum Block {
    Tiles(Vec<Tile>),
    Card(Card),
    /// A wide column and a narrow one; they stack on a small screen.
    Columns {
        wide: Vec<Block>,
        side: Vec<Block>,
    },
    /// Equal boxes that wrap.
    Grid(Vec<Block>),
    Table(Table),
    Facts(Vec<Fact>),
    Note(Notice),
    Para(Text),
    Buttons(Vec<Button>),
    Form(Form),
    /// A field on its own, where a button elsewhere acts on it: the name
    /// to type before deleting, a slider that changes what is shown.
    Field(Field),
    Choice(Choice),
    Switch(Switch),
    Meter(Meter),
    Bars(Bars),
    Strips(Vec<Strip>),
    Chart(Chart),
    Steps(Vec<Step>),
    /// A command or a piece of configuration, to read or copy.
    Code(String),
    Log(Vec<LogLine>),
    Empty(Empty),
}

impl From<Card> for Block {
    fn from(value: Card) -> Self {
        Block::Card(value)
    }
}
impl From<Table> for Block {
    fn from(value: Table) -> Self {
        Block::Table(value)
    }
}
impl From<Notice> for Block {
    fn from(value: Notice) -> Self {
        Block::Note(value)
    }
}
impl From<Text> for Block {
    fn from(value: Text) -> Self {
        Block::Para(value)
    }
}
impl From<Form> for Block {
    fn from(value: Form) -> Self {
        Block::Form(value)
    }
}
impl From<Field> for Block {
    fn from(value: Field) -> Self {
        Block::Field(value)
    }
}
impl From<Choice> for Block {
    fn from(value: Choice) -> Self {
        Block::Choice(value)
    }
}
impl From<Switch> for Block {
    fn from(value: Switch) -> Self {
        Block::Switch(value)
    }
}
impl From<Chart> for Block {
    fn from(value: Chart) -> Self {
        Block::Chart(value)
    }
}
impl From<Empty> for Block {
    fn from(value: Empty) -> Self {
        Block::Empty(value)
    }
}
impl From<Vec<Fact>> for Block {
    fn from(value: Vec<Fact>) -> Self {
        Block::Facts(value)
    }
}
impl From<Vec<Button>> for Block {
    fn from(value: Vec<Button>) -> Self {
        Block::Buttons(value)
    }
}
impl From<Vec<Step>> for Block {
    fn from(value: Vec<Step>) -> Self {
        Block::Steps(value)
    }
}

/// Builds a list of facts: `facts([("Image", text("…")), …])`.
pub fn facts<L: Into<String>, V: Into<Text>>(items: impl IntoIterator<Item = (L, V)>) -> Block {
    Block::Facts(
        items
            .into_iter()
            .map(|(label, value)| Fact {
                label: label.into(),
                value: value.into(),
            })
            .collect(),
    )
}

// ---- the page and what surrounds it ----

/// One entry of a page's second-level navigation.
#[derive(Clone, Debug)]
pub struct Tab {
    pub label: String,
    pub to: Route,
    pub on: bool,
}

/// A question that must be answered before anything else: "Delete it?".
/// Anything that destroys data is asked this way first.
#[derive(Clone, Debug)]
pub struct Dialog {
    pub title: String,
    pub body: Vec<Block>,
    pub confirm: Button,
    pub cancel: Button,
}

#[derive(Clone, Debug)]
pub struct Page {
    pub title: String,
    /// The way here: `Apps / booking-api`.
    pub crumbs: Vec<(String, Route)>,
    pub status: Option<Chip>,
    pub summary: Option<Text>,
    pub actions: Vec<Button>,
    pub tabs: Vec<Tab>,
    pub notices: Vec<Notice>,
    pub body: Vec<Block>,
    pub dialog: Option<Dialog>,
    /// The address named something that is not there. Tests use this to
    /// check that no link on any screen leads to such a page.
    pub missing: bool,
}

impl Page {
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            missing: false,
            title: title.into(),
            crumbs: Vec::new(),
            status: None,
            summary: None,
            actions: Vec::new(),
            tabs: Vec::new(),
            notices: Vec::new(),
            body: Vec::new(),
            dialog: None,
        }
    }

    pub fn crumb(mut self, label: impl Into<String>, to: Route) -> Self {
        self.crumbs.push((label.into(), to));
        self
    }

    pub fn status(mut self, chip: Chip) -> Self {
        self.status = Some(chip);
        self
    }

    pub fn summary(mut self, summary: impl Into<Text>) -> Self {
        self.summary = Some(summary.into());
        self
    }

    pub fn action(mut self, button: Button) -> Self {
        self.actions.push(button);
        self
    }

    pub fn tabs(mut self, tabs: Vec<Tab>) -> Self {
        self.tabs = tabs;
        self
    }

    pub fn notice(mut self, notice: Notice) -> Self {
        self.notices.push(notice);
        self
    }

    pub fn with(mut self, block: impl Into<Block>) -> Self {
        self.body.push(block.into());
        self
    }

    pub fn with_all(mut self, blocks: impl IntoIterator<Item = Block>) -> Self {
        self.body.extend(blocks);
        self
    }

    pub fn dialog(mut self, dialog: Option<Dialog>) -> Self {
        self.dialog = dialog;
        self
    }

    /// Marks the page as standing in for something that is not there.
    pub fn missing(mut self) -> Self {
        self.missing = true;
        self
    }
}

#[derive(Clone, Debug)]
pub struct MenuItem {
    pub label: String,
    pub to: Route,
    pub on: bool,
    /// A count beside the label, such as open alerts.
    pub badge: Option<Chip>,
}

/// A short message that shows for a moment after something happened.
#[derive(Clone, Debug)]
pub struct Toast {
    pub id: u64,
    pub tone: Tone,
    pub text: String,
    pub dismiss: Button,
}

/// One hit in the search box.
#[derive(Clone, Debug)]
pub struct SearchHit {
    pub group: String,
    pub label: Text,
    pub note: String,
    pub button: Button,
}

/// The search box that opens over any screen.
#[derive(Clone, Debug)]
pub struct Palette {
    pub field: Field,
    pub hits: Vec<SearchHit>,
    pub empty: Option<Empty>,
    pub close: Button,
}

/// Everything in the window: the page and what surrounds it.
#[derive(Clone, Debug)]
pub struct Frame {
    /// False on the sign-in page, which has no menu.
    pub chrome: bool,
    pub menu: Vec<MenuItem>,
    pub cluster: String,
    pub zone: String,
    pub initials: String,
    pub search: Button,
    pub account: Route,
    /// Above every page: connection lost, a node not reporting.
    pub banners: Vec<Notice>,
    pub page: Page,
    pub palette: Option<Palette>,
    pub toasts: Vec<Toast>,
}

// ---- walking a frame ----

/// A thing in a frame that a test or a renderer may want to look at.
pub enum Part<'a> {
    Button(&'a Button),
    Field(&'a Field),
    Text(&'a Text),
    Label(&'a str),
    Table(&'a Table),
    Link(&'a Route),
    Empty(&'a Empty),
    Dialog(&'a Dialog),
}

impl Frame {
    /// Calls `see` for every part a person could read or use, in order.
    pub fn walk<'a>(&'a self, see: &mut dyn FnMut(Part<'a>)) {
        if self.chrome {
            for item in &self.menu {
                see(Part::Label(&item.label));
                see(Part::Link(&item.to));
            }
            see(Part::Button(&self.search));
            see(Part::Link(&self.account));
        }
        for banner in &self.banners {
            walk_notice(banner, see);
        }
        if let Some(palette) = &self.palette {
            see(Part::Field(&palette.field));
            see(Part::Button(&palette.close));
            for hit in &palette.hits {
                see(Part::Text(&hit.label));
                see(Part::Button(&hit.button));
            }
            if let Some(empty) = &palette.empty {
                walk_empty(empty, see);
            }
        }
        for toast in &self.toasts {
            see(Part::Label(&toast.text));
            see(Part::Button(&toast.dismiss));
        }
        self.page.walk(see);
    }

    /// Every button in the frame, for changing them in one pass.
    pub fn buttons_mut(&mut self, edit: &mut dyn FnMut(&mut Button)) {
        for banner in &mut self.banners {
            banner.actions.iter_mut().for_each(&mut *edit);
        }
        if let Some(palette) = &mut self.palette {
            for hit in &mut palette.hits {
                edit(&mut hit.button);
            }
        }
        let page = &mut self.page;
        page.actions.iter_mut().for_each(&mut *edit);
        for notice in &mut page.notices {
            notice.actions.iter_mut().for_each(&mut *edit);
        }
        blocks_buttons_mut(&mut page.body, edit);
        if let Some(dialog) = &mut page.dialog {
            blocks_buttons_mut(&mut dialog.body, edit);
            edit(&mut dialog.confirm);
            edit(&mut dialog.cancel);
        }
    }
}

impl Page {
    pub fn walk<'a>(&'a self, see: &mut dyn FnMut(Part<'a>)) {
        see(Part::Label(&self.title));
        for (label, to) in &self.crumbs {
            see(Part::Label(label));
            see(Part::Link(to));
        }
        if let Some(chip) = &self.status {
            see(Part::Label(&chip.label));
        }
        if let Some(summary) = &self.summary {
            walk_text(summary, see);
        }
        for button in &self.actions {
            see(Part::Button(button));
        }
        for tab in &self.tabs {
            see(Part::Label(&tab.label));
            see(Part::Link(&tab.to));
        }
        for notice in &self.notices {
            walk_notice(notice, see);
        }
        walk_blocks(&self.body, see);
        if let Some(dialog) = &self.dialog {
            see(Part::Dialog(dialog));
            see(Part::Label(&dialog.title));
            walk_blocks(&dialog.body, see);
            see(Part::Button(&dialog.confirm));
            see(Part::Button(&dialog.cancel));
        }
    }
}

fn walk_text<'a>(text: &'a Text, see: &mut dyn FnMut(Part<'a>)) {
    see(Part::Text(text));
    for span in &text.0 {
        if let Some(to) = &span.to {
            see(Part::Link(to));
        }
    }
}

fn walk_notice<'a>(notice: &'a Notice, see: &mut dyn FnMut(Part<'a>)) {
    walk_text(&notice.text, see);
    for button in &notice.actions {
        see(Part::Button(button));
    }
}

fn walk_empty<'a>(empty: &'a Empty, see: &mut dyn FnMut(Part<'a>)) {
    see(Part::Empty(empty));
    see(Part::Label(&empty.title));
    walk_text(&empty.text, see);
    if let Some(button) = &empty.action {
        see(Part::Button(button));
    }
}

fn walk_cell<'a>(cell: &'a Cell, see: &mut dyn FnMut(Part<'a>)) {
    match cell {
        Cell::Text(text) => walk_text(text, see),
        Cell::Lines(lines) => lines.iter().for_each(|line| walk_text(line, see)),
        Cell::Chip(chip) => see(Part::Label(&chip.label)),
        Cell::Meter(meter) => see(Part::Label(&meter.label)),
        Cell::Spark(_) => {}
        Cell::Stepper(stepper) => {
            see(Part::Button(&stepper.less));
            see(Part::Label(&stepper.value));
            see(Part::Button(&stepper.more));
        }
        Cell::Buttons(buttons) => buttons.iter().for_each(|button| see(Part::Button(button))),
    }
}

pub fn walk_blocks<'a>(blocks: &'a [Block], see: &mut dyn FnMut(Part<'a>)) {
    for block in blocks {
        match block {
            Block::Tiles(tiles) => {
                for tile in tiles {
                    see(Part::Label(&tile.label));
                    see(Part::Label(&tile.value));
                    if let Some(note) = &tile.note {
                        walk_text(note, see);
                    }
                    if let Some(to) = &tile.to {
                        see(Part::Link(to));
                    }
                }
            }
            Block::Card(card) => {
                see(Part::Label(&card.title));
                if let Some(aside) = &card.aside {
                    walk_text(aside, see);
                }
                card.actions
                    .iter()
                    .for_each(|button| see(Part::Button(button)));
                walk_blocks(&card.body, see);
            }
            Block::Columns { wide, side } => {
                walk_blocks(wide, see);
                walk_blocks(side, see);
            }
            Block::Grid(blocks) => walk_blocks(blocks, see),
            Block::Table(table) => {
                see(Part::Table(table));
                table
                    .columns
                    .iter()
                    .for_each(|column| see(Part::Label(&column.label)));
                for row in &table.rows {
                    row.cells.iter().for_each(|cell| walk_cell(cell, see));
                    walk_blocks(&row.detail, see);
                }
                if table.rows.is_empty()
                    && let Some(empty) = &table.empty
                {
                    walk_empty(empty, see);
                }
                if let Some(foot) = &table.foot {
                    walk_notice(foot, see);
                }
            }
            Block::Facts(facts) => {
                for fact in facts {
                    see(Part::Label(&fact.label));
                    walk_text(&fact.value, see);
                }
            }
            Block::Note(notice) => walk_notice(notice, see),
            Block::Para(text) => walk_text(text, see),
            Block::Buttons(buttons) => buttons.iter().for_each(|button| see(Part::Button(button))),
            Block::Form(form) => {
                form.fields.iter().for_each(|field| see(Part::Field(field)));
                see(Part::Button(&form.submit));
                if let Some(cancel) = &form.cancel {
                    see(Part::Button(cancel));
                }
                if let Some(note) = &form.note {
                    walk_text(note, see);
                }
            }
            Block::Field(field) => see(Part::Field(field)),
            Block::Choice(choice) => {
                see(Part::Label(&choice.label));
                choice
                    .options
                    .iter()
                    .for_each(|option| see(Part::Button(&option.button)));
            }
            Block::Switch(switch) => {
                see(Part::Button(&switch.button));
                if let Some(note) = &switch.note {
                    walk_text(note, see);
                }
            }
            Block::Meter(meter) => see(Part::Label(&meter.label)),
            Block::Bars(bars) => see(Part::Label(&bars.label)),
            Block::Strips(strips) => {
                for strip in strips {
                    walk_text(&strip.label, see);
                    see(Part::Label(&strip.note));
                }
            }
            Block::Chart(chart) => see(Part::Label(&chart.title)),
            Block::Steps(steps) => {
                for step in steps {
                    see(Part::Label(&step.title));
                    if let Some(detail) = &step.detail {
                        walk_text(detail, see);
                    }
                }
            }
            Block::Code(code) => see(Part::Label(code)),
            Block::Log(lines) => lines.iter().for_each(|line| see(Part::Label(&line.text))),
            Block::Empty(empty) => walk_empty(empty, see),
        }
    }
}

fn blocks_buttons_mut(blocks: &mut [Block], edit: &mut dyn FnMut(&mut Button)) {
    for block in blocks {
        match block {
            Block::Card(card) => {
                card.actions.iter_mut().for_each(&mut *edit);
                blocks_buttons_mut(&mut card.body, edit);
            }
            Block::Columns { wide, side } => {
                blocks_buttons_mut(wide, edit);
                blocks_buttons_mut(side, edit);
            }
            Block::Grid(blocks) => blocks_buttons_mut(blocks, edit),
            Block::Table(table) => {
                for row in &mut table.rows {
                    for cell in &mut row.cells {
                        match cell {
                            Cell::Stepper(stepper) => {
                                edit(&mut stepper.less);
                                edit(&mut stepper.more);
                            }
                            Cell::Buttons(buttons) => buttons.iter_mut().for_each(&mut *edit),
                            _ => {}
                        }
                    }
                    blocks_buttons_mut(&mut row.detail, edit);
                }
                if let Some(empty) = &mut table.empty {
                    empty.action.iter_mut().for_each(&mut *edit);
                }
                if let Some(foot) = &mut table.foot {
                    foot.actions.iter_mut().for_each(&mut *edit);
                }
            }
            Block::Note(notice) => notice.actions.iter_mut().for_each(&mut *edit),
            Block::Buttons(buttons) => buttons.iter_mut().for_each(&mut *edit),
            Block::Form(form) => {
                edit(&mut form.submit);
                form.cancel.iter_mut().for_each(&mut *edit);
            }
            Block::Choice(choice) => choice
                .options
                .iter_mut()
                .for_each(|option| edit(&mut option.button)),
            Block::Switch(switch) => edit(&mut switch.button),
            Block::Empty(empty) => empty.action.iter_mut().for_each(&mut *edit),
            Block::Tiles(_)
            | Block::Field(_)
            | Block::Facts(_)
            | Block::Para(_)
            | Block::Meter(_)
            | Block::Bars(_)
            | Block::Strips(_)
            | Block::Chart(_)
            | Block::Steps(_)
            | Block::Code(_)
            | Block::Log(_) => {}
        }
    }
}

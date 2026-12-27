//! The loop that keeps the UI and what is behind it talking.
//!
//! Nothing here knows about a browser or about Dioxus: an action goes in,
//! the commands it produces are handed to the backend, time passes, and
//! what the backend says comes back. The same loop runs in the tests of
//! `ui/demo` as `Harness`.

use havn_ui_core::data::{Backend, Command, Event, Snapshot};
use havn_ui_core::{Action, Route, Ui, shell};
use havn_ui_demo::{Scenario, World};
use havn_ui_http::HttpBackend;

/// What stands behind the UI: a Havn server, or the simulated cluster.
pub enum Behind {
    Server(HttpBackend),
    /// Boxed: a whole simulated installation is large.
    Demo(Box<World>),
}

impl Behind {
    /// The simulated cluster, when that is what runs.
    pub fn world(&self) -> Option<&World> {
        match self {
            Behind::Demo(world) => Some(world.as_ref()),
            Behind::Server(_) => None,
        }
    }
}

impl Backend for Behind {
    fn submit(&mut self, id: u64, command: Command) {
        match self {
            Behind::Server(server) => server.submit(id, command),
            Behind::Demo(world) => world.submit(id, command),
        }
    }

    fn advance(&mut self, millis: u64) -> Vec<Event> {
        match self {
            Behind::Server(server) => server.advance(millis),
            Behind::Demo(world) => world.advance(millis),
        }
    }
}

/// How fast the simulated cluster's clock runs against the real one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Speed {
    /// Time stands still. Requests are not answered until it runs again.
    Paused,
    #[default]
    Real,
    Fast,
    Faster,
}

impl Speed {
    pub const ALL: [Speed; 4] = [Self::Paused, Self::Real, Self::Fast, Self::Faster];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Paused => "Paused",
            Self::Real => "1×",
            Self::Fast => "10×",
            Self::Faster => "60×",
        }
    }

    const fn factor(self) -> u64 {
        match self {
            Self::Paused => 0,
            Self::Real => 1,
            Self::Fast => 10,
            Self::Faster => 60,
        }
    }
}

/// The UI, what is behind it, and the clock between them.
pub struct Runtime {
    pub ui: Ui,
    pub behind: Behind,
    /// How fast the simulated cluster's clock runs. A server keeps real
    /// time whatever this says.
    pub speed: Speed,
}

impl Runtime {
    /// The most real time one step may stand for. A tab that slept for an
    /// hour wakes up a moment later, not an hour of simulation later.
    const MOST_REAL_MS: u64 = 2_000;

    /// The UI at `route` on the simulated cluster `world`.
    pub fn demo(world: World, route: Route) -> Self {
        Self {
            ui: Ui::new(world.data.now(), route),
            behind: Behind::Demo(Box::new(world)),
            speed: Speed::default(),
        }
    }

    /// The UI at `route` on a Havn server. It starts from `blank` and shows
    /// the server's state once the first answer arrives.
    pub fn server(server: HttpBackend, blank: Snapshot, route: Route) -> Self {
        Self {
            ui: Ui::new(blank, route),
            behind: Behind::Server(server),
            speed: Speed::Real,
        }
    }

    /// The simulated cluster, when that is what runs.
    pub fn world(&self) -> Option<&World> {
        self.behind.world()
    }

    /// Something a person did.
    pub fn act(&mut self, action: Action) {
        for outgoing in self.ui.dispatch(action) {
            self.behind.submit(outgoing.id, outgoing.command);
        }
    }

    /// Whether letting time pass now can bring the UI anything: always while
    /// the simulated cluster's clock runs, only what has arrived from a
    /// server.
    pub fn has_news(&self) -> bool {
        match &self.behind {
            Behind::Demo(_) => self.speed != Speed::Paused,
            Behind::Server(server) => server.has_news(),
        }
    }

    /// `real_millis` of real time went by.
    pub fn pass(&mut self, real_millis: u64) {
        let millis = match self.behind {
            Behind::Demo(_) => real_millis.min(Self::MOST_REAL_MS) * self.speed.factor(),
            Behind::Server(_) => real_millis,
        };
        if millis > 0 {
            self.deliver(millis);
        }
    }

    fn deliver(&mut self, millis: u64) {
        for event in self.behind.advance(millis) {
            for outgoing in self.ui.apply(event) {
                self.behind.submit(outgoing.id, outgoing.command);
            }
        }
    }

    /// Makes something happen in the simulated cluster, from the demo
    /// panel. On a server there is no such thing, and nothing happens.
    pub fn happen(&mut self, scenario: Scenario) {
        if let Behind::Demo(world) = &mut self.behind {
            world.apply(scenario);
            // Tell the UI at once, also while time is paused.
            self.deliver(0);
        }
    }

    /// Throws the simulated cluster away and begins again with `world`.
    /// The person stays on the page they are on.
    pub fn start_over(&mut self, world: World) {
        let mut ui = Ui::new(world.data.now(), self.ui.route.clone());
        ui.browser_offset = self.ui.browser_offset;
        self.ui = ui;
        self.behind = Behind::Demo(Box::new(world));
    }

    /// The Escape key: closes search, or answers an open question with its
    /// cancel button.
    pub fn escape(&mut self) {
        if self.ui.shell.search.is_some() {
            self.act(shell::Msg::CloseSearch.into());
            return;
        }
        let cancel = self.ui.frame().page.dialog.map(|dialog| dialog.cancel);
        if let Some(cancel) = cancel
            && cancel.is_enabled()
        {
            self.act(cancel.action);
        }
    }
}

#[cfg(test)]
mod tests {
    use havn_ui_core::screens::app::{Asking, Msg};

    use super::*;

    fn at(route: Route) -> Runtime {
        Runtime::demo(World::seeded(), route)
    }

    #[test]
    fn an_action_is_sent_and_answered_as_time_passes() {
        let mut runtime = at(Route::app("shop"));
        runtime.act(
            Msg::Scale {
                app: "shop".into(),
                process: "web".into(),
                replicas: 4,
            }
            .into(),
        );
        assert_eq!(runtime.ui.pending.len(), 1);
        runtime.pass(1_000);
        assert!(runtime.ui.pending.is_empty());
        let replicas = runtime
            .ui
            .data
            .app("shop")
            .map(|app| app.processes[0].replicas);
        assert_eq!(replicas, Some(4));
    }

    #[test]
    fn paused_time_answers_nothing_and_fast_time_runs_ahead() {
        let mut runtime = at(Route::Fleet);
        let start = runtime.world().unwrap().now();
        runtime.speed = Speed::Paused;
        assert!(!runtime.has_news());
        runtime.pass(1_000);
        assert_eq!(runtime.world().unwrap().now(), start);

        runtime.speed = Speed::Faster;
        assert!(runtime.has_news());
        runtime.pass(1_000);
        assert_eq!(
            runtime.world().unwrap().now().as_millis() - start.as_millis(),
            60_000
        );
        assert_eq!(
            runtime.ui.data.now,
            runtime.world().unwrap().now(),
            "the UI heard about it"
        );
    }

    #[test]
    fn a_long_sleep_does_not_become_a_long_catch_up() {
        let mut runtime = at(Route::Fleet);
        let start = runtime.world().unwrap().now();
        runtime.pass(3_600_000);
        assert_eq!(
            runtime.world().unwrap().now().as_millis() - start.as_millis(),
            2_000
        );
    }

    #[test]
    fn a_scenario_reaches_the_ui_even_while_paused() {
        let mut runtime = at(Route::Fleet);
        runtime.speed = Speed::Paused;
        runtime.happen(Scenario::ConnectionLost);
        assert!(!runtime.ui.can_send());
    }

    #[test]
    fn escape_closes_search_first_and_then_cancels_the_question() {
        let mut runtime = at(Route::app("shop"));
        runtime.act(
            Msg::Ask {
                app: "shop".into(),
                what: Asking::Stop,
            }
            .into(),
        );
        runtime.act(shell::Msg::OpenSearch.into());
        runtime.escape();
        assert!(runtime.ui.shell.search.is_none());
        assert!(
            runtime.ui.frame().page.dialog.is_some(),
            "the question is still open"
        );
        runtime.escape();
        assert!(runtime.ui.frame().page.dialog.is_none());
        runtime.escape();
    }

    #[test]
    fn starting_over_keeps_the_page_and_the_browser_time_zone() {
        let mut runtime = at(Route::Apps);
        runtime.ui.browser_offset = 120;
        runtime.start_over(World::first_run());
        assert_eq!(runtime.ui.route, Route::Apps);
        assert_eq!(runtime.ui.browser_offset, 120);
        assert!(runtime.ui.data.apps.is_empty());
    }
}

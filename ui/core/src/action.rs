//! Everything a person can do in the UI.

use crate::route::Route;
use crate::{screens, shell};

/// One thing a person did: a click, a keystroke in a field, a link.
///
/// Controls in a [`crate::kit::Page`] carry the action they stand for, so
/// the rendering crate never decides what a click means: it hands the
/// action to [`crate::Ui::dispatch`].
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// Open another place.
    Go(Route),
    /// Something around the page: search, a toast, signing in again.
    Shell(shell::Msg),
    /// Something on a screen. Each screen defines its own messages.
    Screen(screens::Msg),
}

impl From<Route> for Action {
    fn from(route: Route) -> Self {
        Action::Go(route)
    }
}

impl From<shell::Msg> for Action {
    fn from(msg: shell::Msg) -> Self {
        Action::Shell(msg)
    }
}

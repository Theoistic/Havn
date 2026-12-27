//! The questions asked before something that cannot be taken back.

use super::restore::replaced;
use super::{Asking, Msg, State};
use crate::data::databases::KEEP_DAYS;
use crate::data::volumes::Backups;
use crate::kit::{Button, Dialog, Field, facts, text};
use crate::ui::View;

/// The question that is open about `held`, if there is one.
pub(super) fn dialog(state: &State, held: &Backups, v: &View) -> Option<Dialog> {
    let (asked, what) = state.asking.as_ref()?;
    if asked != held.name() {
        return None;
    }
    match what {
        Asking::StopNightly => Some(stop_nightly(asked)),
        Asking::RestoreOver => {
            let draft = state.restore.as_ref()?;
            let over = draft.over.as_str();
            Some(Dialog {
                title: format!("Replace what is on {over}?"),
                body: vec![
                    text(format!("It gets backup {} of {asked}.", draft.backup)).into(),
                    replaced(over, v),
                    Field::new(
                        format!("Type {over} to confirm"),
                        state.typed.clone(),
                        |typed| Msg::Typed(typed).into(),
                    )
                    .placeholder(over)
                    .into(),
                ],
                confirm: Button::send("Replace what is on it", Msg::Yes)
                    .danger()
                    .unless(
                        state.typed.trim() != over,
                        format!("Type {over} to confirm."),
                    ),
                cancel: Button::new("Cancel", Msg::No),
            })
        }
    }
}

fn stop_nightly(volume: &str) -> Dialog {
    Dialog {
        title: format!("Stop the nightly backups of {volume}?"),
        body: vec![facts([
            (
                "From tonight",
                text("No backup is taken unless someone asks for one."),
            ),
            (
                "Kept",
                text(format!(
                    "The backups there are, until they are {KEEP_DAYS} days old. The newest one stays however old it gets."
                )),
            ),
        ])],
        confirm: Button::send("Stop nightly backups", Msg::Yes).danger(),
        cancel: Button::new("Cancel", Msg::No),
    }
}

//! Backups of apps' volumes.

use havn_ui_contract::data::volumes::Cmd;

use super::super::answer::Reply;
use super::super::args::{Kind, Param};
use super::{Call, Effect, Run, Tool};

const VOLUME: Param = Param::needed(
    "volume",
    Kind::Text,
    "The volume's name, as get_app gives it.",
);

pub(super) const BACK_UP: Tool = Tool {
    name: "back_up_volume",
    title: "Take a backup of a volume",
    says: "Takes a backup of all that is on a volume of an app now, beside the nightly ones. The app goes on, unless the volume is set to have it stopped while it is copied. get_app shows when it is done.",
    params: &[VOLUME],
    effect: Effect::Changes,
    run: Run::AtOnce(back_up),
};

fn back_up(call: &Call<'_>) -> Reply {
    let volume = call.args.text(VOLUME.name).to_owned();
    call.order(Cmd::BackUp { volume }, "The backup is being taken.")
}

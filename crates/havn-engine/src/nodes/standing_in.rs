//! Whether a container that was started in the place of another does its work,
//! so that the other can go.

use havn_types::Timestamp;
use havn_ui_contract::data::cluster::{Container, ContainerState};

use crate::deploys::{HEALTH_TIMEOUT_SECS, HEALTHY_FOR_SECS, START_TIMEOUT_SECS, trouble_with};
use crate::world::World;

/// How long one gets to come up: as long as in a deploy.
const PATIENCE_SECS: i64 = START_TIMEOUT_SECS + HEALTH_TIMEOUT_SECS;

/// How a container that was started in the place of another does.
pub(super) enum StandIn {
    /// It has stayed up.
    Serves,
    /// It is not up yet, or its server went quiet a moment ago.
    Waits,
    /// Nothing is known of it any more.
    Lost,
    /// It does not work, for this reason, which ends a sentence.
    Failed(String),
}

/// How `new` does, which was asked for at `since`.
pub(super) fn judge(world: &World, new: &Container, since: Timestamp) -> StandIn {
    let failed = |why: &str| {
        StandIn::Failed(format!(
            "its replacement on {} did not work: {why}",
            new.node
        ))
    };
    if let Some(trouble) = trouble_with(world, new) {
        return failed(trouble.trim_end_matches('.'));
    }
    // Nobody could see it before its server was there.
    let back = world.nodes.about(&new.node).back;
    let seen_for = world.since(back.map_or(since, |back| since.max(back)));
    match new.state {
        ContainerState::Running if serves(world, new) => StandIn::Serves,
        ContainerState::Unknown if world.data.is_out_of_sight(&new.node) => StandIn::Lost,
        ContainerState::Unknown => StandIn::Waits,
        _ if seen_for >= PATIENCE_SECS => failed(&format!(
            "it was not up within {} minutes",
            PATIENCE_SECS / 60
        )),
        _ => StandIn::Waits,
    }
}

/// Whether `container` has stayed up.
pub(super) fn serves(world: &World, container: &Container) -> bool {
    container.state == ContainerState::Running && world.since(container.since) >= HEALTHY_FOR_SECS
}

//! What a server that is back still runs although Havn gave it up while the
//! server was silent. Whether what was started in its place works shows only
//! with time, so a container that is of use serves again beside that, and goes
//! once its process has all its replicas without it.

use super::{Data, MOVE_AT_ONCE};
use crate::data::Snapshot;
use crate::data::apps::Process;
use crate::data::cluster::{Container, ContainerState};
use crate::data::deploys::DeployState;

/// What becomes of a container that was given up and is there still.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Back {
    /// Nothing wants it any more.
    Unwanted,
    /// It is a replica again like any other: its process has too few.
    ToStay,
    /// It serves until the others do without it.
    ForNow,
}

impl Data {
    /// Whether `container` is back, and only stays until the others of its
    /// process do without it.
    pub fn is_back_for_now(&self, container: &str) -> bool {
        self.returned.iter().any(|id| id == container)
    }

    /// `container` is a replica like any other from now on.
    pub fn stays(&mut self, container: &str) {
        self.returned.retain(|id| id != container);
    }
}

impl Snapshot {
    /// Puts `container`, which was given up and still runs, back on the list
    /// if it is of use.
    pub fn take_back(&mut self, container: Container) -> Back {
        let Some(process) = self.wants(&container) else {
            return Back::Unwanted;
        };
        let wanted = process.replicas as usize;
        let back = if self.counted_beside(&container).count() < wanted {
            Back::ToStay
        } else {
            self.nodes.returned.push(container.id.clone());
            Back::ForNow
        };
        self.cluster.containers.push(container);
        back
    }

    /// The process `container` is of, while containers of its release are to
    /// run.
    fn wants(&self, container: &Container) -> Option<&Process> {
        let app = self.app(&container.app)?;
        let is_live = !app.stopped && app.live == Some(container.release);
        app.process(&container.process).filter(|_| is_live)
    }

    /// The containers that count as replicas of the process of `container`,
    /// beside it.
    pub fn counted_beside<'a>(
        &'a self,
        container: &'a Container,
    ) -> impl Iterator<Item = &'a Container> {
        let all = self.cluster.of_process(&container.app, &container.process);
        all.filter(|other| {
            other.id != container.id
                && other.release == container.release
                && other.state != ContainerState::Stopping
                && !self.nodes.is_moving(&other.id)
        })
    }

    /// Those that are back for now and can still be decided on, each with how
    /// many replicas its process is to have. While a deploy of its app runs,
    /// that decides.
    pub fn back_for_now(&self) -> impl Iterator<Item = (&Container, usize)> {
        let back = self.nodes.returned.iter();
        let there = back.filter_map(|id| self.container(id));
        there.filter_map(|container| {
            let deploy = self.active_deploy(&container.app);
            let is_free = deploy.is_none_or(|deploy| deploy.state == DeployState::Queued)
                && container.state != ContainerState::Stopping;
            let process = self.wants(container).filter(|_| is_free)?;
            Some((container, process.replicas as usize))
        })
    }

    /// Whether `container`, which is back for now, is needed after all: its
    /// process is to have `wanted` replicas, one is missing, and no server has
    /// room for that.
    pub fn has_no_place_elsewhere(&self, container: &Container, wanted: usize) -> bool {
        let mut unplaced = self.cluster.unplaced.iter();
        unplaced.any(|one| one.app == container.app && one.process == container.process)
            && self.counted_beside(container).count() < wanted
    }

    /// Which of those that are back for now go now: as many others as are
    /// wanted `serve`. A few at a time.
    pub fn next_to_go(&self, serves: impl Fn(&Container) -> bool) -> Vec<String> {
        let back = self.nodes.returned.iter();
        let going = back
            .filter_map(|id| self.container(id))
            .filter(|container| container.state == ContainerState::Stopping)
            .count();
        let ready = self.back_for_now().filter(|(container, wanted)| {
            let others = self.counted_beside(container);
            others.filter(|other| serves(other)).count() >= *wanted
        });
        ready
            .map(|(container, _)| container.id.clone())
            .take(MOVE_AT_ONCE.saturating_sub(going))
            .collect()
    }

    /// Forgets which containers were back for now once they are gone, or go
    /// or stay for another reason, such as a deploy.
    pub fn keep_returned(&mut self) {
        let mut returned = std::mem::take(&mut self.nodes.returned);
        returned.retain(|id| {
            let container = self.container(id);
            container.is_some_and(|container| {
                container.state == ContainerState::Stopping || self.wants(container).is_some()
            })
        });
        self.nodes.returned = returned;
    }
}

//! Making things go wrong on request.
//!
//! The demo panel in the browser offers these as buttons; tests apply them
//! to check that every screen copes.

use havn_types::ByteSize;
use havn_ui_core::data::Event;
use havn_ui_core::data::apps::{App, Process, Release, ReleaseState};
use havn_ui_core::data::audit::Via;
use havn_ui_core::data::cluster::{ContainerState, NodeState};
use havn_ui_core::data::deploys::DeployState;

use crate::{Plan, World, deploys};

#[derive(Clone, Debug, PartialEq)]
pub enum Scenario {
    /// The server's agent goes silent. Its containers become unknown.
    NodeStopsReporting(String),
    NodeReturns(String),
    /// The browser loses the server. The cluster itself is fine.
    ConnectionLost,
    ConnectionBack,
    SessionEnds,
    /// How the next deploy that is started will go.
    NextDeploy(Plan),
    /// Marin J. pushes new code to the app.
    ColleaguePushes(String),
    /// Jógvan H. approves the deploy that waits.
    ColleagueApproves,
    /// Marin J. deletes the app while you may be looking at it.
    ColleagueDeletes(String),
    /// Every container of the app runs flat out.
    LoadSpike(String),
    LoadSpikeEnds,
    /// Twelve hundred small containers, to see long lists.
    ManyContainers,
    /// One of the switches an area module brings, by its label.
    Named(&'static str),
}

/// The switches the area modules bring.
fn brought() -> crate::Switches {
    let mut all = Vec::new();
    all.extend(crate::config::scenarios());
    all.extend(crate::work::scenarios());
    all.extend(crate::nodes::scenarios());
    all.extend(crate::databases::scenarios());
    all.extend(crate::volumes::scenarios());
    all.extend(crate::storage::scenarios());
    all.extend(crate::admin::scenarios());
    all.extend(crate::system::scenarios());
    all.extend(crate::analytics::scenarios());
    all.extend(crate::alerts::scenarios());
    all.extend(crate::advice::scenarios());
    all
}

impl Scenario {
    /// What the demo panel offers, with a label for each.
    pub fn menu() -> Vec<(&'static str, Scenario)> {
        let mut menu = vec![
            (
                "tor-2 stops reporting",
                Scenario::NodeStopsReporting("tor-2".to_owned()),
            ),
            (
                "tor-2 reports again",
                Scenario::NodeReturns("tor-2".to_owned()),
            ),
            ("Lose the connection", Scenario::ConnectionLost),
            ("Connection back", Scenario::ConnectionBack),
            ("End the session", Scenario::SessionEnds),
            (
                "Marin pushes to booking-api",
                Scenario::ColleaguePushes("booking-api".to_owned()),
            ),
            (
                "Jógvan approves the waiting deploy",
                Scenario::ColleagueApproves,
            ),
            (
                "Marin deletes docs",
                Scenario::ColleagueDeletes("docs".to_owned()),
            ),
            ("Load spike on shop", Scenario::LoadSpike("shop".to_owned())),
            ("Load spike ends", Scenario::LoadSpikeEnds),
            ("1 200 more containers", Scenario::ManyContainers),
        ];
        menu.extend(Plan::ALL.map(|plan| match plan {
            Plan::Succeeds => ("Next deploy succeeds", Scenario::NextDeploy(plan)),
            Plan::BuildFails => ("Next deploy fails to build", Scenario::NextDeploy(plan)),
            Plan::SecretInImage => (
                "Next deploy has a secret in its image",
                Scenario::NextDeploy(plan),
            ),
            Plan::CriticalHole => (
                "Next deploy has a critical hole in its image",
                Scenario::NextDeploy(plan),
            ),
            Plan::ScanFails => ("Next deploy cannot be scanned", Scenario::NextDeploy(plan)),
            Plan::ReleaseCommandFails => (
                "Next deploy fails its release command",
                Scenario::NextDeploy(plan),
            ),
            Plan::HealthCheckFails => (
                "Next deploy fails its health check",
                Scenario::NextDeploy(plan),
            ),
            Plan::NeedsApproval => ("Next deploy waits for approval", Scenario::NextDeploy(plan)),
        }));
        menu.extend(
            brought()
                .into_iter()
                .map(|(label, _)| (label, Scenario::Named(label))),
        );
        menu
    }
}

impl World {
    pub fn apply(&mut self, scenario: Scenario) {
        let now = self.now();
        match scenario {
            Scenario::NodeStopsReporting(name) => {
                let Some(node) = self
                    .data
                    .cluster
                    .nodes
                    .iter_mut()
                    .find(|node| node.name == name)
                else {
                    return;
                };
                if !node.state.is_reporting() {
                    return;
                }
                node.state = NodeState::NotReporting { since: now };
                for container in self
                    .data
                    .cluster
                    .containers
                    .iter_mut()
                    .filter(|c| c.node == name)
                {
                    container.state = ContainerState::Unknown;
                    container.since = now;
                }
            }
            Scenario::NodeReturns(name) => {
                let Some(node) = self
                    .data
                    .cluster
                    .nodes
                    .iter_mut()
                    .find(|node| node.name == name)
                else {
                    return;
                };
                if node.state.is_reporting() {
                    return;
                }
                node.state = NodeState::Ready;
                for container in self
                    .data
                    .cluster
                    .containers
                    .iter_mut()
                    .filter(|c| c.node == name)
                {
                    if container.state == ContainerState::Unknown {
                        container.state = ContainerState::Running;
                        container.since = now;
                    }
                }
            }
            Scenario::ConnectionLost => {
                if self.link_up {
                    self.link_up = false;
                    self.notices.push(Event::LinkLost);
                }
            }
            Scenario::ConnectionBack => {
                if !self.link_up {
                    self.link_up = true;
                    self.notices.push(Event::LinkBack);
                }
            }
            Scenario::SessionEnds => {
                if !self.session_ended {
                    self.session_ended = true;
                    self.notices.push(Event::SessionEnded);
                }
            }
            Scenario::NextDeploy(plan) => self.plan = plan,
            Scenario::ColleaguePushes(app) => {
                let me = std::mem::replace(&mut self.actor.name, "Marin J.".to_owned());
                let via = std::mem::replace(&mut self.actor.via, Via::GitPush);
                let commit = "7c3d19e";
                let result = deploys::start(self, &app, format!("git main {commit}"), None);
                if result.is_ok() {
                    deploys::pushed(self, &app, Some(commit.to_owned()));
                    for (action, target) in [
                        ("push", format!("{app}, main {commit}")),
                        ("deploy", format!("{app}, git main {commit}")),
                    ] {
                        let result = havn_ui_core::data::audit::Result::Succeeded;
                        self.audit(action, &target, result, "");
                    }
                }
                self.actor.name = me;
                self.actor.via = via;
            }
            Scenario::ColleagueApproves => {
                let waiting = self
                    .data
                    .deploys
                    .iter()
                    .find(|d| d.state == DeployState::WaitingForApproval)
                    .map(|d| d.id);
                if let Some(id) = waiting {
                    deploys::approve(self, id, "Jógvan H.");
                    self.audit_as(
                        "Jógvan H.",
                        Via::WebUi,
                        "approve_deploy",
                        &format!("deploy {id}"),
                        havn_ui_core::data::audit::Result::Succeeded,
                        "",
                    );
                }
            }
            Scenario::ColleagueDeletes(app) => {
                if self.data.app(&app).is_some() {
                    self.data.apps.retain(|a| a.name != app);
                    self.data.deploys.retain(|deploy| deploy.app != app);
                    self.audit_as(
                        "Marin J.",
                        Via::Cli,
                        "delete_app",
                        &app,
                        havn_ui_core::data::audit::Result::Succeeded,
                        "",
                    );
                }
            }
            Scenario::LoadSpike(app) => self.spike = Some(app),
            Scenario::LoadSpikeEnds => self.spike = None,
            Scenario::ManyContainers => {
                if self.data.app("load-test").is_some() {
                    return;
                }
                let process = Process {
                    name: "web".to_owned(),
                    command: "bin/idle".to_owned(),
                    replicas: 1_200,
                    min: 1,
                    max: 2_000,
                    cpu: 0.05,
                    memory: ByteSize::mib(8),
                    web: true,
                };
                self.data.apps.push(App {
                    name: "load-test".to_owned(),
                    created: now,
                    processes: vec![process],
                    releases: vec![Release {
                        version: 1,
                        image: "registry.havn.internal/load-test:v1".to_owned(),
                        source: "image".to_owned(),
                        by: "Jógvan H.".to_owned(),
                        at: now,
                        note: "A great many small containers".to_owned(),
                        state: ReleaseState::Live,
                        scan: None,
                        image_removed: false,
                    }],
                    live: Some(1),
                    stopped: false,
                    maintenance: false,
                    preview_of: None,
                    windows: false,
                });
                // The reconciler starts them at the next tick.
            }
            Scenario::Named(label) => {
                if let Some((_, run)) = brought().into_iter().find(|(known, _)| *known == label) {
                    run(self);
                }
            }
        }
    }
}

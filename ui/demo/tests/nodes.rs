//! Servers and containers: looking at one, and doing things to one.

#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use havn_types::ByteSize;
use havn_ui_core::Route;
use havn_ui_core::data::cluster::{ContainerState, NodeState};
use havn_ui_core::data::nodes::{Cmd, Junk, Range};
use havn_ui_core::data::work::{self, Level, LogLine, RunState};
use havn_ui_core::data::{Backend as _, Command, databases};
use havn_ui_core::kit::{Block, Chart, Part};
use havn_ui_core::route::{AdminTab, AppTab};
use havn_ui_core::screens::{container as container_screen, node as node_screen};
use havn_ui_demo::{Harness, Report, Scenario, World};

fn node(name: &str) -> Harness {
    let mut h = Harness::at(Route::Node(name.into()));
    h.wait(1);
    h
}

fn container(id: &str) -> Harness {
    let mut h = Harness::at(Route::Container(id.into()));
    h.wait(1);
    h
}

fn sound(h: &Harness) {
    let problems = h.problems();
    assert!(
        problems.is_empty(),
        "{}",
        problems
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// The keys of the rows of the table whose first column is `column`.
fn rows(h: &Harness, column: &str) -> Vec<String> {
    let frame = h.frame();
    let mut keys = Vec::new();
    frame.walk(&mut |part| {
        if let Part::Table(table) = part
            && table
                .columns
                .first()
                .is_some_and(|first| first.label == column)
        {
            keys.extend(table.rows.iter().map(|row| row.key.clone()));
        }
    });
    keys
}

fn charts(h: &Harness) -> Vec<Chart> {
    fn find(blocks: &[Block], out: &mut Vec<Chart>) {
        for block in blocks {
            match block {
                Block::Chart(chart) => out.push(chart.clone()),
                Block::Card(card) => find(&card.body, out),
                Block::Columns { wide, side } => {
                    find(wide, out);
                    find(side, out);
                }
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    find(&h.frame().page.body, &mut out);
    out
}

fn state_of(h: &Harness, name: &str) -> NodeState {
    h.world.data.node(name).unwrap().state
}

fn running(h: &Harness, app: &str) -> usize {
    h.world
        .data
        .cluster
        .of_app(app)
        .filter(|c| c.state == ContainerState::Running)
        .count()
}

fn why_off(h: &Harness, label: &str) -> String {
    let button = h.button(label).unwrap();
    assert!(!button.is_enabled(), "{label} can be pressed");
    format!("{:?}", button.ready)
}

// ---- one server ----

#[test]
fn a_linux_server_shows_what_it_is_made_of_and_what_runs_on_it() {
    let h = node("tor-1");
    for expected in [
        "Supermicro",
        "Debian 12",
        "Havn itself runs here",
        "Cores",
        "dockerd",
        "Processor: ",
        "systemd units",
        "havn-agent",
        "Running for",
    ] {
        assert!(h.sees(expected), "{expected}: {}", h.text());
    }
    assert!(rows(&h, "Program").contains(&"booking-api-web-r14-0".to_owned()));
    sound(&h);
}

#[test]
fn a_program_that_takes_far_more_than_its_share_is_called_out() {
    let mut h = node("tor-1");
    assert!(h.sees("rsync uses 2.80 of the 16 cores"), "{}", h.text());
    assert!(h.sees("not a container"), "it says why Havn cannot stop it");
    assert_eq!(
        rows(&h, "Program")[0],
        "pid-48211",
        "and it is first when ordered by CPU"
    );
    h.happen(Scenario::Named("The rsync on tor-1 finishes"))
        .wait(1);
    assert!(!h.sees("rsync"));
    // A container at its limit is called out too, with the way to it.
    h.happen(Scenario::LoadSpike("shop".into())).wait(3);
    assert!(h.sees("of its CPU limit"), "{}", h.text());
    assert!(h.button("Open the container").is_some());
    sound(&h);
}

#[test]
fn the_windows_server_is_honest_about_what_differs() {
    let h = node("win-1");
    for expected in [
        "Windows Server 2022",
        "Windows services",
        "Windows does not let the agent read temperature sensors",
        "3 Windows updates wait for a reboot",
        "Saturday 02:00 to 04:00",
        "full in about 23 days",
        "38 GiB of unused images can be removed",
        "Must be built for build 20348",
    ] {
        assert!(h.sees(expected), "{expected}: {}", h.text());
    }
    assert!(!h.sees("systemd"));
    sound(&h);
}

#[test]
fn what_runs_here_can_be_ordered_and_filtered() {
    let mut h = node("tor-1");
    h.press("Memory");
    assert_eq!(
        rows(&h, "Program")[0],
        "pid-2077",
        "the databases hold the most memory"
    );
    h.press("Containers");
    assert!(
        rows(&h, "Program")
            .iter()
            .all(|key| !key.starts_with("pid-"))
    );
    h.press("The server's own");
    assert!(
        rows(&h, "Program")
            .iter()
            .all(|key| key.starts_with("pid-"))
    );
    h.press("Everything")
        .press("Name")
        .type_into("Filter", "SHOP");
    let shop = rows(&h, "Program");
    assert!(
        !shop.is_empty() && shop.iter().all(|key| key.starts_with("shop")),
        "{shop:?}"
    );
    let mut sorted = shop.clone();
    sorted.sort();
    assert_eq!(shop, sorted);
    h.type_into("Filter", "zzz");
    assert!(h.sees("Nothing matches"));
    h.press("Show everything");
    assert!(rows(&h, "Program").len() > 5);
}

#[test]
fn a_server_can_be_closed_for_new_containers_and_opened_again() {
    let mut h = node("tor-2");
    h.press("Stop placing containers here").wait(1);
    assert_eq!(state_of(&h, "tor-2"), NodeState::Cordoned);
    assert!(h.sees("tor-2 takes no new containers. What runs here keeps running."));
    assert_eq!(
        h.world.data.cluster.on_node("tor-2").count(),
        6,
        "nothing was moved"
    );
    h.press("Place containers here again").wait(1);
    assert_eq!(state_of(&h, "tor-2"), NodeState::Ready);
    sound(&h);
}

#[test]
fn where_containers_would_go_is_known_as_soon_as_a_server_closes() {
    let mut h = node("tor-2");
    let going = |h: &Harness| {
        let moves = &h.world.data.nodes.detail("tor-2").unwrap().moves;
        moves.iter().filter(|one| one.to.is_some()).count()
    };
    assert!(going(&h) > 0);
    let close = Cmd::Close {
        node: "tor-1".into(),
    };
    h.world.submit(9_003, close.into());
    h.world.advance(500);
    assert_eq!(state_of(&h, "tor-1"), NodeState::Cordoned);
    assert_eq!(going(&h), 0);
}

#[test]
fn emptying_a_server_moves_what_fits_and_says_what_cannot_move() {
    let mut h = node("tor-2");
    h.press("Move containers away");
    assert!(h.sent().is_empty(), "asking sends nothing");
    let text = h.text();
    assert!(text.contains("Move containers off tor-2?"), "{text}");
    assert!(text.contains("shop-web-r31-1 to tor-1"), "{text}");
    assert!(
        text.contains("reports-web-r12-0 (tor-1 does not have its volume")
            && text.contains("crm-sync-worker-r5-0 (tor-1 does not have its database mysql-crm"),
        "those that fit nowhere are named with the reason: {text}"
    );
    assert!(text.contains("They keep running here."));
    assert!(
        text.contains("The database mysql-crm") && text.contains("does not move databases"),
        "{text}"
    );

    h.press("Move them away");
    assert_eq!(
        h.sent(),
        vec![Command::Nodes(Cmd::Empty {
            node: "tor-2".into()
        })]
    );
    h.wait(2);
    assert!(h.sees("tor-2 is being emptied"), "{}", h.text());
    // The replacement serves before the container goes.
    for _ in 0..25 {
        h.wait(1);
        assert!(running(&h, "shop") >= 3, "{:?}", h.world.data.cluster);
    }
    let left: Vec<String> = h
        .world
        .data
        .cluster
        .on_node("tor-2")
        .map(|c| c.id.clone())
        .collect();
    assert_eq!(
        left,
        ["reports-web-r12-0", "crm-sync-worker-r5-0"],
        "everything else moved"
    );
    assert_eq!(
        state_of(&h, "tor-2"),
        NodeState::Cordoned,
        "and it stays closed"
    );
    assert!(
        h.sees("Emptied as far as possible: 2 containers could not move and still run here: reports-web-r12-0 (tor-1 does not have"),
        "{}",
        h.text()
    );
    // Nothing was lost on the way: every app has its replicas again.
    for app in ["shop", "booking-api", "crm-sync", "shop-pr-212"] {
        let wanted: u32 = h
            .world
            .data
            .app(app)
            .unwrap()
            .processes
            .iter()
            .map(|process| process.replicas)
            .sum();
        assert_eq!(running(&h, app) as u32, wanted, "{app}");
    }
    assert!(h.world.data.cluster.unplaced.is_empty());
    sound(&h);
}

#[test]
fn a_reboot_asks_first_and_the_server_comes_back() {
    let mut h = node("win-1");
    h.press("Reboot");
    let text = h.text();
    assert!(text.contains("Reboot win-1?"));
    assert!(text.contains("intranet: every replica is here"), "{text}");
    assert!(text.contains("The 3 waiting Windows updates are installed."));
    assert!(h.sent().is_empty());
    h.press("Cancel");
    assert!(h.frame().page.dialog.is_none());

    h.press("Reboot").press("Reboot win-1");
    assert_eq!(
        h.sent(),
        vec![Command::Nodes(Cmd::Reboot {
            node: "win-1".into(),
            empty_first: false
        })]
    );
    h.wait(4);
    assert!(matches!(state_of(&h, "win-1"), NodeState::Rebooting { .. }));
    assert!(h.sees("went down for a reboot"), "{}", h.text());
    assert!(why_off(&h, "Reboot").contains("already under way"));
    h.wait(30);
    assert_eq!(state_of(&h, "win-1"), NodeState::Ready);
    assert!(
        h.sees("Back after the reboot. 3 Windows updates were installed."),
        "{}",
        h.text()
    );
    assert!(!h.sees("Windows updates wait"));
    let intranet = h.world.data.cluster.of_app("intranet").next().unwrap();
    assert_eq!(
        (intranet.node.as_str(), intranet.state),
        ("win-1", ContainerState::Running),
        "what only runs there came back with it"
    );
    sound(&h);
}

#[test]
fn a_reboot_can_move_containers_away_first() {
    let mut h = node("tor-2");
    h.press("Reboot");
    assert!(h.sees("Goes down"));
    h.press("Move containers away first");
    assert!(h.sees("Moves first"), "{}", h.text());
    assert!(h.sees("They go down with the server and come back with it."));
    h.press("Reboot tor-2");
    assert_eq!(
        h.sent(),
        vec![Command::Nodes(Cmd::Reboot {
            node: "tor-2".into(),
            empty_first: true
        })]
    );
    h.wait(3);
    assert_eq!(state_of(&h, "tor-2"), NodeState::Draining);
    assert!(why_off(&h, "Place containers here again").contains("being rebooted"));
    h.wait(60);
    assert_eq!(state_of(&h, "tor-2"), NodeState::Ready);
    let text = h.text();
    assert!(text.contains("Went down for the reboot."), "{text}");
    assert!(text.contains("Back after the reboot."));
    assert!(h.world.data.nodes.reboots.is_empty());
    assert_eq!(running(&h, "reports"), 1);
}

#[test]
fn rebooting_the_server_that_runs_havn_takes_the_ui_away_for_a_while() {
    let mut h = node("tor-1");
    h.press("Reboot");
    assert!(h.sees("Havn itself runs here."));
    assert!(h.sees("away for about 20 seconds"));
    h.press("Reboot tor-1").wait(1);
    assert!(
        h.ui.pending.is_empty(),
        "the answer arrived before Havn went away"
    );
    h.wait(5);
    assert!(h.sees("Connection lost"), "{}", h.text());
    assert!(
        !h.button("Stop placing containers here")
            .unwrap()
            .is_enabled(),
        "nothing can be asked meanwhile"
    );
    h.wait(30);
    assert!(!h.sees("Connection lost"), "{}", h.text());
    assert_eq!(state_of(&h, "tor-1"), NodeState::Ready);
    assert!(h.ui.pending.is_empty());
    sound(&h);
}

#[test]
fn a_silent_server_says_what_is_known_what_it_touches_and_what_can_be_done() {
    let mut h = node("tor-2");
    h.happen(Scenario::NodeStopsReporting("tor-2".into()))
        .wait(120);
    let text = h.text();
    for expected in [
        "tor-2 has not reported since 15:58",
        "Last heard from",
        "as of 15:58",
        "What this touches",
        "Unknown: every replica is here",
        "Still answers from other servers",
        "What you can do",
        "Its agent does not answer",
        "When it reports again",
    ] {
        assert!(text.contains(expected), "{expected}: {text}");
    }
    assert!(
        !text.to_lowercase().contains("down"),
        "a server that says nothing is not known to be down: {text}"
    );
    assert!(why_off(&h, "Reboot").contains("console of whoever hosts it"));
    assert!(why_off(&h, "Move containers away").contains("not reporting"));
    assert!(why_off(&h, "See and remove").contains("not reporting"));
    sound(&h);
}

#[test]
fn what_a_silent_server_ran_can_be_started_elsewhere() {
    let mut h = node("tor-2");
    h.happen(Scenario::NodeStopsReporting("tor-2".into()))
        .wait(60);
    h.press("Start its containers elsewhere");
    let text = h.text();
    assert!(
        text.contains("Start what tor-2 ran on other servers?"),
        "{text}"
    );
    assert!(
        text.contains("Stays unknown"),
        "reports and crm-sync fit nowhere: {text}"
    );
    assert!(text.contains("Two copies of each run until tor-2 reports again"));
    h.press("Start them elsewhere");
    assert_eq!(
        h.sent(),
        vec![Command::Nodes(Cmd::GiveUpOn {
            node: "tor-2".into()
        })]
    );
    h.wait(6);
    let shop: Vec<&str> = h
        .world
        .data
        .cluster
        .of_app("shop")
        .map(|c| c.node.as_str())
        .collect();
    assert_eq!(
        shop,
        ["tor-1", "tor-1", "tor-1"],
        "shop has its three replicas, all where they can be seen"
    );
    let reports = h.world.data.cluster.of_app("reports").next().unwrap();
    assert_eq!(
        reports.state,
        ContainerState::Unknown,
        "what fits nowhere stays unknown, not lost"
    );
    assert!(why_off(&h, "Start its containers elsewhere").contains("fits on another server"));

    h.happen(Scenario::NodeReturns("tor-2".into())).wait(1);
    assert!(
        h.sees("Reported again. 4 containers it still ran serve again."),
        "{}",
        h.text()
    );
    assert!(running(&h, "shop") >= 3);
    h.wait(20);
    let left: Vec<&str> = h
        .world
        .data
        .cluster
        .on_node("tor-2")
        .map(|c| c.app.as_str())
        .collect();
    assert_eq!(
        left,
        ["reports", "crm-sync"],
        "the others do without the rest"
    );
    assert_eq!((running(&h, "reports"), running(&h, "shop")), (1, 3));
    sound(&h);
}

#[test]
fn a_command_on_a_silent_server_is_not_waited_for_once_it_is_given_up_on() {
    let mut h = node("tor-2");
    let command = work::Cmd::RunCommand {
        app: "reports".into(),
        command: "sleep 90".into(),
    };
    h.world.submit(9_001, command.into());
    h.wait(2);
    let state = |h: &Harness| h.world.data.work.commands[0].state.clone();
    assert_eq!(h.world.data.work.commands[0].node, "tor-2");
    h.happen(Scenario::NodeStopsReporting("tor-2".into()))
        .wait(120);
    assert_eq!(state(&h), RunState::Running, "nobody knows how it ended");
    assert!(h.sees("Under way there: 2."), "{}", h.text());
    let give_up = Cmd::GiveUpOn {
        node: "tor-2".into(),
    };
    h.world.submit(9_002, give_up.into());
    h.wait(1);
    assert_eq!(state(&h), RunState::lost_with("tor-2"));
    sound(&h);
}

#[test]
fn a_server_that_was_silent_and_returns_untouched_says_so() {
    let mut h = node("tor-2");
    h.happen(Scenario::NodeStopsReporting("tor-2".into()))
        .wait(30);
    assert!(h.sees("Stopped reporting."));
    h.happen(Scenario::NodeReturns("tor-2".into())).wait(2);
    assert!(
        h.sees("Reported again. Its containers carried on as before."),
        "{}",
        h.text()
    );
}

#[test]
fn removing_a_server_asks_first_and_leaves_its_page() {
    let mut h = node("tor-2");
    h.press("Remove from the cluster");
    let text = h.text();
    assert!(text.contains("Remove tor-2 from the cluster?"));
    assert!(text.contains("Started elsewhere"));
    assert!(text.contains("Fits nowhere else"), "{text}");
    assert!(
        text.contains("The database mysql-crm") && text.contains("stays on the disks"),
        "{text}"
    );
    assert!(
        text.contains("An app that is stopped, or that fits nowhere else, then starts again only once it is deployed again"),
        "{text}"
    );
    h.press("Remove tor-2").wait(1);
    assert_eq!(
        h.ui.route,
        Route::Admin(AdminTab::Nodes),
        "its page has nothing more to do, so the list is shown"
    );
    // It is emptied first, and only then it leaves.
    assert_eq!(state_of(&h, "tor-2"), NodeState::Draining);
    assert!(h.sees("removed after that"), "{}", h.text());
    h.open(Route::Node("tor-2".into()));
    let waits = "It is removed after that, once nothing under way needs it.";
    assert!(h.sees(waits), "{}", h.text());
    h.wait(30);
    assert!(h.world.data.node("tor-2").is_none());
    assert!(h.world.data.nodes.detail("tor-2").is_none());
    h.wait(5);
    assert_eq!(running(&h, "shop"), 3);
    assert_eq!(
        h.world.data.cluster.unplaced.len(),
        2,
        "reports and crm-sync have nowhere to go and are listed as such"
    );
    sound(&h);
}

#[test]
fn what_a_removed_server_keeps_is_not_said_to_be_deleted() {
    let mut h = node("tor-2");
    h.press("Remove from the cluster")
        .press("Remove tor-2")
        .wait(40)
        .open(Route::App("reports".into(), AppTab::Runtime));
    let stays = "Its data stays on the disks of tor-2, which was removed.";
    h.press("Delete reports");
    assert!(h.sees(stays), "{}", h.text());
    sound(&h);
    h.press("Cancel");
    h.press_in("reports-var-cache-reports", "Delete");
    assert!(h.sees(stays) && !h.sees("Gone for good"), "{}", h.text());
    sound(&h);
    h.press("Take it off the record").wait(1);
    let config = h.world.data.config.get("reports");
    assert!(config.volumes.is_empty() && h.world.data.config.deleted_volumes.is_empty());
}

#[test]
fn an_empty_server_under_a_removed_ones_name_does_not_pass_for_it() {
    let mut h = node("tor-2");
    h.press("Remove from the cluster")
        .press("Remove tor-2")
        .wait(40);
    let joins = Scenario::Named("An empty server joins as tor-2, which was removed");
    h.happen(joins).wait(2).open(Route::Node("tor-2".into()));
    let line = "Not on its disks: the database mysql-crm, the database pg-scratch, the volume reports-var-cache-reports of reports. Nothing was made in place of that.";
    assert!(h.sees(line), "{}", h.text());
    sound(&h);

    h.open(Route::Database("mysql-crm".into()));
    assert!(h.sees("has none of the data of mysql-crm"), "{}", h.text());
    assert!(why_off(&h, "Back up now").contains("not on tor-2"));
    sound(&h);
    h.press("Restore the newest backup").wait(60);
    let databases = &h.world.data.databases;
    assert!(!databases.get("mysql-crm-restored").unwrap().lost);
    assert!(databases.get("mysql-crm").unwrap().lost);

    h.open(Route::App("reports".into(), AppTab::Runtime));
    assert!(h.sees("does not have reports-var-cache-reports"));
    assert_eq!(running(&h, "reports"), 0, "not on an empty volume");
    sound(&h);
    h.press_in("reports-var-cache-reports", "Delete");
    assert!(h.sees("It is lost already"));
    h.press("Take it off the record").wait(20);
    assert_eq!(running(&h, "reports"), 1);
    sound(&h);
}

#[test]
fn work_on_a_database_ends_when_its_data_is_found_to_be_lost() {
    let mut h = node("tor-2");
    let resize = databases::Cmd::Resize {
        name: "mysql-crm".into(),
        memory_mib: 1024,
        disk_gib: 20,
    };
    h.world.submit(9_001, resize.into());
    h.wait(1);
    h.happen(Scenario::NodeStopsReporting("tor-2".into()))
        .wait(70);
    let remove = Cmd::Remove {
        node: "tor-2".into(),
    };
    h.world.submit(9_002, remove.into());
    h.wait(1);
    let database = |h: &Harness| h.world.data.databases.get("mysql-crm").unwrap().clone();
    assert!(
        database(&h).operation.is_some(),
        "nobody knows how it ended"
    );
    let joins = Scenario::Named("An empty server joins as tor-2, which was removed");
    h.happen(joins).wait(10);
    let database = database(&h);
    assert_eq!(database.operation, None);
    let finished = database.finished.unwrap();
    assert!(!finished.ok, "{}", finished.text);
    assert!(finished.text.contains("has none of the data of mysql-crm"));
    h.open(Route::Database("mysql-crm".into()));
    sound(&h);
}

#[test]
fn the_server_that_runs_havn_cannot_be_removed() {
    let mut h = node("tor-1");
    assert!(why_off(&h, "Remove from the cluster").contains("runs Havn itself"));
    // The backend refuses too, should the request come another way.
    h.act(node_screen::Msg::ask("tor-1", node_screen::Asking::Remove).into());
    h.press("Remove tor-1").wait(1);
    assert!(h.world.data.node("tor-1").is_some());
    assert!(h.sees("runs Havn itself, so it cannot be removed"));
}

#[test]
fn cleaning_up_shows_what_goes_and_gives_the_space_back() {
    let mut h = node("win-1");
    h.press_in("Unused images", "See and remove");
    let text = h.text();
    assert!(
        text.contains("Remove 38 GiB of unused images from win-1?"),
        "{text}"
    );
    assert!(text.contains("intranet:7"));
    assert!(text.contains("every volume"), "what is kept is said");
    assert!(h.sent().is_empty());
    h.press("Remove them");
    assert_eq!(
        h.sent(),
        vec![Command::Nodes(Cmd::CleanUp {
            node: "win-1".into(),
            kind: Junk::Images
        })]
    );
    h.wait(1);
    let used = h.world.data.node("win-1").unwrap().disk_used.bytes() as f64;
    assert!(
        (used - ByteSize::gib(124).bytes() as f64).abs() < 1e6,
        "{used}"
    );
    assert!(h.sees("removed 38 GiB of unused images"), "{}", h.text());
    assert!(!h.sees("full in about 23 days"));
    sound(&h);
}

#[test]
fn cleaning_up_what_someone_else_already_removed_says_so() {
    let mut h = node("win-1");
    h.press_in("Unused images", "See and remove");
    let mut other = Harness::with(h.world.clone(), Route::Node("win-1".into()));
    other
        .press_in("Unused images", "See and remove")
        .press("Remove them")
        .wait(1);
    let after = other.world.data.node("win-1").unwrap().disk_used;
    h.world = other.world;
    // The page has not heard yet, so the button is still there.
    h.press("Remove them").wait(1);
    assert!(
        h.sees("Someone may have cleaned up already"),
        "{}",
        h.text()
    );
    assert_eq!(
        h.world.data.node("win-1").unwrap().disk_used,
        after,
        "nothing was taken off twice"
    );
}

#[test]
fn a_volume_goes_only_when_its_name_is_typed() {
    let mut h = node("tor-1");
    let field = "Type pg-archive-2023 to confirm";
    h.press_in("pg-archive-2023", "Delete");
    assert!(h.sees("Delete the volume pg-archive-2023?"));
    assert!(h.sees("48 GiB"));
    assert!(why_off(&h, "Delete the volume").contains("Type the volume's name first"));
    h.type_into(field, "pg-archive");
    assert!(!h.button("Delete the volume").unwrap().is_enabled());
    h.type_into(field, " pg-archive-2023 ")
        .press("Delete the volume");
    assert_eq!(
        h.sent(),
        vec![Command::Nodes(Cmd::DeleteVolume {
            node: "tor-1".into(),
            volume: "pg-archive-2023".into()
        })]
    );
    h.wait(1);
    assert!(
        h.world
            .data
            .nodes
            .detail("tor-1")
            .unwrap()
            .volumes
            .is_empty()
    );
    assert!(h.sees("Every volume on this server is used by a container"));
    assert!(
        h.ui.screens.node.typed.is_empty(),
        "what was typed does not carry over to the next question"
    );
    sound(&h);
}

#[test]
fn a_failed_service_says_why_and_can_be_started_again() {
    let mut h = node("tor-2");
    assert!(h.sees("could not get the lock"), "{}", h.text());
    h.press("Start again");
    assert_eq!(
        h.sent(),
        vec![Command::Nodes(Cmd::StartService {
            node: "tor-2".into(),
            service: "unattended-upgrades".into()
        })]
    );
    h.wait(1);
    assert!(h.button("Start again").is_none());
    assert!(h.sees("started the service unattended-upgrades again"));
}

#[test]
fn an_agent_that_is_behind_and_a_hot_sensor_are_called_out() {
    let mut h = node("tor-2");
    assert!(h.sees("Its agent is 0.9.1; Havn is 0.9.2."));
    h.happen(Scenario::Named("A fan fails on tor-2")).wait(1);
    assert!(h.sees("Processor is at 91 °C."), "{}", h.text());
    sound(&h);
}

#[test]
fn a_server_whose_details_have_not_arrived_says_so() {
    let mut h = Harness::with(World::first_run(), Route::Node("tor-1".into()));
    assert!(h.sees("No details yet"), "{}", h.text());
    sound(&h);
    assert!(why_off(&h, "Move containers away").contains("no other server"));
    h.wait(1);
    assert!(h.sees("Hardware and system"));
    sound(&h);
}

#[test]
fn a_server_removed_by_someone_else_becomes_a_page_that_says_so() {
    let mut h = node("tor-2");
    h.press("Reboot");
    let mut other = Harness::with(h.world.clone(), Route::Admin(AdminTab::Nodes));
    other
        .press_in("tor-2", "Remove")
        .press("Remove tor-2")
        .wait(30);
    h.world = other.world;
    h.wait(1);
    assert!(h.frame().page.missing);
    assert!(h.sees("There is no server called tor-2"));
    assert!(
        h.frame().page.dialog.is_none(),
        "the question about it went with it"
    );
}

// ---- the list of servers ----

#[test]
fn the_list_shows_each_server_and_flags_what_is_off() {
    let mut h = Harness::at(Route::Admin(AdminTab::Nodes));
    assert_eq!(rows(&h, "Server"), ["tor-1", "tor-2", "win-1"]);
    let text = h.text();
    assert!(text.contains("behind 0.9.2"), "{text}");
    assert!(text.contains("runs Havn"));
    h.happen(Scenario::NodeStopsReporting("tor-2".into()))
        .wait(5);
    assert!(h.sees("1 not reporting"));
    assert!(h.sees("since 15:58"));
    sound(&h);
}

#[test]
fn a_server_can_be_closed_emptied_and_removed_from_the_list() {
    let mut h = Harness::at(Route::Admin(AdminTab::Nodes));
    h.press_in("tor-2", "Stop placing").wait(1);
    assert_eq!(state_of(&h, "tor-2"), NodeState::Cordoned);
    h.press_in("tor-2", "Place again").wait(1);
    assert_eq!(state_of(&h, "tor-2"), NodeState::Ready);

    h.press_in("tor-2", "Move containers away");
    assert!(h.sees("Move containers off tor-2?"));
    h.press("Move them away").wait(25);
    assert_eq!(h.world.data.cluster.on_node("tor-2").count(), 2);

    h.press_in("tor-2", "Remove");
    assert!(h.sees("Fits nowhere else"), "{}", h.text());
    h.press("Remove tor-2").wait(6);
    assert_eq!(rows(&h, "Server"), ["tor-1", "win-1"]);
    assert_eq!(h.ui.route, Route::Admin(AdminTab::Nodes));
    sound(&h);
}

#[test]
fn a_silent_server_can_be_removed_anyway_and_the_risk_is_said() {
    let remove = || Cmd::Remove {
        node: "tor-2".into(),
    };
    let mut h = Harness::at(Route::Admin(AdminTab::Nodes));
    h.happen(Scenario::NodeStopsReporting("tor-2".into()))
        .wait(30);
    h.world.submit(9_000, remove().into());
    h.wait(1);
    assert!(
        h.world.data.node("tor-2").is_some(),
        "it may be back at once"
    );
    h.wait(30);
    h.press_in("tor-2", "Remove");
    let text = h.text();
    assert!(text.contains("Havn cannot tell it to stop."), "{text}");
    assert!(text.contains("two copies of its containers run"));
    h.press("Remove tor-2").wait(6);
    assert!(h.world.data.node("tor-2").is_none());
    assert!(
        !h.sees("has not reported"),
        "the banner goes with the server"
    );
}

#[test]
fn adding_a_server_gives_the_command_for_its_system() {
    let mut h = Harness::at(Route::Admin(AdminTab::Nodes));
    let text = h.text();
    assert!(
        text.contains(" | sudo ./install.sh --join https://tor-1.example.com"),
        "{text}"
    );
    assert!(text.contains("Works for 1 d more"), "{text}");
    h.press("Windows");
    assert!(h.sees(" | .\\havn.exe join https://tor-1.example.com"));
    assert!(h.sees("Nobody has tried a Windows server yet."));
    assert!(h.sees("runs Windows containers only and cannot build images"));

    let before = h.world.data.nodes.join.clone().unwrap().token;
    h.wait(3).press("Make a new token").wait(1);
    let after = h.world.data.nodes.join.clone().unwrap().token;
    assert_ne!(before, after);
    assert!(h.sees(&after) && !h.sees(&before));

    h.happen(Scenario::Named("The join token expires"));
    assert!(h.sees("The join token expired 2 h ago."), "{}", h.text());
    assert!(
        !h.sees("havn.exe join"),
        "a command that no longer works is not offered"
    );
    h.press("Make a new token").wait(1);
    assert!(h.sees("havn.exe join"));
    sound(&h);

    // It lets one server in, and then there is none until it is asked for.
    h.happen(Scenario::Named("tor-3 joins the cluster")).wait(1);
    assert!(!h.sees("havn.exe join"), "{}", h.text());
    h.press("Make a join token").wait(1);
    assert!(h.sees("havn.exe join"));
}

#[test]
fn a_server_that_joins_shows_up_and_gives_room() {
    let mut h = Harness::at(Route::Admin(AdminTab::Nodes));
    h.happen(Scenario::Named("tor-3 joins the cluster")).wait(2);
    assert_eq!(rows(&h, "Server"), ["tor-1", "tor-2", "win-1", "tor-3"]);
    h.open(Route::Node("tor-3".into()));
    assert!(h.sees("Joined."));
    sound(&h);
    // The emptiest server gets the next replica, unless its process keeps
    // a volume elsewhere or its app a database.
    let on_it = |h: &Harness, app: &str| {
        let containers = h.world.data.cluster.of_app(app);
        containers.filter(|c| c.node == "tor-3").count()
    };
    for (app, expected) in [("docs", 1), ("shop", 0), ("reports", 0)] {
        h.open(Route::app(app)).press_in("web", "More").wait(6);
        assert_eq!(on_it(&h, app), expected, "{app}: {}", h.text());
    }
    assert!(
        h.sees("tor-3 does not have its volume reports-var-cache-reports"),
        "{}",
        h.text()
    );
}

#[test]
fn with_one_server_there_is_nowhere_to_move_anything() {
    let mut h = Harness::with(World::first_run(), Route::Admin(AdminTab::Nodes));
    h.wait(1);
    assert!(h.sees("There is one server."));
    sound(&h);
}

// ---- one container ----

#[test]
fn the_last_minute_is_always_there() {
    let h = container("shop-web-r31-0");
    let charts = charts(&h);
    assert_eq!(
        charts
            .iter()
            .map(|chart| chart.title.as_str())
            .collect::<Vec<_>>(),
        ["CPU", "Memory"]
    );
    assert_eq!(charts[0].series[0].points.len(), 60);
    assert_eq!(charts[0].limit, Some(1.0));
    assert_eq!(charts[1].limit, Some(768.0));
    assert!(h.sees("The last minute, a point a second."));
    sound(&h);
}

#[test]
fn a_longer_stretch_is_loaded_and_the_page_says_so_meanwhile() {
    let mut h = container("shop-web-r31-0");
    h.press("1 h");
    assert!(matches!(
        h.sent().as_slice(),
        [Command::Nodes(Cmd::LoadSeries {
            range: Range::Hour,
            ..
        })]
    ));
    assert!(h.sees("Loading 1 h of figures"), "{}", h.text());
    assert!(charts(&h).is_empty());
    h.wait(1);
    assert!(!h.sees("Loading"));
    let loaded = charts(&h);
    assert_eq!(loaded.len(), 2);
    assert_eq!(
        loaded[0].series[0]
            .points
            .iter()
            .filter(|point| point.is_none())
            .count(),
        10,
        "the quiet stretch is a gap, not zero"
    );
    assert!(
        h.sees("No data from 15:20 to 15:31: the agent on tor-1 restarted and sent nothing."),
        "{}",
        h.text()
    );
    assert!(h.sees("Each point is the average of 1 min."));
    assert!(
        h.world
            .data
            .audit
            .iter()
            .all(|entry| entry.action != "load_series"),
        "looking is not written to the audit log"
    );
    // More time passing does not throw the answer away.
    h.wait(30);
    assert_eq!(charts(&h).len(), 2);
    sound(&h);
}

#[test]
fn stepping_earlier_later_and_back_to_now() {
    let mut h = container("shop-web-r31-0");
    h.press("24 h").wait(1);
    assert!(why_off(&h, "Later").contains("present"));
    assert!(why_off(&h, "Now").contains("present"));
    h.press("Earlier").wait(1);
    assert!(
        h.sees("From 17 Dec, 15:58 to 18 Dec, 15:58."),
        "{}",
        h.text()
    );
    assert_eq!(charts(&h).len(), 2);
    h.press("Later").wait(1);
    assert!(h.sees("From 18 Dec, 15:58 to 15:58."), "{}", h.text());
    h.press("Earlier").wait(1).press("Now").wait(1);
    assert!(!h.button("Later").unwrap().is_enabled());
    // As far back as is kept, and no further.
    h.press("13 mo").wait(1);
    assert!(why_off(&h, "Earlier").contains("13 months"));
    h.press("Live");
    assert!(h.sees("The last minute"));
    sound(&h);
}

#[test]
fn going_to_a_date_and_time() {
    let mut h = container("shop-web-r31-0");
    let field = "Go to a date and time";
    h.type_into(field, "yesterday").press("Go");
    assert!(h.sees("Write a date and a time, like 2026-12-19T14:00."));
    h.type_into(field, "2027-01-01T00:00").press("Go");
    assert!(h.sees("That has not happened yet"));
    h.type_into(field, "2025-06-01T00:00").press("Go");
    assert!(h.sees("Figures are kept for 13 months. That is further back."));
    h.type_into(field, "2026-13-40T99:00").press("Go");
    assert!(h.sees("Write a date and a time"));
    assert!(h.sent().is_empty(), "nothing wrong was asked of the server");

    h.type_into(field, "2026-12-19T14:00").press("Go").wait(1);
    assert!(
        h.sees("From 13:30 to 14:30."),
        "the moment asked for is in the middle: {}",
        h.text()
    );
    assert_eq!(charts(&h).len(), 2);
    // Close to now, the stretch ends now rather than in the future.
    h.type_into(field, "2026-12-19 15:50").press("Go").wait(1);
    assert!(h.sees("From 14:58 to 15:58."), "{}", h.text());
}

#[test]
fn a_date_is_read_on_the_clock_the_person_chose() {
    use havn_ui_core::clock::{self, Clock, Zone};
    let faroe = Clock {
        zone: Zone::Faroe,
        twelve_hour: false,
    };
    let parse = container_screen::parse_local;
    assert_eq!(
        parse("2026-12-19T14:00", faroe),
        Some(clock::utc(2026, 12, 19, 14, 0, 0))
    );
    assert_eq!(
        parse("2026-07-01T14:00", faroe),
        Some(clock::utc(2026, 7, 1, 13, 0, 0)),
        "summer time"
    );
    let east = Clock {
        zone: Zone::Browser(120),
        twelve_hour: true,
    };
    assert_eq!(
        parse(" 2026-12-19 14:00:30 ", east),
        Some(clock::utc(2026, 12, 19, 12, 0, 0))
    );
    for wrong in [
        "",
        "2026-12-19",
        "14:00",
        "2026-12-19T",
        "2026-00-10T10:00",
        "2026-12-19T24:00",
        "2026-12-19-01T10:00",
        "x-y-zTa:b",
    ] {
        assert_eq!(parse(wrong, faroe), None, "{wrong}");
    }
}

#[test]
fn a_container_that_started_recently_has_nothing_before_and_says_so() {
    let mut h = container("partner-portal-web-r1-0");
    h.press("24 h").wait(1);
    assert!(
        h.sees("Nothing before 15:49: this container started then."),
        "{}",
        h.text()
    );
    let loaded = charts(&h);
    assert!(loaded[0].series[0].points[..50].iter().all(Option::is_none));
    assert!(
        loaded[0]
            .marks
            .iter()
            .any(|mark| mark.label == "Started with v1")
    );
    h.press("The one before");
    assert!(h.sees("There was none before"));
    sound(&h);
}

#[test]
fn figures_cannot_be_asked_for_without_a_connection() {
    let mut h = container("shop-web-r31-0");
    h.press("1 h");
    h.happen(Scenario::ConnectionLost).wait(3);
    assert!(
        h.sees("Loading 1 h of figures"),
        "still waiting, and saying so"
    );
    assert!(!h.button("24 h").unwrap().is_enabled());
    h.happen(Scenario::ConnectionBack).wait(1);
    assert_eq!(charts(&h).len(), 2);
}

#[test]
fn figures_that_do_not_arrive_can_be_asked_for_again() {
    let mut h = container("shop-web-r31-0");
    h.press("7 d").wait(1);
    // Another person's question took the one slot meanwhile.
    h.world.data.nodes.series = None;
    h.wait(1);
    assert!(h.sees("These figures could not be loaded."), "{}", h.text());
    h.press("Load again").wait(1);
    assert_eq!(charts(&h).len(), 2);
}

#[test]
fn a_container_on_a_silent_server_shows_its_last_figures_as_stale() {
    let mut h = container("shop-web-r31-1");
    h.happen(Scenario::NodeStopsReporting("tor-2".into()))
        .wait(90);
    let text = h.text();
    assert!(
        text.contains("tor-2 has not reported since 15:58."),
        "{text}"
    );
    assert!(text.contains("Whether this container still runs is not known."));
    assert!(text.contains("Nothing has arrived since."));
    assert!(!text.to_lowercase().contains("down"));
    assert_eq!(
        charts(&h)[0].times[1],
        "15:58:01",
        "the minute shown ends where the server went quiet"
    );
    h.press("Terminal");
    assert!(why_off(&h, "Run").contains("not reporting"));
    h.press("1 h").wait(1);
    assert!(
        h.sees("Nothing since 15:58: tor-2 is not reporting."),
        "{}",
        h.text()
    );
    sound(&h);
}

#[test]
fn a_command_can_be_run_inside_and_is_written_down() {
    let mut h = container("shop-web-r31-0");
    h.press("Terminal");
    assert!(h.sees("Nothing was run in this container yet."));
    h.press("Run");
    assert!(h.sent().is_empty());
    assert!(h.sees("Type a command first."));

    h.type_into("Command", "  ls  ").press("Run");
    assert_eq!(
        h.sent(),
        vec![Command::Nodes(Cmd::Run {
            container: "shop-web-r31-0".into(),
            command: "ls".into()
        })]
    );
    h.wait(1);
    let text = h.text();
    assert!(text.contains("$ ls\nbin\nconfig"), "{text}");
    assert!(text.contains("Exit code 0, run by Tóra S."));
    assert!(
        h.ui.screens.container.command.is_empty(),
        "the field is ready for the next command"
    );
    let entry = &h.world.data.audit[0];
    assert_eq!(
        (entry.action.as_str(), entry.target.as_str()),
        ("run_in_container", "shop-web-r31-0: ls")
    );

    h.type_into("Command", "frobnicate --now")
        .press("Run")
        .wait(1);
    assert!(h.sees("sh: 1: frobnicate: not found"));
    assert!(h.sees("Exit code 127"));
    h.type_into("Command", "env").press("Run").wait(1);
    assert!(h.sees("secrets are not printed here"));
    sound(&h);
}

#[test]
fn nothing_runs_in_a_container_that_is_not_running() {
    let mut h = Harness::at(Route::app("shop"));
    h.press_in("web", "More").wait(1);
    let starting = h
        .world
        .data
        .cluster
        .of_app("shop")
        .find(|c| c.state == ContainerState::Starting)
        .unwrap()
        .id
        .clone();
    h.open(Route::Container(starting)).press("Terminal");
    assert!(why_off(&h, "Run").contains("The container is starting"));
}

#[test]
fn the_lines_of_a_container_and_of_the_one_before() {
    let mut h = container("booking-api-web-r14-0");
    // A container that has written nothing yet says so.
    let mut quiet = h.clone();
    Arc::make_mut(&mut quiet.ui.data).work.logs.clear();
    assert!(quiet.sees("No lines at hand"), "{}", quiet.text());
    sound(&quiet);
    let now = h.world.now();
    let line = |container: &str, level: Level, text: &str| LogLine {
        at: now,
        app: "booking-api".into(),
        process: "web".into(),
        container: container.into(),
        level,
        text: text.into(),
        event: None,
    };
    h.world.data.work.logs.extend([
        line(
            "booking-api-web-r14-0",
            Level::Info,
            "GET /bookings 200 in 12 ms",
        ),
        line("booking-api-web-r14-0", Level::Error, "upstream timed out"),
        line(
            "booking-api-web-r14-1",
            Level::Info,
            "from the other replica",
        ),
        line(
            "booking-api-web-r13-0",
            Level::Info,
            "shutting down for v14",
        ),
    ]);
    h.wait(1);
    assert!(h.sees("GET /bookings 200") && h.sees("upstream timed out"));
    assert!(
        !h.sees("from the other replica"),
        "only this container's lines"
    );
    h.type_into("Find in these lines", "TIMED");
    assert!(h.sees("upstream timed out") && !h.sees("GET /bookings"));
    h.type_into("Find in these lines", "zzz");
    assert!(h.sees("No line matches"));
    h.press("Show all lines");
    assert!(h.sees("GET /bookings 200"));

    h.press("The one before");
    assert!(h.sees("booking-api-web-r13-0"));
    assert!(h.sees("shutting down for v14"));
    h.press("Inspect");
    assert!(h.sees("havn.release:  v14"));
    assert!(h.sees("values hidden"));
    sound(&h);
}

#[test]
fn a_container_that_is_replaced_while_its_page_is_open_says_so_and_offers_its_app() {
    let mut h = container("shop-web-r31-2");
    h.press("1 h").wait(1);
    let mut other = Harness::with(h.world.clone(), Route::app("shop"));
    other.press_in("web", "Fewer").wait(6);
    assert!(
        other.world.data.container("shop-web-r31-2").is_none(),
        "the newest replica is the one let go"
    );
    h.world = other.world;
    h.wait(1);
    assert!(h.frame().page.missing);
    assert!(h.sees("This container no longer exists"));
    assert!(h.sees("its CPU and memory figures went with it"));
    assert!(h.button("Open shop").is_some());
    sound(&h);
    // Asking for the figures of something that is gone is answered with a no.
    h.act(
        container_screen::Msg::Range {
            container: "shop-web-r31-2".into(),
            range: Range::Hour,
        }
        .into(),
    );
    h.wait(1);
    assert!(h.ui.pending.is_empty());
    assert!(
        h.sees("no longer exists, so its figures cannot be loaded"),
        "{}",
        h.text()
    );
}

#[test]
fn a_container_that_keeps_restarting_says_why() {
    let h = container("booking-api-worker-r14-0");
    assert!(h.sees("Restarted "), "{}", h.text());
    assert!(h.sees("exit code was 137: it was killed for going over its memory limit"));
    sound(&h);
}

// ---- found by asking "what if" past what the explorer checks ----

#[test]
fn a_server_a_deploy_is_using_is_left_alone() {
    let mut h = node("tor-2");
    h.happen(Scenario::ColleaguePushes("shop".into())).wait(2);
    for label in ["Reboot", "Move containers away", "Remove from the cluster"] {
        assert!(
            why_off(&h, label).contains("A deploy of shop is using this server"),
            "{label}"
        );
    }
    // Asked for another way, the backend says the same.
    h.act(node_screen::Msg::ask("tor-2", node_screen::Asking::Empty).into());
    h.press("Move them away").wait(1);
    assert_eq!(state_of(&h, "tor-2"), NodeState::Ready);
    assert!(
        h.sees("A deploy of shop is using tor-2 right now."),
        "{}",
        h.text()
    );
    // Once the deploy is over the server can be emptied again.
    h.press("Dismiss").wait(40);
    assert!(h.button("Move containers away").unwrap().is_enabled());
    sound(&h);
}

#[test]
fn a_closed_server_is_still_closed_after_a_silence_and_after_a_reboot() {
    let mut h = node("tor-2");
    h.press("Stop placing containers here").wait(1);
    h.happen(Scenario::NodeStopsReporting("tor-2".into()))
        .wait(20);
    h.happen(Scenario::NodeReturns("tor-2".into())).wait(2);
    assert_eq!(
        state_of(&h, "tor-2"),
        NodeState::Cordoned,
        "going quiet must not open a server someone closed"
    );
    assert!(
        h.sees("Closed for new containers again, as it was before it went quiet."),
        "{}",
        h.text()
    );

    h.press("Reboot").press("Reboot tor-2").wait(30);
    assert_eq!(state_of(&h, "tor-2"), NodeState::Cordoned);
    h.press("Place containers here again").wait(1);
    assert_eq!(state_of(&h, "tor-2"), NodeState::Ready);
    h.happen(Scenario::NodeStopsReporting("tor-2".into()))
        .wait(5);
    h.happen(Scenario::NodeReturns("tor-2".into())).wait(2);
    assert_eq!(
        state_of(&h, "tor-2"),
        NodeState::Ready,
        "and an open one stays open"
    );
}

#[test]
fn a_reboot_is_called_off_when_the_server_goes_quiet_before_it_goes_down() {
    let mut h = node("tor-2");
    h.press("Reboot")
        .press("Move containers away first")
        .press("Reboot tor-2")
        .wait(2);
    assert_eq!(state_of(&h, "tor-2"), NodeState::Draining);
    h.happen(Scenario::NodeStopsReporting("tor-2".into()))
        .wait(3);
    assert!(h.world.data.nodes.reboots.is_empty());
    assert!(
        h.sees("The reboot was called off: the server stopped reporting before it went down."),
        "{}",
        h.text()
    );
    h.happen(Scenario::NodeReturns("tor-2".into())).wait(2);
    assert_eq!(state_of(&h, "tor-2"), NodeState::Ready);
    assert!(
        h.button("Reboot").unwrap().is_enabled(),
        "nothing is left half-done"
    );
    sound(&h);
}

#[test]
fn a_server_whose_containers_fit_nowhere_else_says_there_is_nothing_to_move() {
    let mut h = node("win-1");
    assert!(why_off(&h, "Move containers away").contains("fits on another server"));
    h.press("Reboot");
    assert!(h.sees("Reboot win-1?"));
    h.press("Move containers away first");
    assert!(
        h.sees("Nothing: no container here has another server to go to."),
        "{}",
        h.text()
    );
    assert!(
        h.sees("intranet-web-r8-0 (tor-1 runs Linux, and this app is built for Windows; tor-2"),
        "{}",
        h.text()
    );
}

#[test]
fn with_one_server_a_reboot_cannot_move_anything_first_and_says_so() {
    let mut h = Harness::with(World::first_run(), Route::Node("tor-1".into()));
    h.wait(1).press("Reboot");
    assert!(why_off(&h, "Move containers away first").contains("no other server"));
    assert!(h.sees("Havn itself runs here."));
    sound(&h);
}

#[test]
fn a_container_whose_app_was_deleted_links_nowhere_that_is_gone() {
    let mut h = container("docs-web-r22-0");
    h.happen(Scenario::ColleagueDeletes("docs".into())).wait(1);
    assert!(h.sees("The app docs was deleted."), "{}", h.text());
    sound(&h);
    // The server it runs on lists it without a dead link too.
    h.open(Route::Node("tor-1".into()));
    sound(&h);
    h.wait(5);
    assert!(h.world.data.container("docs-web-r22-0").is_none());
}

#[test]
fn a_server_with_a_great_many_containers_stays_readable() {
    let mut h = node("tor-2");
    h.happen(Scenario::ManyContainers).wait(3);
    assert!(h.sees("Showing the first 100 of"), "{}", h.text());
    h.type_into("Filter", "reports");
    assert_eq!(
        rows(&h, "Program"),
        ["reports-web-r12-0"],
        "the filter looks at all of them"
    );
    h.press("Move containers away");
    assert!(
        h.sees(" more"),
        "a long list is cut short and counted: {}",
        h.text()
    );
    sound(&h);
}

// ---- pressing everything ----

fn explore(name: &str, harness: &Harness, states: usize, depth: usize) -> Report {
    let report = harness.explore(states, depth);
    assert!(
        report.problems.is_empty(),
        "{name}: {} problems in {} screens, {} steps:\n{}",
        report.problems.len(),
        report.states,
        report.steps,
        report.list()
    );
    assert!(report.states > 1, "{name}: nothing could be done");
    report
}

#[test]
fn pressing_everything_on_a_server() {
    let mut sent = std::collections::BTreeSet::new();
    for name in ["tor-1", "tor-2", "win-1"] {
        sent.extend(explore(name, &node(name), 250, 3).commands);
    }
    for command in [
        "reboot_node",
        "close_node",
        "open_node",
        "empty_node",
        "remove_node",
        "clean_up_node",
        "start_service",
    ] {
        assert!(sent.contains(command), "{command} was never sent: {sent:?}");
    }
}

#[test]
fn pressing_everything_on_a_silent_server() {
    for name in ["tor-2", "win-1"] {
        let mut h = node(name);
        h.happen(Scenario::NodeStopsReporting(name.into())).wait(60);
        let report = explore(&format!("silent {name}"), &h, 200, 3);
        if name == "tor-2" {
            assert!(
                report.commands.contains("give_up_on_node"),
                "{:?}",
                report.commands
            );
            assert!(
                report.commands.contains("remove_node"),
                "{:?}",
                report.commands
            );
        }
    }
}

#[test]
fn pressing_everything_on_the_list_of_servers() {
    let report = explore(
        "servers",
        &Harness::at(Route::Admin(AdminTab::Nodes)),
        250,
        3,
    );
    for command in [
        "close_node",
        "open_node",
        "empty_node",
        "remove_node",
        "new_join_token",
    ] {
        assert!(
            report.commands.contains(command),
            "{command} was never sent: {:?}",
            report.commands
        );
    }
    let mut silent = Harness::at(Route::Admin(AdminTab::Nodes));
    silent
        .happen(Scenario::NodeStopsReporting("tor-2".into()))
        .wait(30);
    explore("servers, one silent", &silent, 150, 3);
    let mut expired = Harness::at(Route::Admin(AdminTab::Nodes));
    expired.happen(Scenario::Named("The join token expires"));
    explore("servers, token expired", &expired, 150, 3);
    explore(
        "one server",
        &Harness::with(World::first_run(), Route::Admin(AdminTab::Nodes)),
        150,
        4,
    );
    explore(
        "first-run server",
        &Harness::with(World::first_run(), Route::Node("tor-1".into())),
        150,
        3,
    );
}

#[test]
fn pressing_everything_on_a_container() {
    let mut sent = std::collections::BTreeSet::new();
    for id in [
        "shop-web-r31-0",
        "booking-api-worker-r14-0",
        "intranet-web-r8-0",
        "partner-portal-web-r1-0",
    ] {
        sent.extend(explore(id, &container(id), 200, 3).commands);
    }
    for command in ["load_series", "run_in_container"] {
        assert!(sent.contains(command), "{command} was never sent: {sent:?}");
    }
    let mut silent = container("shop-web-r31-1");
    silent
        .happen(Scenario::NodeStopsReporting("tor-2".into()))
        .wait(30);
    explore("a container on a silent server", &silent, 150, 3);
    let mut offline = container("shop-web-r31-0");
    offline.happen(Scenario::ConnectionLost).wait(2);
    explore("a container without a connection", &offline, 150, 3);
}

#[test]
fn pressing_everything_while_the_server_that_runs_havn_reboots() {
    let mut h = node("tor-1");
    h.press("Reboot").press("Reboot tor-1").wait(1);
    explore("just before it goes down", &h, 150, 4);
    h.wait(5);
    explore("while it is away", &h, 100, 3);
}

// ---- cleaning up by itself ----

#[test]
fn a_disk_that_gets_full_is_cleaned_up_by_itself() {
    let mut h = node("tor-1");
    h.happen(Scenario::Named("The disk of tor-1 is nearly full"))
        .wait(2);
    let detail = h.world.data.nodes.detail("tor-1").unwrap();
    assert!(detail.leftovers.iter().all(|left| left.items.is_empty()));
    assert!(!detail.volumes.is_empty(), "a volume holds data");
    assert!(
        h.sees("The disk was 88% full, so Havn removed 21 GiB of unused images."),
        "{}",
        h.text()
    );
    let full = h.world.data.node("tor-1").unwrap().percent_full().unwrap();
    assert!(full < 85, "{full}");

    // Its older builds went with that, and the way back to them.
    let shop = h.world.data.app("shop").unwrap();
    let refusal = shop.check_rollback(26).unwrap_err();
    assert!(refusal.message.contains("was removed to make room"));
    assert!(shop.check_rollback(30).is_ok());
    sound(&h);
}

#[test]
fn when_havn_cleans_up_is_set_on_the_page_of_the_servers() {
    let mut h = Harness::at(Route::Admin(AdminTab::Nodes));
    assert!(h.sees("once its disk is 85% full, and keeps the newest 5 builds of each app"));
    h.press("Change the numbers")
        .type_into("Clean up from (% full)", "100");
    assert!(h.sees("A whole number of percent, from 50 to 95."));
    h.press("Save");
    assert!(h.sent().is_empty());
    h.type_into("Clean up from (% full)", "90")
        .type_into("Builds kept for each app", "3")
        .press("Save")
        .wait(1);
    assert!(
        h.sees("once its disk is 90% full, and keeps the newest 3 builds of each app"),
        "{}",
        h.text()
    );
    assert!(h.ui.screens.cleaning.draft.is_none(), "the form closed");
    h.press("Clean up when a disk gets full").wait(1);
    assert!(h.sees("Havn does not clean up by itself."));
    h.happen(Scenario::Named("The disk of tor-1 is nearly full"))
        .wait(2);
    let detail = h.world.data.nodes.detail("tor-1").unwrap();
    assert!(detail.leftovers.iter().any(|left| !left.items.is_empty()));
    sound(&h);
}

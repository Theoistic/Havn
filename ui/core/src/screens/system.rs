//! Havn itself: is it safe, and is it up to date.
//!
//! Every other page manages apps. This one is about the program that runs
//! them, and it is built around one question a person can answer at a
//! glance: if the server Havn runs on died today, what would be lost?

use std::time::Duration;

use havn_types::Timestamp;

use crate::data::alerts::RuleKind;
use crate::data::cluster::Node;
use crate::data::system::{
    self, AWAY, AgentAge, BACK_UP_AFTER_UPDATE, Cmd, CopyState, MIXED, MOVE_BACKUP_AFTER_UPDATE,
    MetricsDisk, NO_RELEASE_KEY, PROVEN_AFTER_SECS, Update, agent_age, interruption,
};
use crate::data::target::parse;
use crate::data::{Command, Outcome};
use crate::kit::{
    Block, Button, Card, Chip, Dialog, Form, Meter, Notice, Page, Row, Step, StepState, Table,
    Text, Tone, facts, text,
};
use crate::route::{AdminTab, Route};
use crate::ui::{Cx, View};
use crate::{Pressure, format};

use super::target;

/// A question that is open, tied to what it was asked about so that it
/// goes away if that changes under it.
#[derive(Clone, Debug, PartialEq)]
pub enum Asking {
    /// Update to this version.
    Update(String),
    /// Change the key that was last changed at this moment.
    ChangeKey(Timestamp),
    /// Have this restored Havn take over from the old one.
    TakeOver,
}

#[derive(Clone, Debug, Default)]
pub struct State {
    pub asking: Option<Asking>,
    /// The backup target being typed, while that form is open.
    pub target: Option<target::Draft>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    Ask(Asking),
    Yes,
    No,
    CheckUpdates,
    UpdateAgent(String),
    BackUpNow,
    EditTarget,
    Target(target::Msg),
    SaveTarget,
    CancelTarget,
    ConfirmCopy,
    ForgetCopy,
}

impl From<target::Msg> for Msg {
    fn from(msg: target::Msg) -> Self {
        Msg::Target(msg)
    }
}

pub fn update(state: &mut State, msg: Msg, cx: &mut Cx) {
    match msg {
        Msg::Ask(asking) => state.asking = Some(asking),
        Msg::No => state.asking = None,
        Msg::Yes => match state.asking.take() {
            Some(Asking::Update(_)) => cx.send(Cmd::Update),
            Some(Asking::ChangeKey(_)) => cx.send(Cmd::ChangeKey),
            Some(Asking::TakeOver) => cx.send(Cmd::TakeOver),
            None => {}
        },
        Msg::CheckUpdates => cx.send(Cmd::CheckUpdates),
        Msg::UpdateAgent(node) => cx.send(Cmd::UpdateAgent { node }),
        Msg::BackUpNow => cx.send(Cmd::BackUpNow),
        Msg::EditTarget => {
            let backup = &cx.data.system.backup;
            let draft = target::Draft::of(backup.target.as_deref(), backup.account.as_ref());
            state.target = Some(draft);
        }
        Msg::Target(msg) => state.target.get_or_insert_default().update(msg),
        Msg::SaveTarget => {
            if let Some((address, login)) = state.target.get_or_insert_default().save(parse) {
                cx.send(Cmd::SetBackupTarget { address, login });
            }
        }
        Msg::CancelTarget => state.target = None,
        Msg::ConfirmCopy => cx.send(Cmd::ConfirmKeyCopy),
        Msg::ForgetCopy => cx.send(Cmd::ForgetKeyCopy),
    }
}

pub fn done(state: &mut State, command: &Command, outcome: &Outcome, _cx: &mut Cx) {
    if let Command::System(Cmd::SetBackupTarget { .. }) = command {
        match outcome {
            Ok(_) => state.target = None,
            Err(refusal) => state.target.get_or_insert_default().refuse(refusal),
        }
    }
}

/// The server Havn itself runs on.
fn home(v: &View) -> String {
    v.data
        .cluster
        .nodes
        .iter()
        .find(|node| node.control_plane)
        .map_or_else(|| "this server".to_owned(), |node| node.name.clone())
}

/// The three answers of the checklist, and whether each is a yes.
fn checklist(v: &View) -> (Vec<Step>, Vec<&'static str>) {
    let system = &v.data.system;
    let home = home(v);
    let mut lost = Vec::new();

    let backup = &system.backup;
    let (state, detail) = match (&backup.target, &backup.failing, backup.last) {
        (None, _, _) => {
            lost.push("everything Havn knows: apps, releases, people and the audit log");
            (
                StepState::Failed,
                format!(
                    "No. Nothing copies Havn's own data anywhere: it exists only on {home}. Set a backup target below."
                ),
            )
        }
        _ if system.holds_back() => {
            lost.push("what was changed on this Havn since it was restored");
            (
                StepState::Failed,
                "Not now. This Havn was restored from a backup, and makes none of its own until it takes over."
                    .to_owned(),
            )
        }
        (Some(_), Some((since, why)), last) => {
            lost.push("what changed since the last good backup");
            let last = last.map_or("There is no good backup yet.".to_owned(), |last| {
                format!("The last good one is from {}.", v.at(last))
            });
            (
                StepState::Failed,
                format!(
                    "Not right now. Backups fail since {}: {why} {last}",
                    v.at(*since)
                ),
            )
        }
        (Some(target), None, None) => {
            lost.push("everything Havn knows, until the first backup is done");
            (
                StepState::Now,
                format!(
                    "Not yet. The first backup to {target} is being made, or runs on the hour."
                ),
            )
        }
        (Some(target), None, Some(last)) => (
            StepState::Done,
            format!(
                "Yes, every hour. The last one finished at {} ({}), {}, to {target}.",
                v.at(last),
                v.ago(last),
                format::bytes(backup.size)
            ),
        ),
    };
    let mut steps = vec![Step {
        title: "Is Havn's own data backed up?".to_owned(),
        state,
        detail: Some(text(detail)),
        time: None,
    }];

    let (state, detail) = match (&backup.restore_failed, backup.restore_tested) {
        (Some((at, why)), _) => {
            lost.push("everything Havn knows, if no backup can be read back");
            (
                StepState::Failed,
                format!(
                    "No. On {} the newest backup could not be read back: {}. Havn tries again after the next backup.",
                    v.clock().stamp(*at),
                    why.trim_end_matches('.')
                ),
            )
        }
        (None, Some(tested)) => (
            StepState::Done,
            format!(
                "Yes. On {} the newest backup was unlocked with the key and read back in full. This is done every Sunday.",
                v.clock().stamp(tested)
            ),
        ),
        (None, None) => (
            StepState::Waiting,
            "Not yet. The first test runs on Sunday at 04:00, once there is a backup to test."
                .to_owned(),
        ),
    };
    steps.push(Step {
        title: "Was a restore ever tested?".to_owned(),
        state,
        detail: Some(text(detail)),
        time: None,
    });

    let (state, detail) = match system.key.copy_state(v.now()) {
        CopyState::Missing => {
            lost.push(
                "every stored secret and every backup of Havn, because nobody could unlock them",
            );
            (
                StepState::Failed,
                format!(
                    "No. The key is only on {home}. Without it nobody can read Havn's backups or the stored secrets, you included."
                ),
            )
        }
        CopyState::AskAgain(copy) => (
            StepState::Now,
            format!(
                "{} confirmed one on {}, more than a year ago. Is it still where it was put?",
                copy.by,
                v.clock().date(copy.at)
            ),
        ),
        CopyState::Confirmed(copy) => (
            StepState::Done,
            format!(
                "Yes. Confirmed by {} on {}. Havn asks again on {}.",
                copy.by,
                v.clock().date(copy.at),
                v.clock()
                    .date(copy.at.plus(Duration::from_secs(365 * 86_400)))
            ),
        ),
    };
    steps.push(Step {
        title: "Is a copy of the encryption key stored somewhere else?".to_owned(),
        state,
        detail: Some(text(detail)),
        time: None,
    });
    (steps, lost)
}

fn confirm_copy_button(v: &View) -> Option<Button> {
    let sending = v.sending(|command| matches!(command, Command::System(Cmd::ConfirmKeyCopy)));
    match v.data.system.key.copy_state(v.now()) {
        CopyState::Missing => Some(
            Button::send("I have stored a copy elsewhere", Msg::ConfirmCopy)
                .primary()
                .busy_if(sending),
        ),
        CopyState::AskAgain(_) => Some(
            Button::send("Yes, the copy is still there", Msg::ConfirmCopy)
                .primary()
                .busy_if(sending),
        ),
        CopyState::Confirmed(_) => None,
    }
}

/// That this Havn was restored from a backup and holds back, for the top of
/// the pages where a person has to know it.
fn holds_back(v: &View) -> Option<Notice> {
    let restored = v.data.system.restored.as_ref()?;
    let when = v.clock().stamp(restored.at);
    Some(Notice::new(
        Tone::Warn,
        Text::new()
            .toned(
                Tone::Warn,
                format!("This Havn was restored from a backup on {when}. "),
            )
            .and(system::HOLDS_BACK),
    ))
}

/// The same, with the way to the page where a person has it take over.
pub(super) fn held_back(v: &View) -> Option<Notice> {
    let open = Button::go("Open Havn itself", Route::Admin(AdminTab::System));
    Some(holds_back(v)?.action(open))
}

pub fn view(state: &State, domains: &super::domains::State, v: &View) -> Page {
    let system = &v.data.system;
    let home = home(v);
    let (steps, lost) = checklist(v);
    let behind = v
        .data
        .cluster
        .nodes
        .iter()
        .any(|node| agent_age(&node.agent_version, &system.version) != AgentAge::Current);
    let failed_update = system
        .last_update
        .as_ref()
        .is_some_and(|last| last.failed.is_some());
    let disk_full = system.metrics.ratio() >= MetricsDisk::ALERT_FROM;
    let all_good = lost.is_empty() && steps.iter().all(|step| step.state == StepState::Done);
    let caps = &v.data.capabilities;
    let needs_a_look = caps.save_failed
        || caps.audit_pending
        || !all_good
        || system.available.is_some()
        || behind
        || failed_update
        || disk_full;

    let mut page = super::admin_page(AdminTab::System)
        .summary("Every other page manages your apps. This one is about the Havn program itself: is it safe, and is it up to date?")
        .status(if system.update.is_running() {
            Chip::new(Tone::Info, "Updating")
        } else if needs_a_look {
            Chip::new(Tone::Warn, "Needs a look")
        } else {
            Chip::new(Tone::Good, if caps.server { "Checks passed" } else { "Safe and up to date" })
        });

    if let Some(notice) = holds_back(v) {
        let sending = v.sending(|command| matches!(command, Command::System(Cmd::TakeOver)));
        let take_over = Button::new("Take over", Msg::Ask(Asking::TakeOver)).busy_if(sending);
        page = page.notice(notice.action(take_over));
    }
    match &system.update {
        Update::Idle => {}
        Update::Downloading { to, .. } => {
            page = page.notice(Notice::new(
                Tone::Info,
                format!("Havn is fetching {to}. Nothing is interrupted yet; the restart follows in a few seconds."),
            ));
        }
        Update::Restarting { to, .. } => {
            page = page.notice(Notice::new(
                Tone::Info,
                format!("Havn is restarting into {to}. This page loses its connection and gets it back by itself. {}", interruption()),
            ));
        }
        Update::Proving { to, .. } => {
            page = page.notice(Notice::new(
                Tone::Info,
                format!("Havn runs {to} now. It stays once it has run for {PROVEN_AFTER_SECS} seconds; if it fails before that, the version before it is put back by itself."),
            ));
        }
        Update::Agents { to, node, .. } => {
            page = page.notice(Notice::new(
                Tone::Info,
                format!("Havn runs {to}. Agents follow, one server at a time: {node} is being updated now. Its containers keep running."),
            ));
        }
    }

    let verdict = if all_good {
        Notice::new(
            Tone::Good,
            Text::new()
                .toned(Tone::Good, "Nothing would be lost for good. ")
                .and("Havn could be rebuilt on a new server from the backup and the key copy, with at most an hour of changes missing."),
        )
    } else if lost.is_empty() {
        Notice::new(
            Tone::Warn,
            "Probably nothing would be lost, but not everything above is confirmed.",
        )
    } else {
        Notice::new(
            Tone::Bad,
            Text::new()
                .toned(
                    Tone::Bad,
                    format!("If {home} died today, this would be lost: "),
                )
                .and(format!("{}.", lost.join("; "))),
        )
    };
    let mut check = Card::new(format!("If the server that runs Havn ({home}) died today"))
        .with(steps)
        .with(verdict);
    if let Some(button) = confirm_copy_button(v) {
        check = check.with(copy_the_key(v)).with(vec![button]);
    }

    if caps.server {
        let saved = if !caps.persistent {
            text("Memory only")
        } else {
            caps.last_saved
                .map_or_else(|| text("No save recorded yet"), |at| text(v.at(at)))
        };
        page = page.with(Card::new("Server status").with(facts([
            ("Last successful save", saved),
            (
                "Audit entries waiting",
                text(caps.audit_backlog.to_string()),
            ),
            (
                "Reverse proxy",
                text(if caps.proxy { "Enabled" } else { "Off" }),
            ),
            (
                "HTTP readiness checks",
                text(if caps.http_probes {
                    "Enabled"
                } else {
                    "Unavailable"
                }),
            ),
        ])));
    }
    page = page.with(super::domains::own_addresses(domains, v));
    let mut side = vec![key(v)];
    // A server does not measure this disk yet, and says nothing about it.
    if system.metrics.total_gib > 0.0 {
        side.push(metrics(v));
    }
    page.with(check)
        .with(Block::Columns {
            wide: vec![versions(v), own_data(state, v), rebuilding(v)],
            side,
        })
        .dialog(dialog(state, v).or_else(|| super::domains::own_dialog(domains, v)))
}

/// How to take a copy of the key off the server: it never travels through
/// the web UI.
fn copy_the_key(v: &View) -> Block {
    let installation = &v.data.system.installation;
    Block::Code(format!(
        "# on {}, then move the file to a safe or a password manager\nhavn key:export --data-dir \"{}\" > havn-recovery-key.txt",
        home(v),
        installation.data_dir
    ))
}

/// Why what must not run beside Havn's own backup has to wait, if it has.
fn no_backup_runs(v: &View) -> Option<String> {
    let refusal = v.data.system.no_backup_runs().err();
    refusal.map(|refusal| refusal.message)
}

fn agent_row(node: &Node, v: &View) -> Row {
    let system = &v.data.system;
    let age = agent_age(&node.agent_version, &system.version);
    let refused = system.refused_agents.contains(&node.name);
    let updating = system
        .agent_updates
        .iter()
        .any(|(name, _)| *name == node.name)
        || matches!(&system.update, Update::Agents { node: current, .. } if *current == node.name);
    let sending = v.sending(|command| matches!(command, Command::System(Cmd::UpdateAgent { node: n }) if *n == node.name));

    let state = if updating {
        Text::new().toned(Tone::Info, "updating; its containers keep running")
    } else if refused {
        Text::new().toned(
            Tone::Bad,
            "too old: Havn refuses what it reports until it is updated",
        )
    } else if !node.state.is_reporting() {
        Text::new().toned(
            Tone::Warn,
            match age {
                AgentAge::Current => "not reporting",
                AgentAge::Behind | AgentAge::TooOld => "not reporting, and behind",
            },
        )
    } else {
        match age {
            AgentAge::Current => text("up to date"),
            AgentAge::Behind => Text::new().toned(Tone::Warn, "behind, still works"),
            AgentAge::TooOld => Text::new().toned(Tone::Bad, "too old"),
        }
    };
    let action = if age == AgentAge::Current {
        Vec::new()
    } else {
        vec![
            Button::send("Update agent", Msg::UpdateAgent(node.name.clone()))
                .busy_if(sending || updating)
                .unless(
                    v.data.capabilities.server,
                    format!("Run the installer of {} on {}. Havn does not update the agents of other servers.", system.version, node.name),
                )
                .unless(system.update.is_running(), "Havn itself is updating, and brings every agent along.")
                .unless(
                    !node.state.is_reporting() && !refused,
                    format!("{} is not reporting, so Havn cannot reach its agent. Run the installer of {} on the server itself.", node.name, system.version),
                ),
        ]
    };
    Row::new(node.name.clone())
        .cell(format!("Agent on {}", node.name))
        .cell(Text::new().mono(node.agent_version.clone()))
        .cell(state)
        .cell(action)
}

/// On a server the agent is no program of its own.
const AGENT_WITHIN: &str = "The agent on this server is part of Havn, so it is updated with it.";

/// What happens to the version before when the new one fails.
const PUT_BACK: &str = "is put back by itself, with what Havn knew before the update, and this page says why. That takes some minutes if the new version hangs rather than stops.";

/// What becomes of the agents when Havn is updated on a server: it brings
/// along none but its own.
fn agents_on_a_server(v: &View) -> String {
    if v.data.cluster.nodes.len() < 2 {
        return AGENT_WITHIN.to_owned();
    }
    format!(
        "{AGENT_WITHIN} Those of the other servers are not: run the installer of the new version on each, after Havn. Its containers go on meanwhile. {MIXED}"
    )
}

/// What an update does, or how it is done by hand where Havn cannot do it.
fn about_updates(v: &View) -> Block {
    if let Some(refused) = v.data.system.update_refused() {
        return facts([("By hand", refused), ("Agents", agents_on_a_server(v))]);
    }
    let fails = ("If it fails", format!("The version before {PUT_BACK}"));
    if v.data.capabilities.server {
        return facts([
            ("During an update", interruption()),
            fails,
            ("Agents", agents_on_a_server(v)),
        ]);
    }
    facts([
        (
            "During an update",
            format!(
                "{} Agents are updated after Havn, one server at a time.",
                interruption()
            ),
        ),
        fails,
        ("Mixed versions", MIXED.to_owned()),
    ])
}

fn versions(v: &View) -> Block {
    let system = &v.data.system;
    let home = home(v);
    let plane = match &system.update {
        Update::Idle => text(format!("running since {}", v.at(system.running_since))),
        Update::Downloading { to, .. } => Text::new().toned(Tone::Info, format!("fetching {to}")),
        Update::Restarting { to, .. } => Text::new().toned(
            Tone::Info,
            format!("restarting into {to}: away for about 20 seconds"),
        ),
        Update::Proving { .. } | Update::Agents { .. } => {
            text(format!("updated at {}", v.at(system.running_since)))
        }
    };
    let mut rows = vec![
        Row::new("havn")
            .cell(format!("Havn, on {home}"))
            .cell(Text::new().mono(system.version.clone()))
            .cell(plane)
            .cell(Vec::<Button>::new()),
    ];
    rows.extend(v.data.cluster.nodes.iter().map(|node| agent_row(node, v)));

    let checking = v.sending(|command| matches!(command, Command::System(Cmd::CheckUpdates)));
    let starting = v.sending(|command| matches!(command, Command::System(Cmd::Update)));
    let refused = system.update_refused();
    let blocked = || system.update_blocked(&v.data.deploys);
    let card = Card::new("Version and updates");
    let mut card = match (&system.available, system.update.is_running()) {
        _ if !system.connected.release_feed => {
            card.aside(Text::new().muted(format!("Havn cannot look for updates: {NO_RELEASE_KEY}")))
        }
        (_, true) => card.aside(Text::new().toned(Tone::Info, "An update is running")),
        (Some(available), false) => card
            .aside(Text::new().toned(Tone::Warn, system.newest()))
            .action(
                Button::new(
                    format!("Update to {}", available.version),
                    Msg::Ask(Asking::Update(available.version.clone())),
                )
                .primary()
                .busy_if(starting)
                .blocked_by(refused.or_else(blocked)),
            ),
        (None, false) => card
            .aside(match (&system.check_failed, system.checked) {
                (Some(_), _) => {
                    Text::new().toned(Tone::Warn, "The last look for updates got no answer")
                }
                (None, Some(at)) => {
                    Text::new().muted(format!("Up to date. Checked {}.", v.ago(at)))
                }
                (None, None) => Text::new().muted("Not checked yet"),
            })
            .action(
                Button::send("Check for updates", Msg::CheckUpdates)
                    .busy_if(checking || system.checking),
            ),
    };
    if let Some(why) = &system.check_failed {
        card = card.with(Notice::new(
            Tone::Warn,
            format!("Havn could not look for updates: {why} It tries again within the hour."),
        ));
    }

    if let (Some(last), false) = (&system.last_update, system.update.is_running()) {
        card = card.with(match &last.failed {
            Some(why) => Notice::new(
                Tone::Bad,
                Text::new()
                    .toned(
                        Tone::Bad,
                        format!(
                            "The update to {} at {} was not completed. ",
                            last.to,
                            v.at(last.at)
                        ),
                    )
                    .and(why.clone()),
            ),
            None => Notice::new(
                Tone::Good,
                format!(
                    "Updated to {} at {}, started by {}.",
                    last.to,
                    v.at(last.at),
                    last.by
                ),
            ),
        });
        for (node, why) in &last.skipped {
            card = card.with(Notice::new(
                Tone::Warn,
                format!("{node} {why}. Update its agent once it is back, or it will be refused once it is too old."),
            ));
        }
    }

    card.with(Table::new(["Part", "Version", "State", ""]).rows(rows))
        .with(about_updates(v))
        .into()
}

/// What a person may think is in Havn's own backup, and whether it is.
fn left_out(v: &View) -> &'static str {
    let databases = &v.data.databases;
    match (v.data.capabilities.server, &databases.account) {
        (true, None) => {
            "Database backups are in that folder too and are copied along. The databases themselves, what volumes and buckets hold and the code pushed to Havn are not: backups of volumes and copies of buckets have a target of their own, under Databases."
        }
        (true, Some(_)) => {
            "Not in it: databases and what volumes and buckets hold, whose copies have a target of their own, under Databases, and the code pushed to Havn."
        }
        // In the simulation nothing of an app's is in that folder.
        (false, _) => "Not your apps' data: that is under Databases.",
    }
}

fn own_data(state: &State, v: &View) -> Block {
    let system = &v.data.system;
    let backup = &system.backup;
    let home = home(v);
    let running = backup.running_since.is_some();
    let sending = v.sending(|command| matches!(command, Command::System(Cmd::BackUpNow)));
    let saving =
        v.sending(|command| matches!(command, Command::System(Cmd::SetBackupTarget { .. })));

    let mut rows = vec![
        (
            "What it is",
            Text::new()
                .and("Apps, releases, variables, people and the audit log: the folder ")
                .mono(system.installation.data_dir.clone())
                .and(format!(
                    " on {home}, {}. {}",
                    format::bytes(backup.data),
                    left_out(v)
                )),
        ),
        (
            "Backed up to",
            match &backup.target {
                Some(target) => Text::new()
                    .mono(target.clone())
                    .and(if system.holds_back() {
                        ", once this Havn has taken over"
                    } else {
                        ", every hour on the hour"
                    }),
                None => Text::new().toned(Tone::Bad, "Nowhere yet"),
            },
        ),
        (
            "Last backup",
            match (running, backup.last) {
                (true, _) => Text::new().toned(Tone::Info, "running now"),
                (false, Some(last)) => text(format!(
                    "{} ({}), {}",
                    v.at(last),
                    v.ago(last),
                    format::bytes(backup.size)
                )),
                (false, None) => Text::new().muted("none yet"),
            },
        ),
    ];
    if let Some(account) = &backup.account {
        rows.insert(2, ("Way in", target::way_in(account)));
    }
    let mut card = Card::new("Havn's own data").with(facts(rows));
    if let Some((since, why)) = &backup.failing {
        let rule = v.data.alerts.rule(RuleKind::BackupFailing);
        let alert = if rule.is_some_and(|rule| rule.on) {
            ", and an alert is raised"
        } else {
            ""
        };
        card = card.with(Notice::new(
            Tone::Bad,
            Text::new()
                .toned(Tone::Bad, format!("Backups fail since {}. ", v.at(*since)))
                .and(format!("{why} Havn tries again every hour{alert}.")),
        ));
    }

    let editing = state.target.is_some() || backup.target.is_none();
    if editing {
        card = card.with(Form {
            fields: state.target.clone().unwrap_or_default().fields::<Msg>(
                parse,
                "/mnt/backups/havn",
                "A folder on another disk or on a network share mounted on this server, S3 storage such as s3://backups/havn, or an SFTP server such as sftp://nas.example.com/havn. A folder on this server's own disk dies with it. Backups are locked with the encryption key before they leave.",
            ),
            submit: Button::send("Save target", Msg::SaveTarget).primary().busy_if(saving)
                .unless(system.update.is_running(), MOVE_BACKUP_AFTER_UPDATE),
            cancel: backup.target.is_some().then(|| Button::new("Cancel", Msg::CancelTarget).quiet()),
            note: None,
        });
    }
    let mut buttons = vec![
        Button::send("Back up now", Msg::BackUpNow)
            .busy_if(running || sending)
            .unless(
                backup.target.is_none(),
                "There is nowhere to back up to yet. Set a backup target first.",
            )
            .unless(system.holds_back(), system::HELD_BACK)
            .unless(system.update.is_running(), BACK_UP_AFTER_UPDATE),
    ];
    if !editing {
        buttons.push(Button::new("Change where it goes", Msg::EditTarget).quiet());
    }
    card.with(buttons).into()
}

/// The command that brings Havn back from its backup target, with the program
/// from the archive: the installer starts Havn, and nothing is ever restored
/// over one that was started.
fn restore_command(system: &system::Data) -> String {
    let backup = &system.backup;
    let target = backup.target.as_deref().unwrap_or("/mnt/backups/havn");
    let data_dir = &system.installation.data_dir;
    let mut command = format!(
        "./havn restore --from {target} --key ./havn-recovery-key.txt --data-dir \"{data_dir}\""
    );
    if let Some(account) = &backup.account {
        let options = [
            ("user", Some(&account.user)),
            ("endpoint", Some(&account.endpoint)),
            ("region", Some(&account.region)),
            ("host-key", account.host_key.as_ref()),
        ];
        for (option, value) in options {
            if let Some(value) = value.filter(|value| !value.is_empty()) {
                command.push_str(&format!(" --{option} {value}"));
            }
        }
    }
    command
}

fn rebuilding(v: &View) -> Block {
    let system = &v.data.system;
    let backup = &system.backup;
    let mut card = Card::new("Rebuilding on a new server");
    if backup.target.is_none() || backup.last.is_none() {
        card = card.with(Notice::new(
            Tone::Warn,
            "There is no backup to rebuild from yet.",
        ));
    }
    card = card
        .with(text("Unpack the archive of Havn on the new server and put the copy of the key beside it. Before you install Havn, run this in that folder as root:"))
        .with(Block::Code(restore_command(system)));
    if backup.account.is_some() {
        card = card.with(
            Text::new()
                .and("Put the secret for it into the environment as ")
                .mono("HAVN_TARGET_SECRET")
                .and(", or into a file given with ")
                .mono("--secret-file")
                .and("."),
        );
    }
    if v.data.capabilities.server {
        if v.data.cluster.nodes.len() > 1 {
            card = card.with(text(format!(
                "The other servers connect to the new one by themselves once {} leads there. Their apps never stopped, and their databases are where they were.",
                v.data.system.installation.url
            )));
        }
        return card
            .with(text("Then install Havn, with the same --url and --apps as before: ./install.sh starts it. Restore each database and volume that was on the lost server from one of its backups. What changed after the backup is missing."))
            .with(Notice::new(Tone::Warn, system::HOLDS_BACK))
            .into();
    }
    card.with(facts([
            ("It needs", "The copy of the encryption key, and access to the backup target. Nothing from the old server."),
            (
                "Comes back by itself",
                "The agents on the other servers find the new Havn and reconnect. Their apps never stopped, and each agent kept its last hour of metrics to hand over.",
            ),
            (
                "Does not come back",
                "What changed after the last backup: at most an hour of changes to apps, people and the audit log. Containers that ran on the lost server are started elsewhere, if they fit.",
            ),
        ]))
        .into()
}

fn key(v: &View) -> Block {
    let system = &v.data.system;
    let home = home(v);
    let copy = system.key.copy_state(v.now());
    let forgetting = v.sending(|command| matches!(command, Command::System(Cmd::ForgetKeyCopy)));
    let changing = v.sending(|command| matches!(command, Command::System(Cmd::ChangeKey)));

    let mut rows = vec![
        (
            "What it locks",
            text(
                "Every stored secret, and Havn's own backups. Database backups are plain files, not locked with it.",
            ),
        ),
        (
            "Kept in",
            Text::new()
                .mono(system.key.path.clone())
                .and(format!(" on {home}")),
        ),
        (
            "Copy elsewhere",
            match &copy {
                CopyState::Missing => Text::new().toned(Tone::Bad, "Nobody has confirmed one"),
                CopyState::AskAgain(c) => Text::new().toned(
                    Tone::Warn,
                    format!(
                        "Confirmed by {} on {}, over a year ago",
                        c.by,
                        v.clock().date(c.at)
                    ),
                ),
                CopyState::Confirmed(c) => {
                    text(format!("Confirmed by {} on {}", c.by, v.clock().date(c.at)))
                }
            },
        ),
        ("Last changed", text(v.at(system.key.changed))),
    ];
    if system.key.earlier_kept > 0 {
        rows.push((
            "Earlier keys",
            text(format!(
                "{} kept by Havn, so backups made with them can still be opened.",
                system.key.earlier_kept
            )),
        ));
    }
    let mut buttons = Vec::new();
    if copy != CopyState::Missing {
        buttons.push(
            Button::send("That copy is lost or out of date", Msg::ForgetCopy)
                .quiet()
                .busy_if(forgetting),
        );
    }
    buttons.push(
        Button::new(
            "Change the key",
            Msg::Ask(Asking::ChangeKey(system.key.changed)),
        )
        .busy_if(changing)
        .unless(
            system.update.is_running(),
            "Havn is updating. Change the key once it is done.",
        )
        .blocked_by(no_backup_runs(v)),
    );
    Card::new("Encryption key")
        .tone(if copy == CopyState::Missing {
            Tone::Bad
        } else {
            Tone::Plain
        })
        .with(facts(rows))
        .with(text("To copy it off the server:"))
        .with(copy_the_key(v))
        .with(buttons)
        .into()
}

fn metrics(v: &View) -> Block {
    let disk = &v.data.system.metrics;
    let ratio = disk.ratio();
    // How the space divides between the four resolutions.
    let tiers = [
        ("Every second", "1 hour", 0.08),
        ("Every 10 seconds", "7 days", 0.27),
        ("Every minute", "90 days", 0.40),
        ("Every hour", "13 months", 0.25),
    ];
    let mut card = Card::new("Disk used by metrics").with(Block::Meter(Meter {
        ratio,
        label: format!("{:.0} of {:.0} GiB", disk.used_gib, disk.total_gib),
        tone: Pressure::of(Some(ratio)).tone(),
    }));
    if ratio >= MetricsDisk::TRIM_FROM {
        card = card.with(Notice::new(
            Tone::Bad,
            "The disk is at its limit. Havn is deleting the oldest per-second data to stay under it. Recording goes on, and coarser data is not touched.",
        ));
    } else if ratio >= MetricsDisk::ALERT_FROM {
        card = card.with(Notice::new(
            Tone::Warn,
            "Over 90% full. At 95% Havn starts deleting the oldest per-second data. Recording never stops.",
        ));
    }
    card.with(
        Table::new(["Measured", "Kept for", "Uses"]).numbers(&[2]).rows(tiers.map(|(every, kept, share)| {
            Row::new(every)
                .cell(every)
                .cell(kept)
                .cell(format!("{:.0} GiB", disk.used_gib * share))
        })),
    )
    .with(facts([(
        "When it fills",
        "The oldest and finest data goes first, so a chart from last month loses detail before it loses days. Nothing ever stops being recorded.",
    )]))
    .into()
}

fn dialog(state: &State, v: &View) -> Option<Dialog> {
    let system = &v.data.system;
    match state.asking.as_ref()? {
        Asking::Update(version) => {
            // Asked about a version that is no longer on offer: no question.
            let available = system
                .available
                .as_ref()
                .filter(|available| available.version == *version)?;
            if system.update.is_running() {
                return None;
            }
            let mut agents = Vec::new();
            let mut body = Vec::new();
            for node in &v.data.cluster.nodes {
                let age = agent_age(&node.agent_version, &available.version);
                if age == AgentAge::Current {
                    continue;
                }
                if v.data.capabilities.server {
                    if !node.control_plane && age == AgentAge::TooOld {
                        body.push(Block::Note(Notice::new(
                            Tone::Warn,
                            format!(
                                "{} will be too old: Havn refuses its agent after this update, and cannot reach what runs there, until you run the installer of {} on it.",
                                node.name, available.version
                            ),
                        )));
                    }
                } else if node.state.is_reporting() || system.refused_agents.contains(&node.name) {
                    agents.push(node.name.clone());
                } else {
                    body.push(Block::Note(Notice::new(
                        Tone::Warn,
                        format!(
                            "{} is not reporting, so its agent cannot be updated now. After this update it is {}",
                            node.name,
                            if age == AgentAge::TooOld {
                                "too old, and Havn refuses what it reports until its agent is updated on the server itself."
                            } else {
                                "behind, and still works."
                            }
                        ),
                    )));
                }
            }
            body.insert(
                0,
                facts([
                    (
                        "Away for about 20 seconds",
                        text(format!("{}, while Havn restarts. This page says the connection is lost, and gets it back by itself.", format::capitalised(AWAY))),
                    ),
                    ("Keeps running", text("Every container, of apps and of databases.")),
                    (
                        "Agents",
                        if v.data.capabilities.server {
                            text(agents_on_a_server(v))
                        } else if agents.is_empty() {
                            text("None to update.")
                        } else {
                            text(format!("Updated after Havn, one server at a time: {}.", agents.join(", ")))
                        },
                    ),
                    (
                        "If it fails",
                        text(format!("{} {PUT_BACK}", system.version)),
                    ),
                ]),
            );
            Some(Dialog {
                title: format!(
                    "Update Havn from {} to {}?",
                    system.version, available.version
                ),
                body,
                confirm: Button::send("Update now", Msg::Yes)
                    .danger()
                    .blocked_by(system.update_blocked(&v.data.deploys)),
                cancel: Button::new("Not now", Msg::No),
            })
        }
        Asking::TakeOver => {
            // Someone else may have had it take over meanwhile.
            let restored = system.restored.as_ref()?;
            Some(Dialog {
                title: "Have this Havn take over?".to_owned(),
                body: vec![facts([
                    (
                        "The old Havn",
                        "It has to be off for good, and must not start again when its server does. Two that use the same backup targets overwrite and delete each other's backups.".to_owned(),
                    ),
                    (
                        "Your apps' data",
                        "Bring back what databases, volumes and buckets held first. What they hold here is what is backed up from then on, and old backups are deleted after their time.".to_owned(),
                    ),
                    (
                        "Then",
                        "Backups that wait are copied at once, Havn's own data is backed up every hour again, and the nightly work starts with the next night. This Havn cannot be made to hold back again.".to_owned(),
                    ),
                    ("Restored from", restored.from.clone()),
                ])],
                confirm: Button::send("Take over", Msg::Yes).danger(),
                cancel: Button::new("Not yet", Msg::No),
            })
        }
        Asking::ChangeKey(changed) => {
            // Someone else changed the key meanwhile: the question is moot.
            if *changed != system.key.changed {
                return None;
            }
            Some(Dialog {
                title: "Change the encryption key?".to_owned(),
                body: vec![facts([
                    (
                        "Changes",
                        text("Every stored secret is locked again with a new key. It takes a few seconds and restarts nothing."),
                    ),
                    (
                        "Kept",
                        text("The current key, by Havn, so backups made with it can still be restored."),
                    ),
                    (
                        "No longer enough",
                        Text::new()
                            .toned(Tone::Warn, "The copy stored elsewhere. ")
                            .and("It opens nothing made from now on. The checklist goes back to \"no\" until a copy of the new key is stored and confirmed."),
                    ),
                ])],
                confirm: Button::send("Change the key", Msg::Yes).danger(),
                cancel: Button::new("Keep the key", Msg::No),
            })
        }
    }
}

//! Deploys: starting one, following it, and going back.

use havn_ui_contract::clock::iso;
use havn_ui_contract::data::deploys::scan::Scan;
use havn_ui_contract::data::deploys::{Deploy, DeployState, LogEntry, Source, Step, StepProgress};
use havn_ui_contract::data::{Receipt, apps};
use serde::Serialize;

use super::super::answer::{Answer, Cuts, Reply, short};
use super::super::args::{Kind, Param};
use super::{APP, Call, Effect, REASON, Run, Tool};

const MOST_LINES: usize = 200;
const MOST_CHANGES: usize = 50;
const MOST_FINDINGS: usize = 50;

pub(super) const GET: Tool = Tool {
    name: "get_deploy",
    title: "Look at one deploy",
    says: "One deploy with its state, its steps and the newest lines of its log. A deploy that is queued or running goes on by itself: ask again after some seconds until \"ended\" is there. When a rule wants a second admin to approve it, its state says so. When a rule has images scanned, \"scan\" has what was found in its image, the worst first; what stops a deploy is in its state.",
    params: &[Param::needed(
        "deploy",
        Kind::Number(1..=u32::MAX),
        "The deploy's number, as deploy and get_app give it.",
    )],
    effect: Effect::Reads,
    run: Run::AtOnce(get),
};

pub(super) const DEPLOY: Tool = Tool {
    name: "deploy",
    title: "Deploy an app",
    says: "Deploys an app: a new release starts beside the live one and takes over once it is healthy; if it does not get healthy, the live one stays. An app that is set to stop the old containers first answers nobody meanwhile. With image, that image is deployed and stays the app's source from then on, also when it was a Git repository before. Without it, the source the app is set up with is deployed again: its image, or the newest commit of its Git branch.",
    params: &[
        APP,
        Param::optional(
            "image",
            Kind::Text,
            "The image to deploy, with its tag or digest, such as ghcr.io/acme/shop:4.2.",
        ),
    ],
    effect: Effect::Changes,
    run: Run::AtOnce(deploy),
};

pub(super) const ROLL_BACK: Tool = Tool {
    name: "roll_back",
    title: "Roll back an app",
    says: "Goes back to an earlier release of an app, as a new deploy. Only a release that was live once can be gone back to; get_app lists them. Waits for a person to approve it.",
    params: &[
        APP,
        Param::needed(
            "release",
            Kind::Number(1..=u32::MAX),
            "The version of the release to go back to: 3 for v3.",
        ),
        REASON,
    ],
    effect: Effect::Interrupts,
    run: Run::AtOnce(roll_back),
};

fn deploy(call: &Call<'_>) -> Reply {
    let known = call.see().work.setup(call.app());
    let mut setup = known.clone();
    let image = call.args.text("image");
    if !image.is_empty() {
        setup.source = Source::Image;
        image.clone_into(&mut setup.image);
    }
    let commands = setup.to_deploy(&known).map_err(|refusal| refusal.message)?;
    let mut started = Receipt::silent();
    for command in commands {
        let receipt = call.send(command).map_err(|why| match started.deploy {
            Some(id) => format!(
                "Deploy {id} started, but its image was not kept as the app's source: {why}"
            ),
            None => why,
        })?;
        if receipt.deploy.is_some() {
            started = receipt;
        }
    }
    // Somebody may count on new commits being deployed.
    if !image.is_empty()
        && known.source.builds()
        && let Some(note) = &mut started.note
    {
        note.push_str(&format!(
            " Until now {} was set up to deploy {}. From now on it is set up for this image.",
            known.app,
            known.source_line()
        ));
    }
    call.became(started, "Deploying.")
}

fn roll_back(call: &Call<'_>) -> Reply {
    let to = call.args.number("release", 0);
    let app = call.app().to_owned();
    call.ask(apps::Cmd::Rollback { app, to }, |_, app| {
        app.check_rollback(to)
    })
}

/// A deploy in a list.
#[derive(Serialize)]
pub(super) struct DeployLine<'a> {
    deploy: u32,
    app: &'a str,
    release: u32,
    state: String,
    source: String,
    by: &'a str,
    started: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    ended: Option<String>,
}

#[derive(Serialize)]
struct Detail<'a> {
    #[serde(flatten)]
    line: DeployLine<'a>,
    /// The version that serves until this one does.
    live_before: Option<u32>,
    share_of_traffic: String,
    changes: Vec<String>,
    steps: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    scan: Option<Scanned>,
    log: Vec<String>,
}

/// What a scan found in the image of the deploy.
#[derive(Serialize)]
struct Scanned {
    at: String,
    found: String,
    findings: Vec<String>,
}

impl Scanned {
    fn of(scan: &Scan, cuts: &mut Cuts) -> Self {
        let findings = scan.result.iter().flat_map(|found| &found.worst);
        Self {
            at: iso(scan.at),
            found: short(&scan.summary()),
            findings: cuts.first(
                "findings",
                findings.map(|finding| short(&finding.line())),
                MOST_FINDINGS,
            ),
        }
    }
}

fn get(call: &Call<'_>) -> Reply {
    let data = call.see();
    let id = call.args.number("deploy", 0);
    let deploy = match data.known_deploy(id) {
        Ok(deploy) => deploy,
        Err(refusal) => {
            call.check_shown(&data, &format!("deploy {id} of that"))?;
            return Err(refusal.message);
        }
    };
    let mut cuts = Cuts::default();
    let detail = Detail {
        line: about(deploy),
        live_before: deploy.from,
        share_of_traffic: format!("{} %", deploy.traffic),
        changes: cuts.first(
            "changes",
            deploy.changes.iter().map(|change| short(change)),
            MOST_CHANGES,
        ),
        steps: deploy.steps.iter().map(step).collect(),
        scan: (data.scan_of(id)).map(|scan| Scanned::of(scan, &mut cuts)),
        log: cuts.last("log", deploy.log.iter().map(line), MOST_LINES),
    };
    Answer::new(&data, detail)
        .outside(
            "source, changes, findings and log, and why a deploy failed, hold what the build, the image and the app wrote",
        )
        .cut(cuts)
        .reply()
}

pub(super) fn about(deploy: &Deploy) -> DeployLine<'_> {
    DeployLine {
        deploy: deploy.id,
        app: &deploy.app,
        release: deploy.release,
        state: match &deploy.state {
            DeployState::Queued => "queued behind another deploy of the app".to_owned(),
            DeployState::Running => "running".to_owned(),
            DeployState::WaitingForApproval => {
                "waiting for a second admin to approve it".to_owned()
            }
            DeployState::Succeeded => "succeeded".to_owned(),
            DeployState::Failed { reason } => format!("failed: {}", short(reason)),
            DeployState::Cancelled { by } => format!("cancelled by {by}"),
            DeployState::Denied { by } => format!("denied by {by}"),
        },
        source: short(&deploy.source),
        by: &deploy.by,
        started: iso(deploy.started),
        ended: deploy.ended.map(iso),
    }
}

/// `Build the image: done. 12 s, from the cache`.
fn step(step: &Step) -> String {
    let progress = match step.progress {
        StepProgress::Waiting => "waiting",
        StepProgress::Running => "running",
        StepProgress::Done => "done",
        StepProgress::Failed => "failed",
        StepProgress::Skipped => "skipped",
    };
    let detail = short(&step.detail);
    let detail = detail.trim_end();
    if detail.is_empty() {
        format!("{}: {progress}", step.kind.label())
    } else {
        format!("{}: {progress}. {detail}", step.kind.label())
    }
}

fn line(entry: &LogEntry) -> String {
    format!("{} {}", iso(entry.at), short(&entry.text))
}

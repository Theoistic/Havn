//! What an agent can do, a tool each. A tool says what it is for and what
//! it takes, and ends in a command the engine decides about or in the state
//! the agent's token is shown: it knows no other way in.

mod apps;
mod databases;
mod deploys;
mod logs;
mod overview;
mod requests;
mod servers;
mod variables;
mod volumes;

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use havn_engine::{Actor, Admission, Engine};
use havn_ui_contract::data::admin::Scope;
use havn_ui_contract::data::apps::{App, no_app};
use havn_ui_contract::data::deploys::DeployState;
use havn_ui_contract::data::{Command, Receipt, Refusal, Snapshot};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::OwnedMutexGuard;
use tokio::time::{Instant, timeout_at};

use super::agents::Agents;
use super::answer::{Answer, Reply};
use super::args::{Args, Kind, Param, schema};
use super::protocol::{Fault, Fields, fields};

/// Every tool, in the order a client lists them.
static ALL: [Tool; 27] = [
    apps::LIST,
    apps::GET,
    logs::READ,
    deploys::GET,
    deploys::DEPLOY,
    deploys::ROLL_BACK,
    apps::SCALE,
    apps::RESTART,
    apps::STOP,
    apps::START,
    variables::LIST,
    variables::SET,
    variables::RELEASE,
    volumes::BACK_UP,
    databases::LIST,
    databases::BACK_UP,
    databases::QUERY,
    databases::CHECK_UPGRADE,
    databases::UPGRADE,
    overview::PROBLEMS,
    overview::SERVERS,
    servers::CLOSE,
    servers::OPEN,
    servers::EMPTY,
    servers::REMOVE,
    servers::GIVE_UP,
    requests::LIST,
];

struct Tool {
    name: &'static str,
    title: &'static str,
    /// For the agent, which goes by nothing else.
    says: &'static str,
    params: &'static [Param],
    effect: Effect,
    run: Run,
}

/// What calling a tool does, for a client that asks its person first.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Effect {
    /// Only looks.
    Reads,
    /// Changes something, and takes nothing away.
    Changes,
    /// Takes something away that serves now. A person approves it in Havn.
    Interrupts,
}

enum Run {
    AtOnce(fn(&Call<'_>) -> Reply),
    /// Its answer takes a moment to come.
    Waits(for<'a> fn(&'a Call<'a>) -> Pin<Box<dyn Future<Output = Reply> + Send + 'a>>),
}

const APP: Param = Param::needed("app", Kind::Text, "The app's name, as list_apps gives it.");
const REASON: Param = Param::needed(
    "reason",
    Kind::Text,
    "Why, in a sentence or two, for the person who decides.",
);

/// How long an agent is kept waiting at most. Many clients, and Havn's own
/// proxy, give up after a minute.
const PATIENCE: Duration = Duration::from_secs(50);

/// One call of a tool: who calls, with what.
struct Call<'a> {
    engine: &'a Engine,
    actor: &'a Actor,
    agents: &'a Agents,
    args: Args,
    /// When it has to be answered, one way or the other.
    until: Instant,
}

impl Call<'_> {
    fn app(&self) -> &str {
        self.args.text(APP.name)
    }

    /// The state as this token is shown it.
    fn see(&self) -> Snapshot {
        self.engine.view(self.actor).1
    }

    /// Waits for the turn of a question that Havn keeps one answer to for
    /// each caller, but no longer than the agent waits.
    async fn turn(&self) -> Result<OwnedMutexGuard<()>, String> {
        match timeout_at(self.until, self.agents.turn(&self.actor.name)).await {
            Ok(turn) if Instant::now() < self.until => Ok(turn),
            _ => Err(format!(
                "This was not started: for {} seconds another question of this token waited for its answer. Ask again when that one is answered.",
                PATIENCE.as_secs()
            )),
        }
    }

    /// Sends one command, checked as every other from a token.
    fn send(&self, command: impl Into<Command>) -> Result<Receipt, String> {
        let reason = Some(self.args.text(REASON.name));
        let command = command.into();
        let outcome = match self.engine.admit(self.actor, &command) {
            Admission::Go => self.engine.execute(self.actor, command),
            Admission::Deny(refusal) => self.engine.deny(self.actor, &command, refusal),
            Admission::Hold => self.engine.hold(self.actor, command, reason),
        };
        outcome.map_err(|refusal| refusal.message)
    }

    /// Sends one command and answers with what became of it. `done` is said
    /// when Havn has nothing to add itself.
    fn order(&self, command: impl Into<Command>, done: &str) -> Reply {
        let receipt = self.send(command)?;
        self.became(receipt, done)
    }

    /// Asks a person for `command`, which is about the app the call names.
    /// `check` is as for [`Call::ask_if`].
    fn ask(
        &self,
        command: impl Into<Command>,
        check: impl FnOnce(&Snapshot, &App) -> Result<(), Refusal>,
    ) -> Reply {
        self.ask_if(command, |data| {
            let app = self.known_app(data)?;
            check(data, app).map_err(|refusal| refusal.message)
        })
    }

    /// Asks a person for `command`. What could not be done anyway, as `check`
    /// finds, is refused at once: a person need not decide about that.
    fn ask_if(
        &self,
        command: impl Into<Command>,
        check: impl FnOnce(&Snapshot) -> Result<(), String>,
    ) -> Reply {
        let command = command.into();
        // What the token may not do is refused by that rule, on record.
        if self.engine.admit(self.actor, &command) == Admission::Hold {
            check(&self.see())?;
        }
        self.order(command, "Done.")
    }

    fn became(&self, receipt: Receipt, done: &str) -> Reply {
        let data = self.see();
        let deploy = receipt.deploy.and_then(|id| data.known_deploy(id).ok());
        let approval = deploy.is_some_and(|deploy| deploy.state == DeployState::WaitingForApproval);
        let waits = receipt.held.is_some() || approval;
        let next = if receipt.held.is_some() {
            Some(
                "Tell your user. A person decides in Havn, under Admin, People. list_requests says what was decided.",
            )
        } else if approval {
            Some(
                "Tell your user. A second admin approves or denies it on the deploy's page in Havn. get_deploy says what was decided.",
            )
        } else {
            receipt.deploy.map(|_| {
                "Follow it with get_deploy until it has ended. If it waits for a second admin, tell your user."
            })
        };
        let body = Became {
            state: if waits { WAITING } else { "accepted" },
            note: receipt.note.unwrap_or_else(|| done.to_owned()),
            request: receipt.held,
            deploy: receipt.deploy,
            next,
        };
        Answer::new(&data, body).reply()
    }

    /// The apps this token is held to, when it is one for certain apps. It
    /// is shown nothing else, which must not read as if there was nothing.
    fn only<'a>(&self, data: &'a Snapshot) -> Option<&'a [String]> {
        match &data.admin.token(&self.actor.name)?.scope {
            Scope::Deploy(apps) => Some(apps),
            Scope::Full | Scope::ReadOnly => None,
        }
    }

    /// The app the call names, or why there is none to see.
    fn known_app<'a>(&self, data: &'a Snapshot) -> Result<&'a App, String> {
        let name = self.app();
        data.app(name).ok_or_else(|| match self.only(data) {
            Some(apps) if !apps.iter().any(|app| app == name) => {
                format!("This token is only shown {}.", apps.join(", "))
            }
            _ => no_app(name).message,
        })
    }

    /// Refuses to show `what` to a token that is not shown any.
    fn check_shown(&self, data: &Snapshot, what: &str) -> Result<(), String> {
        match self.only(data) {
            Some(apps) => Err(format!(
                "This token is only shown {}, and no {what}.",
                apps.join(", ")
            )),
            None => Ok(()),
        }
    }
}

/// The state of what waits for a person, as the instructions name it.
const WAITING: &str = "waiting for a person";

/// What became of a command.
#[derive(Serialize)]
struct Became {
    state: &'static str,
    note: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    request: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    deploy: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next: Option<&'static str>,
}

/// The answer to `tools/list`.
pub(super) fn list() -> Fields {
    let tools: Vec<Value> = ALL
        .iter()
        .map(|tool| {
            json!({
                "name": tool.name,
                "title": tool.title,
                "description": tool.says,
                "inputSchema": schema(tool.params),
                "annotations": {
                    "readOnlyHint": tool.effect == Effect::Reads,
                    "destructiveHint": tool.effect == Effect::Interrupts,
                },
            })
        })
        .collect();
    fields([("tools", json!(tools))])
}

/// The answer to `tools/call`. What a tool refuses is an answer too, for the
/// agent to read; only a call that names no tool is a fault.
pub(super) async fn call(
    engine: &Engine,
    actor: &Actor,
    agents: &Agents,
    params: &Fields,
) -> Result<Fields, Fault> {
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return Err(Fault::params("params.name is the name of a tool."));
    };
    let Some(tool) = ALL.iter().find(|tool| tool.name == name) else {
        return Err(Fault::params(format!("Unknown tool: {name}")));
    };
    let given = match params.get("arguments") {
        None => Fields::new(),
        Some(Value::Object(given)) => given.clone(),
        Some(_) => return Err(Fault::params("params.arguments is an object.")),
    };
    let reply = run(engine, actor, agents, tool, given).await;
    let failed = reply.is_err();
    let text = reply.unwrap_or_else(|why| why);
    Ok(fields([
        ("content", json!([{ "type": "text", "text": text }])),
        ("isError", json!(failed)),
    ]))
}

async fn run(engine: &Engine, actor: &Actor, agents: &Agents, tool: &Tool, given: Fields) -> Reply {
    let now = Instant::now();
    agents
        .count(&actor.name, now.into_std())
        .map_err(|seconds| {
            format!("This token called too many tools within a minute. Go on in {seconds} seconds.")
        })?;
    let call = Call {
        engine,
        actor,
        agents,
        args: Args::check(tool.params, given)?,
        until: now + PATIENCE,
    };
    match tool.run {
        Run::AtOnce(run) => run(&call),
        Run::Waits(run) => run(&call).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tools_have_names_every_client_takes_and_all_of_them_say_what_they_are_for() {
        let mut names: Vec<&str> = ALL.iter().map(|tool| tool.name).collect();
        for tool in &ALL {
            assert!(
                tool.name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c == '_'),
                "{}",
                tool.name
            );
            assert!(!tool.title.is_empty(), "{}", tool.name);
            assert!(tool.says.ends_with('.'), "{}", tool.name);
        }
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), ALL.len(), "no name twice");
    }

    #[test]
    fn the_website_names_every_tool() {
        let page = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../website/docs/ai-agents.md"
        );
        let page = std::fs::read_to_string(page).unwrap();
        for tool in &ALL {
            assert!(page.contains(&format!("`{}`", tool.name)), "{}", tool.name);
        }
    }

    #[test]
    fn what_a_person_approves_asks_for_the_reason() {
        for tool in &ALL {
            let gives_one = tool.params.iter().any(|param| param.name == REASON.name);
            assert_eq!(
                gives_one,
                tool.effect == Effect::Interrupts,
                "{}",
                tool.name
            );
        }
    }
}

//! What waits for a person, and what they decided.

use havn_ui_contract::clock::iso;
use havn_ui_contract::data::admin::{Request, RequestState};
use serde::Serialize;

use super::super::answer::{Answer, Cuts, Reply, short};
use super::{Call, Effect, Run, Tool, WAITING};

const MOST: usize = 50;

pub(super) const LIST: Tool = Tool {
    name: "list_requests",
    title: "What waits for a person",
    says: "What was asked for with this token and had to wait for a person, newest first, with what was decided. Something approved was carried out at that moment, so there is no need to send it again.",
    params: &[],
    effect: Effect::Reads,
    run: Run::AtOnce(list),
};

#[derive(Serialize)]
struct Requests {
    requests: Vec<Line>,
}

#[derive(Serialize)]
struct Line {
    request: u32,
    wants: String,
    reason: String,
    asked: String,
    state: String,
}

fn list(call: &Call<'_>) -> Reply {
    let data = call.see();
    let own = data.admin.requests.iter();
    let own = own.filter(|request| request.agent == call.actor.name);
    let mut cuts = Cuts::default();
    let requests = cuts.first("requests", own.map(line), MOST);
    Answer::new(&data, Requests { requests }).cut(cuts).reply()
}

fn line(request: &Request) -> Line {
    Line {
        request: request.id,
        wants: format!("{} {}", request.wants, short(&request.target)),
        reason: request.reason.clone(),
        asked: iso(request.asked),
        state: match &request.state {
            RequestState::Waiting => WAITING.to_owned(),
            RequestState::Approved { by, at } => {
                format!("approved by {by} at {}, and carried out", iso(*at))
            }
            RequestState::Denied { by, at } => format!("denied by {by} at {}", iso(*at)),
            RequestState::Lapsed { why } => format!("nothing is left to decide: {why}"),
        },
    }
}

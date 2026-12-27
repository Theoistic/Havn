//! The deploy hook: a secret address that deploys an app's source when
//! something posts to it, for CI and for the push webhooks of GitHub,
//! GitLab and Gitea. As with tokens, only the hash of its secret is kept;
//! the address is handed out once, in the answer to making it.

use havn_ui_contract::data::audit::Via;
use havn_ui_contract::data::deploys::{Cmd, Source};
use havn_ui_contract::data::{Command, Outcome, Receipt, Refusal, Why};

use crate::engine::Engine;
use crate::identity::{hash, secret};
use crate::world::{Actor, Through, World};

/// Where deploy hooks are posted to, followed by the secret. The same as
/// `havn_api_types::paths::DEPLOY_HOOK`, which the server answers at.
pub const HOOK_PATH: &str = "/api/hooks/deploy/";

/// Who a deploy started by a hook is by, in the deploy and the audit log.
const HOOK_ACTOR: &str = "Deploy hook";

/// Makes a new deploy hook for `app`; an earlier one stops working.
pub(crate) fn make(world: &mut World, app: &str) -> Outcome {
    world.app(app)?;
    let secret = secret();
    let earlier = world
        .builds
        .hooks
        .insert(app.to_owned(), hash(&secret))
        .is_some();
    let now = world.now();
    world.data.work.upstream_mut(app).hook = Some(now);
    let mut receipt = Receipt::note(format!(
        "A new deploy hook for {app} is made. Copy its address now: it is shown this once.{}",
        if earlier {
            " The earlier address stops working."
        } else {
            ""
        }
    ));
    receipt.value = Some(format!("{}{HOOK_PATH}{secret}", world.setting.origin));
    Ok(receipt)
}

pub(crate) fn remove(world: &mut World, app: &str) -> Outcome {
    world.app(app)?;
    if world.builds.hooks.remove(app).is_none() {
        return Err(Refusal::new(
            Why::Missing,
            format!("{app} has no deploy hook."),
        ));
    }
    world.data.work.upstream_mut(app).hook = None;
    Ok(Receipt::note(format!(
        "The deploy hook of {app} is removed. Its address no longer deploys anything."
    )))
}

impl Engine {
    /// Deploys the app whose deploy hook `secret` opens, as the hook, for a
    /// request from `address`. `pushed` is the branch a Git host's push
    /// webhook says was pushed, when the request is one: a push of another
    /// branch than the one the app deploys is answered and deploys nothing.
    /// `None` when no hook has that secret.
    pub fn hook(&self, secret: &str, pushed: Option<&str>, address: &str) -> Option<Outcome> {
        let wanted = hash(secret);
        let setup = {
            let world = self.world();
            let app = world
                .builds
                .hooks
                .iter()
                .find(|(_, known)| **known == wanted)
                .map(|(app, _)| app.clone())?;
            world.data.work.setup(&app)
        };
        if let Some(pushed) = pushed
            && setup.source != Source::Image
            && pushed != setup.branch
        {
            return Some(Ok(Receipt::note(format!(
                "A push to {pushed} is not deployed: {} deploys {}.",
                setup.app, setup.branch
            ))));
        }
        let actor = Actor {
            name: HOOK_ACTOR.to_owned(),
            via: Via::Api,
            address: address.to_owned(),
            through: Through::Token,
        };
        Some(self.execute(
            &actor,
            Command::Deploys(Cmd::Start {
                source: setup.source_line(),
                app: setup.app,
                anyway: false,
            }),
        ))
    }
}

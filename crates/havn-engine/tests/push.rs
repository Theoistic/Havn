//! Code pushed to Havn, on the real engine with a Git that answers as the
//! tests tell it. The real one is `crates/havn/tests/push.rs`.

#![allow(clippy::unwrap_used)]

mod support;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{StreamExt as _, TryStreamExt as _, stream};
use havn_engine::builds::{Branches, Pieces, Service, Told};
use havn_engine::{Actor, Arrival, Proof, Repositories};
use havn_types::AppName;
use havn_ui_contract::data::admin::{self, Scope, TokenKind};
use havn_ui_contract::data::audit::{self, Via};
use havn_ui_contract::data::deploys::{Cmd, Deploy, DeployState, NO_GIT, Setup, Source};
use havn_ui_contract::data::{Command, Outcome, Why, apps, config, system};
use havn_ui_core::Route;
use havn_ui_core::route::AppTab;
use support::tls::{Answer, FakeAuthority, FakeDns};
use support::{Sim, admin, fresh_dir, tar_of};

const FIRST: &str = "4f2c1a9d7b6e5f4a3b2c1d0e9f8a7b6c5d4e3f2a";
const SECOND: &str = "9be0d42a6b7c8d9e0f1a2b3c4d5e6f7a8b9c0d1e";

/// Repositories in memory. A request is lines: `branch commit` moves a
/// branch, `branch -` deletes one, `cut` breaks the request off there with
/// nothing taken in, and with everything taken in `hang` never ends it and
/// `break` ends it badly.
#[derive(Debug, Default)]
struct FakeRepositories {
    kept: Arc<Mutex<BTreeMap<String, Branches>>>,
    /// Why nothing can be read or deleted, while something is wrong.
    trouble: Mutex<Option<String>>,
}

impl FakeRepositories {
    fn trouble(&self) -> Result<(), String> {
        self.trouble.lock().unwrap().clone().map_or(Ok(()), Err)
    }

    fn breaks(&self, trouble: Option<&str>) {
        *self.trouble.lock().unwrap() = trouble.map(str::to_owned);
    }
}

#[async_trait::async_trait]
impl Repositories for FakeRepositories {
    async fn prepare(&self, app: &AppName, branch: Option<&str>) -> Result<(), String> {
        if let Some(branch) = branch {
            assert!(!branch.contains('~'), "Git refuses {branch}");
        }
        let mut kept = self.kept.lock().unwrap();
        kept.entry(app.to_string()).or_default();
        Ok(())
    }

    async fn advertise(&self, app: &AppName, _service: Service) -> Result<Vec<u8>, String> {
        let branches = self.branches(app).await?;
        Ok(format!("{branches:?}").into_bytes())
    }

    fn answer(&self, app: &AppName, _service: Service, request: Pieces) -> Pieces {
        let (kept, app) = (Arc::clone(&self.kept), app.to_string());
        let answer = async move {
            let told = String::from_utf8(request.try_concat().await?).unwrap();
            if told.contains("cut") {
                return Err(std::io::Error::other("the client went away"));
            }
            let mut kept = kept.lock().unwrap();
            let branches = kept.entry(app).or_default();
            for (branch, commit) in told.lines().filter_map(|line| line.split_once(' ')) {
                if commit == "-" {
                    branches.remove(branch);
                } else {
                    branches.insert(branch.to_owned(), commit.to_owned());
                }
            }
            let answer = stream::iter([Ok(b"unpack ok".to_vec())]);
            Ok(if told.contains("break") {
                let error = std::io::Error::other("it could not tidy up");
                answer.chain(stream::iter([Err(error)])).boxed()
            } else if told.contains("hang") {
                answer.chain(stream::pending()).boxed()
            } else {
                answer.boxed()
            })
        };
        stream::once(answer).try_flatten().boxed()
    }

    async fn branches(&self, app: &AppName) -> Result<Branches, String> {
        self.trouble()?;
        let kept = self.kept.lock().unwrap();
        Ok(kept.get(app.as_str()).cloned().unwrap_or_default())
    }

    fn archive(&self, _app: &AppName, commit: &str, folder: &str) -> Pieces {
        if folder == "nowhere" {
            let error = std::io::Error::other(format!("{commit}:nowhere is not a folder"));
            return stream::iter([Err(error)]).boxed();
        }
        tar_of(&["Dockerfile"], &format!("{commit}:{folder}"))
    }

    fn remove(&self, app: &AppName) -> Result<(), String> {
        self.trouble()?;
        self.kept.lock().unwrap().remove(app.as_str());
        Ok(())
    }
}

/// An installation that takes pushes, with an app called shop.
fn start(test: &str) -> (Sim, Arc<FakeRepositories>) {
    let git = Arc::new(FakeRepositories::default());
    let repositories = git.clone();
    let sim = Sim::start_with(&fresh_dir(test), |config| {
        config.repositories = Some(repositories);
        "https://havn.example.com".clone_into(&mut config.public_origin);
    });
    run(&sim, create("shop")).unwrap();
    (sim, git)
}

fn create(name: &str) -> apps::Cmd {
    apps::Cmd::Create { name: name.into() }
}

fn run(sim: &Sim, command: impl Into<Command>) -> Outcome {
    sim.engine.execute(&admin(), command.into())
}

fn deploy_now(sim: &Sim, app: &str) -> Outcome {
    let source = sim.data().work.setup(app).source_line();
    let start = Cmd::Start {
        app: app.into(),
        source,
        anyway: false,
    };
    run(sim, start)
}

/// Someone who holds a new token called `name`.
fn token(sim: &Sim, name: &str, kind: TokenKind, scope: Scope) -> Actor {
    let made = admin::Cmd::CreateToken {
        name: name.into(),
        kind,
        scope,
        days: None,
    };
    let secret = run(sim, made).unwrap().value.unwrap();
    let arrival = Arrival {
        address: "10.0.4.17".into(),
        device: "git/2.53".into(),
        cli: false,
    };
    let holder = sim.engine.authenticate(Proof::Bearer(&secret), &arrival);
    holder.unwrap()
}

fn ci(sim: &Sim) -> Actor {
    token(sim, "ci", TokenKind::Ci, Scope::Deploy(vec!["shop".into()]))
}

fn request(text: &str) -> Pieces {
    stream::iter([Ok(text.as_bytes().to_vec())]).boxed()
}

/// What `actor` reads in their terminal while they push `what` to `app`,
/// until the end.
fn push(sim: &Sim, actor: &Actor, app: &str, what: &str) -> Vec<String> {
    let engine = sim.engine.clone();
    sim.drive(async {
        let told = engine.git_push(actor, app, request(what)).await;
        let lines = told.filter_map(async |told| match told {
            Ok(Told::Line(line)) => Some(line),
            Ok(Told::Git(_)) => None,
            Err(error) => Some(format!("error: {error}")),
        });
        lines.collect().await
    })
}

fn newest(sim: &Sim) -> Deploy {
    let deploys = sim.data().deploys.clone();
    deploys.into_iter().max_by_key(|deploy| deploy.id).unwrap()
}

#[track_caller]
fn has(lines: &[String], expected: &str) {
    assert!(
        lines.iter().any(|line| line.contains(expected)),
        "{expected}: {lines:#?}"
    );
}

#[test]
fn a_push_is_built_and_deployed_and_told_as_it_goes() {
    let (mut sim, _git) = start("push-first");
    let ci = ci(&sim);
    assert_eq!(
        deploy_now(&sim, "shop").unwrap_err().message,
        "Nothing was pushed to main yet, so there is nothing to deploy. A git push of it deploys it."
    );

    let told = push(&sim, &ci, "shop", &format!("main {FIRST}"));
    assert_eq!(told[0], "Deploying main at 4f2c1a9 as deploy 1.");
    assert_eq!(
        told[1],
        "It goes on if you leave. Watch it at https://havn.example.com/apps/shop/deploys/1"
    );
    has(&told, "Building commit 4f2c1a9 of main from Dockerfile.");
    has(&told, "Taken in: 1 files");
    has(&told, "v1 is live.");
    assert_eq!(
        told.last().unwrap(),
        "shop is deployed. No address leads to it: the proxy is off."
    );
    let deploy = newest(&sim);
    assert_eq!(deploy.state, DeployState::Succeeded);
    assert_eq!(
        (deploy.by.as_str(), deploy.source.as_str()),
        ("ci", "git main 4f2c1a9")
    );
    let pushed = sim.data().work.upstream("shop");
    assert_eq!(pushed.head.as_deref(), Some(FIRST));

    let audit = sim.data().audit.clone();
    let entry = |action: &str| audit.iter().find(|entry| entry.action == action).unwrap();
    assert_eq!(entry("push").target, "shop, main 4f2c1a9");
    for action in ["push", "deploy"] {
        let entry = entry(action);
        assert_eq!((entry.who.as_str(), entry.via), ("ci", Via::GitPush));
        assert_eq!(entry.address, "10.0.4.17");
        assert_eq!(entry.result, audit::Result::Succeeded);
    }

    // The same again changes nothing, and is no news.
    let again = push(&sim, &ci, "shop", &format!("main {FIRST}"));
    assert_eq!(again, Vec::<String>::new());
    let told = push(&sim, &ci, "shop", &format!("main {SECOND}"));
    has(&told, "v2 is live.");

    // "Deploy now" takes what was pushed last.
    deploy_now(&sim, "shop").unwrap();
    sim.pass(20);
    assert_eq!(newest(&sim).source, "git main 9be0d42");
}

#[test]
fn who_pushed_is_told_where_the_app_is() {
    let git = Arc::new(FakeRepositories::default());
    let (authority, dns) = (FakeAuthority::new(), Arc::new(FakeDns::default()));
    authority.answers(Answer::Refuse("the port is closed".into()));
    dns.points("shop.example.com", "198.51.100.7");
    let tls = support::tls::tls(&authority, &dns);
    let mut sim = Sim::start_with(&fresh_dir("push-address"), |config| {
        config.repositories = Some(git);
        config.proxy = true;
        config.proxy_ports.http = 8080;
        config.installation.address = "203.0.113.10".to_owned();
        config.tls = tls;
    });
    run(&sim, create("shop")).unwrap();
    let ci = ci(&sim);
    let is_at = |sim: &Sim, commit: &str| {
        let told = push(sim, &ci, "shop", &format!("main {commit}"));
        told.last().unwrap().clone()
    };
    assert_eq!(is_at(&sim, FIRST), "shop is at http://shop.localhost:8080");

    // A domain that opens somebody else's site is no place to look at.
    let domain = config::Cmd::AddDomain {
        app: "shop".into(),
        host: "shop.example.com".into(),
    };
    run(&sim, domain).unwrap();
    sim.pass(2);
    assert_eq!(is_at(&sim, SECOND), "shop is at http://shop.localhost:8080");
    dns.points("shop.example.com", "203.0.113.10");
    sim.pass(62);
    assert_eq!(
        is_at(&sim, FIRST),
        "shop is at http://shop.example.com:8080"
    );

    authority.answers(Answer::Issue((2027, 3, 19)));
    sim.pass(700);
    assert_eq!(is_at(&sim, SECOND), "shop is at https://shop.example.com");
}

#[test]
fn an_app_without_a_domain_is_at_its_default_address_over_https_where_it_can_be() {
    let git = Arc::new(FakeRepositories::default());
    let (authority, dns) = (FakeAuthority::new(), Arc::new(FakeDns::default()));
    dns.points("shop.apps.example.com", "203.0.113.10");
    let tls = support::tls::tls(&authority, &dns);
    let mut sim = Sim::start_with(&fresh_dir("push-default-address"), |config| {
        config.repositories = Some(git);
        config.proxy = true;
        config.installation.address = "203.0.113.10".to_owned();
        config.installation.suffix = "apps.example.com".to_owned();
        config.tls = tls;
    });
    for app in ["shop", "blog"] {
        run(&sim, create(app)).unwrap();
    }
    let both = Scope::Deploy(vec!["shop".into(), "blog".into()]);
    let ci = token(&sim, "ci", TokenKind::Ci, both);
    sim.pass(70);
    for (app, at) in [
        ("shop", "https://shop.apps.example.com"),
        ("blog", "http://blog.apps.example.com"),
    ] {
        let told = push(&sim, &ci, app, &format!("main {FIRST}"));
        assert_eq!(told.last().unwrap(), &format!("{app} is at {at}"));
    }
}

#[test]
fn a_domain_nobody_could_look_up_is_not_where_the_app_is() {
    let git = Arc::new(FakeRepositories::default());
    let mut sim = Sim::start_with(&fresh_dir("push-unchecked"), |config| {
        config.repositories = Some(git);
        config.proxy = true;
    });
    run(&sim, create("shop")).unwrap();
    let ci = ci(&sim);
    let domain = config::Cmd::AddDomain {
        app: "shop".into(),
        host: "shop.example.com".into(),
    };
    run(&sim, domain).unwrap();
    sim.pass(2);
    let told = push(&sim, &ci, "shop", &format!("main {FIRST}"));
    assert_eq!(told.last().unwrap(), "shop is at http://shop.localhost");
}

#[test]
fn another_branch_is_kept_and_who_pushed_is_told_which_is_deployed() {
    let (mut sim, git) = start("push-branch");
    let ci = ci(&sim);
    let told = push(&sim, &ci, "shop", &format!("next {FIRST}"));
    assert_eq!(told, ["next is kept and not deployed: shop deploys main."]);
    assert!(sim.data().deploys.is_empty());

    // Another branch is chosen: Havn looks what is there.
    let mut setup = Setup::new("shop");
    setup.branch = "next".into();
    run(&sim, Cmd::Configure { setup }).unwrap();
    sim.pass(2);
    assert_eq!(
        sim.data().work.upstream("shop").head.as_deref(),
        Some(FIRST)
    );
    deploy_now(&sim, "shop").unwrap();
    sim.pass(20);
    assert_eq!(newest(&sim).state, DeployState::Succeeded);
    assert_eq!(newest(&sim).source, "git next 4f2c1a9");

    let told = push(&sim, &ci, "shop", "next -");
    assert_eq!(told, Vec::<String>::new());
    assert!(sim.data().work.upstream("shop").nothing_pushed());
    assert!(git.kept.lock().unwrap()["shop"].is_empty());
}

#[test]
fn a_push_that_may_not_be_deployed_is_kept() {
    let (sim, _git) = start("push-frozen");
    let ci = ci(&sim);
    let weekend = system::Cmd::SaveFreeze {
        id: None,
        name: "Weekend".into(),
        when: system::When::Weekly {
            from_day: 4,
            from_hour: 16,
            to_day: 0,
            to_hour: 7,
        },
    };
    run(&sim, weekend).unwrap();
    let told = push(&sim, &ci, "shop", &format!("main {FIRST}"));
    assert!(told[0].starts_with("Not deployed: "), "{told:?}");
    assert!(told[0].contains("Mon 21 Dec, 07:00"), "{told:?}");
    assert_eq!(
        told[1],
        "4f2c1a9 is kept: \"Deploy now\" on the deploy page of shop deploys it."
    );
    assert_eq!(told.len(), 2);

    // The source is another one: what is pushed is kept just the same, also
    // when the branch it does not use is none.
    let mut setup = Setup::new("shop");
    setup.source = Source::Image;
    setup.branch = "a~b".into();
    setup.image = "ghcr.io/acme/shop:1.0".into();
    run(&sim, Cmd::Configure { setup }).unwrap();
    let engine = sim.engine.clone();
    let asked = sim.drive(engine.git_refs(&ci, "shop", Service::Receive));
    assert!(asked.is_ok(), "{asked:?}");
    let told = push(&sim, &ci, "shop", &format!("main {SECOND}"));
    assert_eq!(
        told,
        [
            "Kept and not deployed: the source of shop is \"Image\". Choose \"Push to Havn\" on its deploy page to deploy what is pushed."
        ]
    );
    assert!(sim.data().deploys.is_empty());
}

#[test]
fn a_push_waits_for_a_second_admin_and_does_not_keep_the_terminal() {
    let (mut sim, _git) = start("push-approval");
    let ci = ci(&sim);
    let rule = system::Cmd::SetRule {
        rule: system::Rule::SecondAdmin,
        on: true,
    };
    run(&sim, rule).unwrap();
    let told = push(&sim, &ci, "shop", &format!("main {FIRST}"));
    assert_eq!(
        told.last().unwrap(),
        "It goes live once someone else approves it. This push is done."
    );
    assert_eq!(newest(&sim).state, DeployState::WaitingForApproval);
    run(&sim, Cmd::Approve { id: 1 }).unwrap();
    sim.pass(20);
    assert_eq!(newest(&sim).state, DeployState::Succeeded);
}

#[test]
fn a_build_that_cannot_read_the_commit_says_why() {
    let (sim, _git) = start("push-folder");
    let ci = ci(&sim);
    let mut setup = Setup::new("shop");
    setup.context = "./nowhere/.".into();
    run(&sim, Cmd::Configure { setup }).unwrap();
    let told = push(&sim, &ci, "shop", &format!("main {FIRST}"));
    has(
        &told,
        "The image could not be built: what was pushed could not be read: ",
    );
    has(&told, "nowhere is not a folder.");
    assert_eq!(
        told.last().unwrap(),
        "Deploy 1 failed. What was live is untouched."
    );
}

#[test]
fn who_may_deploy_an_app_may_push_to_it_and_nobody_else() {
    let (sim, git) = start("push-scopes");
    run(&sim, create("docs")).unwrap();
    let shop = ci(&sim);
    let reader = token(&sim, "nightly", TokenKind::Ci, Scope::ReadOnly);
    let whole = token(&sim, "ops", TokenKind::Ci, Scope::Full);
    let engine = sim.engine.clone();
    let refused = |actor: &Actor, app: &str| {
        let asked = sim.drive(engine.git_refs(actor, app, Service::Receive));
        let refusal = asked.unwrap_err();
        let told = push(&sim, actor, app, "main x");
        assert_eq!(told, [format!("error: {}", refusal.message)]);
        (refusal.why, refusal.message)
    };
    let (why, message) = refused(&shop, "docs");
    assert_eq!(why, Why::Refused);
    assert!(message.contains("may only deploy to shop"), "{message}");
    assert_eq!(refused(&reader, "shop").0, Why::Refused);
    assert_eq!(
        refused(&whole, "blog"),
        (
            Why::Missing,
            "There is no app called blog. Create it first: havn apps:create blog".to_owned()
        )
    );
    // Not an app's name, and no path either.
    assert_eq!(refused(&whole, "../shop").0, Why::Missing);
    assert!(git.kept.lock().unwrap().is_empty(), "nothing was made");
    let denied = sim
        .data()
        .audit
        .iter()
        .find(|entry| entry.who == "ci")
        .cloned();
    assert_eq!(denied.unwrap().via, Via::GitPush);

    let fetch =
        |actor: &Actor| sim.drive(async { engine.git_fetch(actor, "shop", request("want")).err() });
    assert_eq!(
        fetch(&reader).unwrap().message,
        "Only a token that may deploy shop can fetch its code."
    );
    assert_eq!(fetch(&shop), None);
}

#[test]
fn a_push_that_breaks_off_changes_nothing_and_one_nobody_waits_for_goes_on() {
    let (mut sim, _git) = start("push-cut");
    let ci = ci(&sim);
    let told = push(&sim, &ci, "shop", &format!("main {FIRST}\ncut"));
    assert_eq!(
        told,
        ["error: The push did not arrive: the client went away. Nothing was changed."]
    );
    assert!(sim.data().deploys.is_empty());

    let engine = sim.engine.clone();
    let pushing = engine.git_push(&ci, "shop", request(&format!("main {FIRST}")));
    drop(sim.drive(pushing));
    sim.pass(20);
    assert_eq!(newest(&sim).state, DeployState::Succeeded);

    // Git took it in and failed after that: what it did is not denied.
    let told = push(&sim, &ci, "shop", &format!("main {SECOND}\nbreak"));
    assert_eq!(
        told,
        [
            "error: Git did not end well: it could not tidy up. Deploying main at 9be0d42 as deploy 2."
        ]
    );
}

#[test]
fn one_push_of_an_app_arrives_at_a_time() {
    let (sim, _git) = start("push-turn");
    run(&sim, create("docs")).unwrap();
    let ops = token(&sim, "ops", TokenKind::Ci, Scope::Full);
    let engine = sim.engine.clone();
    let hanging = format!("main {FIRST}\nhang");
    let _pushing = sim.drive(engine.git_push(&ops, "shop", request(&hanging)));
    let asks = |app| sim.drive(engine.git_refs(&ops, app, Service::Receive));
    let refused = asks("shop").unwrap_err();
    assert_eq!(refused.why, Why::Conflict);
    assert_eq!(
        refused.message,
        "Another push to shop is still arriving. Push again when it is done."
    );
    assert!(asks("docs").is_ok());
}

#[test]
fn a_push_right_after_one_that_broke_off_is_let_in() {
    let (sim, _git) = start("push-again");
    let ops = token(&sim, "ops", TokenKind::Ci, Scope::Full);
    let engine = sim.engine.clone();
    let (break_off, broken_off) = tokio::sync::oneshot::channel::<()>();
    let half = stream::once(async move {
        broken_off.await.unwrap();
        Ok(b"cut".to_vec())
    });
    let _pushing = sim.drive(engine.git_push(&ops, "shop", half.boxed()));
    // The client asks again while the first is still being tidied up.
    let asks = engine.git_refs(&ops, "shop", Service::Receive);
    let tidied_up = async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        break_off.send(()).unwrap();
    };
    let (again, ()) = sim.drive(async { tokio::join!(asks, tidied_up) });
    assert!(again.is_ok(), "{again:?}");
}

#[test]
fn what_arrived_as_havn_stopped_is_deployed_when_it_starts_again() {
    let (mut sim, git) = start("push-restart");
    let ci = ci(&sim);
    let engine = sim.engine.clone();
    let hanging = format!("main {FIRST}\nhang");
    let pushing = sim.drive(engine.git_push(&ci, "shop", request(&hanging)));
    // Git takes it in, and Havn stops before Git is done.
    sim.pass(1);
    drop((pushing, engine));
    assert!(sim.data().deploys.is_empty());

    // It cannot be read at first.
    git.breaks(Some("the disk is asleep"));
    let mut sim = sim.restart(true);
    sim.pass(5);
    assert!(sim.data().deploys.is_empty());
    assert_eq!(
        sim.data().work.upstream("shop").trouble.as_deref(),
        Some("the disk is asleep")
    );
    git.breaks(None);
    sim.pass(90);
    let deploy = newest(&sim);
    assert_eq!(deploy.state, DeployState::Succeeded, "{:?}", deploy.log);
    assert_eq!(deploy.by, "ci", "whoever pushed it");
    assert_eq!(sim.data().work.upstream("shop").trouble, None);

    // Once, however often Havn starts.
    let mut sim = sim.restart(true);
    sim.pass(20);
    assert_eq!(sim.data().deploys.len(), 1);
}

#[test]
fn what_a_restart_cut_off_stays_its_pusher_s_when_someone_else_pushes_first() {
    let (sim, _git) = start("push-restart-other");
    let ci = ci(&sim);
    let ops = token(&sim, "ops", TokenKind::Ci, Scope::Full);
    let engine = sim.engine.clone();
    let hanging = format!("main {FIRST}\nhang");
    let pushing = sim.drive(engine.git_push(&ci, "shop", request(&hanging)));
    let mut sim = sim;
    sim.pass(1);
    drop((pushing, engine));
    let sim = sim.restart(true);
    let engine = sim.engine.clone();
    // Before Havn has looked at anything.
    let next = request(&format!("next {SECOND}"));
    let telling = sim.drive(engine.git_push(&ops, "shop", next));
    assert_eq!(sim.data().deploys.len(), 1, "without a second in between");
    let told: Vec<_> = sim.drive(telling.collect());
    let kept = "next is kept and not deployed: shop deploys main.";
    assert!(told.contains(&Ok(Told::Line(kept.into()))), "{told:?}");
    let deploys = sim.data().deploys;
    assert_eq!(deploys.len(), 1);
    assert_eq!(deploys[0].by, "ci");
}

/// The push of `ci` that hangs when its token is revoked, and the audit
/// entry that says why it is not deployed.
fn refused_afterwards(sim: &Sim, why: &str) {
    assert!(sim.data().deploys.is_empty());
    let head = sim.data().work.upstream("shop").head;
    assert_eq!(head.as_deref(), Some(FIRST), "it is kept");
    let audit = sim.data().audit;
    let denied = audit.iter().find(|entry| entry.action == "deploy").unwrap();
    assert_eq!((denied.who.as_str(), denied.via), ("ci", Via::GitPush));
    assert_eq!(denied.result, audit::Result::Denied(why.into()));
}

fn revoke(name: &str) -> admin::Cmd {
    admin::Cmd::RevokeToken { name: name.into() }
}

#[test]
fn a_push_that_outlives_its_token_is_kept_and_not_deployed() {
    let (sim, _git) = start("push-revoked");
    let ci = ci(&sim);
    // The push is on its way until the test lets go of the rest of it.
    let (rest, arriving) = tokio::sync::oneshot::channel::<()>();
    let slow = stream::once(async move {
        let _ = arriving.await;
        Ok(format!("main {FIRST}").into_bytes())
    });
    let engine = sim.engine.clone();
    let telling = sim.drive(engine.git_push(&ci, "shop", slow.boxed()));
    run(&sim, revoke("ci")).unwrap();
    // One of the same name is another token, whatever it may do.
    token(&sim, "ci", TokenKind::Ci, Scope::Full);
    rest.send(()).unwrap();
    let told: Vec<_> = sim.drive(telling.collect());
    let lines = told.into_iter().filter_map(|told| match told.unwrap() {
        Told::Line(line) => Some(line),
        Told::Git(_) => None,
    });
    let why = "The token ci was revoked before the push had arrived.";
    assert_eq!(
        lines.collect::<Vec<_>>(),
        [
            format!("Not deployed: {why}"),
            "4f2c1a9 is kept: \"Deploy now\" on the deploy page of shop deploys it.".to_owned(),
        ]
    );
    refused_afterwards(&sim, why);
    deploy_now(&sim, "shop").unwrap();
}

#[test]
fn a_push_cut_off_by_a_restart_is_not_deployed_for_a_token_that_is_gone() {
    let (mut sim, git) = start("push-revoked-restart");
    let ci = ci(&sim);
    let engine = sim.engine.clone();
    let hanging = format!("main {FIRST}\nhang");
    let pushing = sim.drive(engine.git_push(&ci, "shop", request(&hanging)));
    sim.pass(1);
    drop((pushing, engine));
    git.breaks(Some("the disk is asleep"));
    let mut sim = sim.restart(true);
    sim.pass(5);
    run(&sim, revoke("ci")).unwrap();
    git.breaks(None);
    sim.pass(90);
    refused_afterwards(
        &sim,
        "The token ci was revoked before the push had arrived.",
    );
}

#[test]
fn an_app_from_before_havn_kept_how_apps_are_deployed_is_looked_at_too() {
    let (sim, _git) = start("push-old-state");
    let mut sim = sim.restart_with(|world| {
        world["data"]["work"]["deploy_setups"] = serde_json::json!([]);
        world["data"]["work"]["upstreams"] = serde_json::json!([]);
    });
    sim.pass(2);
    assert!(sim.data().work.upstream("shop").nothing_pushed());
}

#[test]
fn who_waits_is_told_that_havn_stops() {
    let (sim, _git) = start("push-stopping");
    let ci = ci(&sim);
    let engine = sim.engine.clone();
    sim.drive(engine.clone().run(std::future::ready(())));
    let told = push(&sim, &ci, "shop", &format!("main {FIRST}"));
    assert_eq!(
        told.last().unwrap(),
        "Havn is stopping. The deploy goes on when it is started again."
    );
    drop(engine);
    let mut sim = sim.restart(true);
    sim.pass(20);
    assert_eq!(newest(&sim).state, DeployState::Succeeded);
}

#[test]
fn a_repository_that_could_not_be_read_is_looked_at_again() {
    let (sim, git) = start("push-trouble");
    let ci = ci(&sim);
    push(&sim, &ci, "shop", &format!("main {FIRST}"));
    git.breaks(Some("the disk is asleep"));
    let mut sim = sim.restart(true);
    sim.pass(2);
    let trouble = |sim: &Sim| sim.data().work.upstream("shop").trouble;
    assert_eq!(trouble(&sim).as_deref(), Some("the disk is asleep"));
    git.breaks(None);
    sim.pass(61);
    assert_eq!(trouble(&sim), None);
    let head = sim.data().work.upstream("shop").head;
    assert_eq!(head.as_deref(), Some(FIRST));
    assert_eq!(sim.data().deploys.len(), 1, "it was deployed already");
}

#[test]
fn a_state_restored_without_the_code_says_that_nothing_is_there() {
    let (sim, git) = start("push-restored");
    let ci = ci(&sim);
    push(&sim, &ci, "shop", &format!("main {FIRST}"));
    git.kept.lock().unwrap().clear();
    let mut sim = sim.restart(true);
    sim.pass(2);
    assert_eq!(
        deploy_now(&sim, "shop").unwrap_err().message,
        Setup::new("shop").nothing_pushed()
    );
    // One push brings it back.
    let told = push(&sim, &ci, "shop", &format!("main {FIRST}"));
    has(&told, "v2 is live.");
}

#[test]
fn what_was_pushed_goes_with_the_app() {
    let (mut sim, git) = start("push-delete");
    let ci = ci(&sim);
    push(&sim, &ci, "shop", &format!("main {FIRST}"));
    let delete = || apps::Cmd::Delete { app: "shop".into() };
    git.breaks(Some("permission denied"));
    let refused = run(&sim, delete()).unwrap_err();
    assert_eq!(
        refused.message,
        "The code pushed to shop could not be removed: permission denied. Nothing was changed."
    );
    assert!(sim.data().app("shop").is_some());

    git.breaks(None);
    run(&sim, delete()).unwrap();
    assert!(git.kept.lock().unwrap().is_empty());

    // An older state came back without the app: a new one of that name
    // does not begin with the code of the one before.
    let left = BTreeMap::from([("main".to_owned(), FIRST.to_owned())]);
    git.kept.lock().unwrap().insert("shop".into(), left);
    run(&sim, create("shop")).unwrap();
    assert!(git.kept.lock().unwrap().is_empty());
    sim.pass(2);
    assert!(sim.data().work.upstream("shop").nothing_pushed());
}

#[test]
fn a_server_without_git_says_so() {
    let sim = Sim::start(&fresh_dir("push-no-git"));
    let created = run(&sim, create("shop")).unwrap();
    assert_eq!(
        created.note.as_deref(),
        Some("Created shop. It runs once you deploy an image to it.")
    );
    assert_eq!(sim.data().work.setup("shop").source, Source::Image);
    assert_eq!(sim.data().capabilities.push_address("shop"), None);

    let setup = Setup::new("shop");
    run(&sim, Cmd::Configure { setup }).unwrap();
    assert_eq!(deploy_now(&sim, "shop").unwrap_err().message, NO_GIT);
    let ci = ci(&sim);
    let engine = sim.engine.clone();
    let refused = sim.drive(engine.git_refs(&ci, "shop", Service::Receive));
    assert_eq!(refused.unwrap_err().message, NO_GIT);

    // Nor does it fetch from elsewhere.
    let mut elsewhere = Setup::new("shop");
    elsewhere.source = Source::Repository;
    elsewhere.repository = "https://github.com/acme/shop".to_owned();
    run(&sim, Cmd::Configure { setup: elsewhere }).unwrap();
    assert_eq!(deploy_now(&sim, "shop").unwrap_err().message, NO_GIT);
    let setup = Setup::new("shop");
    run(&sim, Cmd::Configure { setup }).unwrap();

    let mut h = sim.harness(Route::App("shop".into(), AppTab::Deploy));
    assert!(h.sees(NO_GIT) && !h.sees("git remote add"), "{}", h.text());
    assert!(!h.button("Deploy now").unwrap().is_enabled());
    h.press("Change").type_into("Branch", "next");
    assert!(h.sees(NO_GIT), "{}", h.text());
    assert!(h.problems().is_empty(), "{:?}", h.problems());
}

#[test]
fn the_deploy_page_shows_where_to_push_and_what_came() {
    let (sim, _git) = start("push-page");
    let ci = ci(&sim);
    push(&sim, &ci, "shop", &format!("main {FIRST}"));
    let mut h = sim.harness(Route::App("shop".into(), AppTab::Deploy));
    for told in [
        "git remote add havn https://shop@havn.example.com/git/shop.git",
        "git push havn main",
        "a password: a token that may deploy shop.",
        "4f2c1a9",
        "The container engine, which is sent the files of the commit.",
    ] {
        assert!(h.sees(told), "{told}: {}", h.text());
    }
    assert!(h.problems().is_empty(), "{:?}", h.problems());
    h.press("Deploy now").wait(20);
    assert!(h.sees("v2 is live."), "{}", h.text());
}

#[test]
fn a_new_app_waits_for_a_push() {
    let (sim, _git) = start("push-new");
    let created = run(&sim, create("docs")).unwrap();
    assert_eq!(
        created.note.as_deref(),
        Some(
            "Created docs. It runs once you push its code to https://docs@havn.example.com/git/docs.git, or deploy an image."
        )
    );
    assert_eq!(sim.data().work.setup("docs").source, Source::GitPush);

    // Also one made before the container engine has said a word.
    let early = sim.anew_on_a_silent_engine(&fresh_dir("push-early"));
    run(&early, create("docs")).unwrap();
    assert_eq!(early.data().work.setup("docs").source, Source::GitPush);
}

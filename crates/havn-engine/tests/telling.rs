//! Telling people on the real engine: setting up where alerts go, who is
//! told when and in which words, invitations by email, and what a restart
//! changes about all that (nothing).

#![allow(clippy::unwrap_used)]

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use havn_engine::notify::{Failure, Mail, MailAccount, Sent};
use havn_engine::{Actor, Notifier, Settle};
use havn_ui_contract::clock::Zone;
use havn_ui_contract::data::admin::{self, Scope, TokenKind};
use havn_ui_contract::data::alerts::channels::{ChannelKind, MailServer, Security};
use havn_ui_contract::data::alerts::{Alert, Cmd, RuleKind};
use havn_ui_contract::data::{Command, Outcome, Why, apps, deploys, session, system};
use havn_ui_core::Route;
use havn_ui_core::route::{AdminTab, AttentionTab};
use support::authenticator::Authenticator;
use support::people::{HOME, arrival, invite, join, secret_of, set_up_on};
use support::{Capture, FakeGit, Sim, fresh_dir};

const SLACK: &str = "https://hooks.slack.com/services/T0/B0/verysecret";
const PASSWORD: &str = "correct horse";
const LOOP: &str = "restart-loop:shop/web";

fn server() -> MailServer {
    MailServer {
        host: "smtp.example.com".to_owned(),
        port: 587,
        security: Security::StartTls,
        user: "havn".to_owned(),
        from: "havn@example.com".to_owned(),
    }
}

/// An installation of Tóra S., and what it sends.
fn start(test: &str) -> (Sim, Arc<Capture>) {
    let capture = Arc::<Capture>::default();
    let notifier: Arc<dyn Notifier> = capture.clone();
    let sim = Sim::start_with(&fresh_dir(test), |config| {
        config.notifier = Some(notifier);
        config.git = Some(FakeGit::at(&"a".repeat(40)));
    });
    let mut sim = set_up_on(sim, &mut Authenticator::new("tora"));
    sim.pass(1);
    (sim, capture)
}

fn set_up_email(sim: &Sim) {
    let command = Cmd::SetUpEmail {
        server: server(),
        password: PASSWORD.to_owned(),
    };
    sim.ask(command).unwrap();
}

fn set_up_slack(sim: &Sim) {
    let command = Cmd::SetAddress {
        name: "Slack".to_owned(),
        address: SLACK.to_owned(),
    };
    sim.ask(command).unwrap();
}

/// Lets shop crash until there is an alert about it.
fn crash_loop(sim: &mut Sim) {
    let app = || "shop".to_owned();
    sim.ask(apps::Cmd::Create { name: app() }).unwrap();
    sim.ask(deploys::Cmd::Start {
        app: app(),
        source: "image ghcr.io/acme/shop:1.0".to_owned(),
        anyway: false,
    })
    .unwrap();
    sim.pass(10);
    for _ in 0..3 {
        sim.crash("shop-web-r1-0", 1);
        sim.pass(7);
    }
}

fn alert(sim: &Sim) -> Alert {
    let alerts = sim.data().alerts.alerts;
    alerts.into_iter().find(|alert| alert.key == LOOP).unwrap()
}

/// Who was told through which channel, and what went wrong.
fn told(sim: &Sim) -> Vec<(String, String, String)> {
    let told = alert(sim).told.into_iter();
    told.map(|told| (told.who, told.how, told.failure))
        .collect()
}

fn entry(who: &str, how: &str, failure: &str) -> (String, String, String) {
    (who.to_owned(), how.to_owned(), failure.to_owned())
}

fn mails(capture: &Capture) -> Vec<Mail> {
    let mails = capture.mails.lock().unwrap();
    mails.iter().map(|(_, mail)| mail.clone()).collect()
}

/// The addresses that got an email, in order.
fn mailed(capture: &Capture) -> Vec<String> {
    let mails = mails(capture).into_iter();
    mails.flat_map(|mail| mail.to).collect()
}

fn as_person(sim: &Sim, actor: &Actor, command: impl Into<Command>) -> Outcome {
    sim.ask_as(actor, command.into(), None)
}

// ---- setting up ----

#[test]
fn secrets_are_locked_and_shown_nowhere_and_survive_a_restart_and_a_new_key() {
    let (sim, capture) = start("tell-secrets");
    set_up_email(&sim);
    set_up_slack(&sim);
    let state = std::fs::read_to_string(sim.dir.join("state.json")).unwrap();
    let audit = std::fs::read_to_string(sim.dir.join("audit.jsonl")).unwrap();
    let shown = serde_json::to_string(&sim.data()).unwrap();
    for secret in [PASSWORD, "verysecret"] {
        assert!(!state.contains(secret), "{secret} is in the state");
        assert!(!audit.contains(secret), "{secret} is in the audit log");
        assert!(!shown.contains(secret), "{secret} is in a snapshot");
    }
    assert!(audit.contains("set_up_email") && audit.contains("smtp.example.com"));

    sim.ask(system::Cmd::ConfirmKeyCopy).unwrap();
    sim.ask(system::Cmd::ChangeKey).unwrap();
    let mut sim = sim.restart(true);
    sim.pass(1);
    let channels = sim.data().alerts.channels;
    assert_eq!(
        channels[0].target,
        "smtp.example.com, from havn@example.com"
    );
    assert_eq!(channels[1].target, "hooks.slack.com/…");
    for name in ["Email", "Slack"] {
        let name = name.to_owned();
        sim.ask(Cmd::TestChannel { name }).unwrap();
    }
    sim.pass(1);
    let (account, mail) = capture.mails.lock().unwrap()[0].clone();
    assert_eq!(
        (account.server, account.password.as_str()),
        (server(), PASSWORD)
    );
    assert_eq!(
        mail.to,
        ["tora@example.com"],
        "a test goes to whoever asked"
    );
    assert_eq!(capture.sent.lock().unwrap()[0].0, SLACK);
    let channels = sim.data().alerts.channels;
    assert!(matches!(channels[0].tested, Some((_, true))));
    assert!(matches!(channels[1].tested, Some((_, true))));
}

#[test]
fn channels_are_set_up_on_the_page() {
    let (sim, capture) = start("tell-page");
    let mut h = sim.harness(Route::Attention(AttentionTab::Settings));
    assert!(h.sees("Havn makes no phone calls."), "{}", h.text());
    h.press_in("Slack", "Set up")
        .type_into("Address", SLACK)
        .press("Save")
        .wait(1);
    assert!(h.sees("Slack posts to hooks.slack.com/…"), "{}", h.text());
    h.press_in("Slack", "Send a test").wait(2);
    assert!(h.sees("arrived at"), "{}", h.text());
    let body: serde_json::Value = serde_json::from_str(&capture.sent.lock().unwrap()[0].1).unwrap();
    let text = body["text"].as_str().unwrap();
    assert!(
        text.starts_with("A test message from Havn\nTóra S. sent it"),
        "{text}"
    );

    *capture.failure.lock().unwrap() = Some("Slack answered 404 Not Found".to_owned());
    h.press_in("Slack", "Send a test").wait(2);
    assert!(h.sees("Slack answered 404 Not Found"), "{}", h.text());
    h.press_in("Slack", "Remove")
        .press_in_dialog("Remove Slack");
    h.wait(1);
    assert!(!h.world.data().alerts.channels[1].is_set_up());
    let state = std::fs::read_to_string(h.world.dir.join("state.json")).unwrap();
    assert!(
        !state.contains("hooks.slack.com"),
        "its address is forgotten"
    );
    assert!(h.problems().is_empty(), "{:?}", h.problems());
}

#[test]
fn a_token_never_says_where_alerts_go() {
    let (sim, _capture) = start("tell-token");
    set_up_slack(&sim);
    let made = sim.ask(admin::Cmd::CreateToken {
        name: "ci".into(),
        kind: TokenKind::Ci,
        scope: Scope::Full,
        days: None,
    });
    let secret = made.unwrap().value.unwrap();
    let proof = havn_engine::Proof::Bearer(&secret);
    let token = sim.engine.authenticate(proof, &arrival(HOME)).unwrap();
    let email = Cmd::SetUpEmail {
        server: server(),
        password: PASSWORD.to_owned(),
    };
    let address = Cmd::SetAddress {
        name: "Webhook".to_owned(),
        address: "https://example.net/x".to_owned(),
    };
    for command in [email, address] {
        let refusal = as_person(&sim, &token, command).unwrap_err();
        assert!(refusal.message.contains("a person says where alerts go"));
    }
    let name = "Slack".to_owned();
    let held = as_person(&sim, &token, Cmd::RemoveChannel { name }).unwrap();
    assert!(held.held.is_some(), "a person decides");
    assert!(sim.data().alerts.channels[1].is_set_up());
}

// ---- who is told ----

#[test]
fn every_admin_is_told_by_email_and_in_the_chat_and_that_is_written_down() {
    let (mut sim, capture) = start("tell-everyone");
    invite(&sim, "Marin J.", "marin@example.com");
    set_up_email(&sim);
    set_up_slack(&sim);
    crash_loop(&mut sim);

    assert_eq!(mailed(&capture), ["tora@example.com", "marin@example.com"]);
    let mail = mails(&capture)[0].clone();
    let title = "shop / web is in a restart loop";
    assert_eq!(mail.subject, format!("[local] Critical: {title}"));
    assert!(
        mail.text.contains("Since Sat 19 Dec, 15:58 (UTC)"),
        "{}",
        mail.text
    );
    assert!(
        mail.text.contains("http://localhost:7080/attention\n"),
        "{}",
        mail.text
    );
    assert!(
        mail.text.contains("http://localhost:7080/account"),
        "{}",
        mail.text
    );
    assert_ne!(mail.id, mails(&capture)[1].id);
    assert_eq!(capture.sent.lock().unwrap().len(), 1, "one message for all");
    let everyone = [
        entry("Tóra S.", "Email", ""),
        entry("Tóra S.", "Slack", ""),
        entry("Marin J.", "Slack", ""),
        // One email at a time.
        entry("Marin J.", "Email", ""),
    ];
    assert_eq!(told(&sim), everyone);

    // And that it is over, ten minutes after.
    let rule = RuleKind::RestartLoop;
    sim.ask(Cmd::SetRule { rule, on: false }).unwrap();
    sim.pass(595);
    assert_eq!(mails(&capture).len(), 2);
    sim.pass(10);
    assert_eq!(mails(&capture).len(), 4);
    let over = mails(&capture)[3].clone();
    assert_eq!(over.subject, format!("[local] Over: {title}"));
    assert!(over.text.contains("/attention/alerts\n"), "{}", over.text);
    let posts = capture.sent.lock().unwrap().clone();
    assert_eq!(posts.len(), 2);
    assert!(posts[1].1.contains("Over: "), "{}", posts[1].1);
}

#[test]
fn each_person_s_choices_and_quiet_hours_are_their_own() {
    let (mut sim, capture) = start("tell-choices");
    let marin = invite(&sim, "Marin J.", "marin@example.com");
    let anna = invite(&sim, "Anna P.", "anna@example.com");
    set_up_email(&sim);
    set_up_slack(&sim);
    let (email, chat) = (false, true);
    as_person(&sim, &marin, system::Cmd::SetNotify { email, chat }).unwrap();
    // It is 15:58 in UTC, and past midnight where Anna is.
    let zone = Zone::Browser(9 * 60);
    as_person(&sim, &anna, session::Cmd::SetZone(zone)).unwrap();
    let (on, from, to) = (true, 22, 1);
    let quiet = system::Cmd::SetQuietHours { on, from, to };
    let note = as_person(&sim, &anna, quiet).unwrap().note.unwrap();
    assert_eq!(
        note,
        "Quiet from 22:00 to 01:00. What happens meanwhile is told afterwards."
    );

    crash_loop(&mut sim);
    assert_eq!(mailed(&capture), ["tora@example.com"]);
    assert_eq!(
        told(&sim),
        [
            entry("Tóra S.", "Email", ""),
            entry("Tóra S.", "Slack", ""),
            entry("Marin J.", "Slack", ""),
        ]
    );
    // What waits is kept across a restart, and goes once it is 01:00 there.
    let mut sim = sim.restart(true);
    sim.jump(60);
    assert_eq!(mailed(&capture).len(), 1);
    sim.jump(120);
    sim.pass(5);
    assert_eq!(mailed(&capture), ["tora@example.com", "anna@example.com"]);
    let mail = mails(&capture)[1].clone();
    assert!(
        mail.text.contains("Since Sun 20 Dec, 00:58"),
        "in her own time: {}",
        mail.text
    );
    assert_eq!(capture.sent.lock().unwrap().len(), 1, "the chat has it");
}

#[test]
fn a_failed_deploy_is_only_for_whoever_started_it() {
    let (mut sim, capture) = start("tell-deploy");
    let marin = invite(&sim, "Marin J.", "marin@example.com");
    set_up_email(&sim);
    let name = "Webhook".to_owned();
    let address = "https://example.net/x".to_owned();
    sim.ask(Cmd::SetAddress { name, address }).unwrap();
    let app = || "shop".to_owned();
    sim.ask(apps::Cmd::Create { name: app() }).unwrap();
    let mut setup = sim.data().work.setup("shop");
    setup.source = deploys::Source::Repository;
    setup.repository = "https://github.com/acme/missing".to_owned();
    let source = setup.source_line();
    sim.ask(deploys::Cmd::Configure { setup }).unwrap();
    let deploy = deploys::Cmd::Start {
        app: app(),
        source,
        anyway: false,
    };
    as_person(&sim, &marin, deploy).unwrap();
    sim.pass(10);
    // A day later it still is.
    sim.jump(24 * 3_600);
    sim.pass(3);
    assert_eq!(mailed(&capture), ["marin@example.com", "marin@example.com"]);
    let sent = capture.sent.lock().unwrap();
    let whom = sent.iter().map(|(_, body)| {
        let body: serde_json::Value = serde_json::from_str(body).unwrap();
        body["for"].as_str().unwrap().to_owned()
    });
    assert_eq!(whom.collect::<Vec<_>>(), ["Marin J.", "Marin J."]);
}

#[test]
fn one_failing_channel_holds_up_no_other_and_is_tried_again() {
    let (mut sim, capture) = start("tell-failing");
    set_up_email(&sim);
    set_up_slack(&sim);
    let down = "smtp.example.com did not answer".to_owned();
    *capture.mail_failure.lock().unwrap() = Some(Failure::Channel(down.clone()));
    crash_loop(&mut sim);
    let first = [
        entry("Tóra S.", "Email", &down),
        entry("Tóra S.", "Slack", ""),
    ];
    assert_eq!(told(&sim), first);
    let channels = sim.data().alerts.channels;
    assert_eq!(channels[0].failing, down);
    assert!(channels[1].failing.is_empty());

    // Havn restarts, and the email server is back.
    let mut sim = sim.restart(true);
    *capture.mail_failure.lock().unwrap() = None;
    sim.jump(61);
    sim.pass(3);
    assert_eq!(told(&sim)[2..], [entry("Tóra S.", "Email", "")]);
    assert_eq!(
        capture.sent.lock().unwrap().len(),
        1,
        "nothing is told twice"
    );
    let ids: Vec<String> = mails(&capture).into_iter().map(|mail| mail.id).collect();
    assert_eq!(ids.len(), 2);
    assert_eq!(ids[0], ids[1], "it is the same message");
    assert!(sim.data().alerts.channels[0].failing.is_empty());
}

#[test]
fn an_address_that_is_refused_is_named_and_email_goes_on_working() {
    let (mut sim, capture) = start("tell-refused");
    invite(&sim, "Marin J.", "marin@example.com");
    set_up_email(&sim);
    *capture.refused.lock().unwrap() = Some("tora@example.com".to_owned());
    crash_loop(&mut sim);
    let refused = [
        entry("Tóra S.", "Email", "no such user: tora@example.com"),
        entry("Marin J.", "Email", ""),
    ];
    assert_eq!(told(&sim), refused);
    let data = sim.data();
    assert!(data.alerts.channels[0].failing.is_empty());
    assert!(data.alerts.reaches_someone());
    let h = sim.harness(Route::Attention(AttentionTab::Now));
    assert!(
        h.sees("Email to Tóra S. (no such user: tora@example.com)"),
        "{}",
        h.text()
    );
}

#[test]
fn what_waits_goes_to_a_channel_that_was_set_up_anew() {
    let (mut sim, capture) = start("tell-anew");
    set_up_slack(&sim);
    *capture.failure.lock().unwrap() = Some("Slack answered 410 Gone".to_owned());
    crash_loop(&mut sim);
    let name = || "Slack".to_owned();
    sim.ask(Cmd::RemoveChannel { name: name() }).unwrap();
    sim.jump(120);
    assert_eq!(told(&sim).len(), 1, "there is nowhere to send it");
    *capture.failure.lock().unwrap() = None;
    let mut sim = sim.restart(true);
    set_up_slack(&sim);
    sim.pass(1);
    assert_eq!(told(&sim)[1..], [entry("Tóra S.", "Slack", "")]);
}

#[test]
fn an_alert_taken_on_and_given_back_is_told_when_quiet_hours_end() {
    let (mut sim, capture) = start("tell-given-back");
    set_up_email(&sim);
    // It is 15:58.
    let (on, from, to) = (true, 15, 16);
    sim.ask(system::Cmd::SetQuietHours { on, from, to })
        .unwrap();
    crash_loop(&mut sim);
    let id = alert(&sim).id;
    sim.ask(Cmd::Acknowledge { id }).unwrap();
    sim.pass(2);
    sim.ask(Cmd::Reopen { id }).unwrap();
    sim.pass(2);
    let turn = |sim: &Sim, on| {
        let name = "Email".to_owned();
        sim.ask(Cmd::SetChannel { name, on }).unwrap();
    };
    turn(&sim, false);
    sim.jump(180);
    assert!(mailed(&capture).is_empty(), "it is off now");
    turn(&sim, true);
    sim.pass(1);
    assert_eq!(mailed(&capture), ["tora@example.com"]);
}

/// Takes its time, and counts what it sent.
#[derive(Debug, Default)]
struct Slow(AtomicUsize);

impl Notifier for Slow {
    fn post_json<'a>(&'a self, _channel: ChannelKind, _url: &'a str, _body: &'a str) -> Sent<'a> {
        Box::pin(async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
    }

    fn send_mail<'a>(&'a self, _account: &'a MailAccount, _mail: &'a Mail) -> Sent<'a> {
        Box::pin(async { Err(Failure::Channel("not in this test".to_owned())) })
    }
}

#[test]
fn a_stop_waits_for_the_answer_so_nothing_is_sent_again() {
    let (mut sim, capture) = start("tell-stop");
    set_up_slack(&sim);
    *capture.failure.lock().unwrap() = Some("down".to_owned());
    crash_loop(&mut sim);
    let slow = Arc::<Slow>::default();
    let sender: Arc<dyn Notifier> = slow.clone();
    let mut sim = sim.restart_set(|config| {
        config.notifier = Some(sender);
        config.settle = Settle::Background;
    });
    // The next try is due, and Havn is stopped while it is on its way.
    sim.jump(61);
    assert_eq!(slow.0.load(Ordering::SeqCst), 0);
    sim.stop();
    assert_eq!(slow.0.load(Ordering::SeqCst), 1);
    let mut sim = sim.restart_set(|_| {});
    sim.jump(700);
    sim.stop();
    assert_eq!(slow.0.load(Ordering::SeqCst), 1);
    assert_eq!(
        told(&sim),
        [
            entry("Tóra S.", "Slack", "down"),
            entry("Tóra S.", "Slack", "")
        ]
    );
}

// ---- invitations ----

#[test]
fn an_invitation_is_sent_by_email_once_there_is_a_server() {
    let (sim, capture) = start("tell-invite");
    set_up_email(&sim);
    // Alerts by email are off; invitations go out all the same.
    let name = "Email".to_owned();
    sim.ask(Cmd::SetChannel { name, on: false }).unwrap();
    let mut h = sim.harness(Route::Admin(AdminTab::People));
    h.press("Invite a person")
        .type_into("Email", "rannva@example.com")
        .press("Send invitation")
        .wait(1);
    assert!(
        h.sees("Invited rannva@example.com. The link was sent to them by email. It works once, for 7 days."),
        "{}",
        h.text()
    );
    assert!(h.problems().is_empty(), "{:?}", h.problems());
    let mail = mails(&capture)[0].clone();
    assert_eq!(mail.to, ["rannva@example.com"]);
    assert_eq!(mail.subject, "[local] Tóra S. invites you to Havn");
    let link = mail
        .text
        .lines()
        .find(|line| line.contains("#link="))
        .unwrap();
    assert!(h.sees(link), "the same link, to pass on");
    assert!(mail.html.contains(link));
    let state = std::fs::read_to_string(h.world.dir.join("state.json")).unwrap();
    assert!(
        !state.contains(&secret_of(link)),
        "only the link's hash is kept"
    );
    let mut key = Authenticator::new("rannva");
    let signed = join(&h.world, &mut key, link, "Rannvá D.", None);
    signed.outcome.unwrap();
}

#[test]
fn a_new_link_for_somebody_who_is_here_does_not_invite_them() {
    let (sim, capture) = start("tell-link");
    set_up_email(&sim);
    let email = "tora@example.com".to_owned();
    let command = admin::Cmd::LinkPerson {
        email: email.clone(),
    };
    sim.ask(command).unwrap();
    assert!(mails(&capture).is_empty(), "whoever asked hands it over");
    sim.ask(admin::Cmd::ResendInvitation { email }).unwrap();
    let mail = mails(&capture)[0].clone();
    assert_eq!(
        mail.subject,
        "[local] Tóra S. made you a link to sign in to Havn"
    );
    assert!(
        mail.text.contains("You are an admin there already."),
        "{}",
        mail.text
    );
    assert!(!mail.text.contains("accepts"), "{}", mail.text);
}

#[test]
fn an_invitation_that_could_not_be_mailed_says_why_and_hands_over_the_link() {
    let (sim, capture) = start("tell-invite-fails");
    set_up_email(&sim);
    let why = "smtp.example.com did not answer".to_owned();
    *capture.mail_failure.lock().unwrap() = Some(Failure::Channel(why));
    let email = "rannva@example.com".to_owned();
    let receipt = sim
        .ask(admin::Cmd::Invite {
            email: email.clone(),
        })
        .unwrap();
    assert_eq!(
        receipt.note.unwrap(),
        "Invited rannva@example.com. The email with the link was not sent: smtp.example.com did not answer. Give them the link yourself. It works once, for 7 days."
    );
    assert!(receipt.value.unwrap().contains("#link="));

    let why = "smtp.example.com has the message and did not say whether it takes it".to_owned();
    *capture.mail_failure.lock().unwrap() = Some(Failure::Unsure(why));
    let email_again = email.clone();
    let receipt = sim
        .ask(admin::Cmd::ResendInvitation { email: email_again })
        .unwrap();
    assert_eq!(
        receipt.note.unwrap(),
        "A new link for rannva@example.com. It is not certain that the email with the link was sent: smtp.example.com has the message and did not say whether it takes it. Ask them, or give them the link yourself. The old link no longer works."
    );

    *capture.mail_failure.lock().unwrap() = None;
    let receipt = sim.ask(admin::Cmd::ResendInvitation { email }).unwrap();
    assert_eq!(
        receipt.note.unwrap(),
        "A new link for rannva@example.com. The link was sent to them by email. The old link no longer works."
    );
    let refusal = sim.ask(admin::Cmd::Invite {
        email: "marin".into(),
    });
    assert_eq!(refusal.unwrap_err().why, Why::Invalid);
    assert_eq!(mails(&capture).len(), 3, "a refused one sends nothing");
}

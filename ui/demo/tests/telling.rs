//! Telling people: setting up where alerts go, who is told and when, and
//! what an invitation says about its email.

#![allow(clippy::unwrap_used)]

use havn_ui_core::data::alerts::{Alert, Cmd, Status};
use havn_ui_core::data::system::Cmd as SystemCmd;
use havn_ui_core::data::{Backend, Command, Event};
use havn_ui_core::kit::Part;
use havn_ui_core::route::{AdminTab, AttentionTab};
use havn_ui_core::screens::channels;
use havn_ui_core::{Action, Route};
use havn_ui_demo::{Harness, Scenario};

const SETTINGS: Route = Route::Attention(AttentionTab::Settings);

fn sound(h: &Harness) {
    let problems: Vec<String> = h.problems().iter().map(ToString::to_string).collect();
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// What is wrong with the field labelled `label`, as shown under it.
fn error_at(h: &Harness, label: &str) -> String {
    let mut error = None;
    h.frame().walk(&mut |part| {
        if let Part::Field(field) = part
            && field.label == label
        {
            error = field.error.clone();
        }
    });
    error.unwrap_or_default()
}

/// Sends `command` past the page, and returns what it was answered.
fn send(h: &mut Harness, command: impl Into<Command>) -> String {
    h.world.submit(9_999, command.into());
    for event in h.world.advance(1_000) {
        if let Event::Done { id: 9_999, outcome } = event {
            return outcome.unwrap().note.unwrap_or_default();
        }
    }
    panic!("the command was not answered");
}

fn alert(h: &Harness, key: &str) -> Alert {
    let mut alerts = h.world.data.alerts.alerts.iter();
    alerts.find(|alert| alert.key == key).cloned().unwrap()
}

/// How `who` was reached about the alert `key`, in order.
fn reached(h: &Harness, key: &str, who: &str) -> Vec<String> {
    let alert = alert(h, key);
    let told = alert.told.into_iter();
    told.filter(|told| told.who == who && told.failure.is_empty())
        .map(|told| told.how)
        .collect()
}

#[test]
fn a_chat_is_set_up_with_its_address_which_is_never_shown_again() {
    let mut h = Harness::at(SETTINGS);
    h.press_in("Mattermost", "Set up").press("Save");
    assert!(error_at(&h, "Address").starts_with("Give the address"));
    h.type_into("Address", "https://hooks.slack.com/services/T0/B0/x")
        .press("Save");
    assert_eq!(
        error_at(&h, "Address"),
        "That is an address of Slack. Set it up as Slack."
    );
    assert_eq!(h.sent(), vec![], "nothing is sent that would be refused");

    h.type_into("Address", " https://chat.example.com/hooks/verysecret ")
        .press("Save")
        .wait(1);
    assert!(h.sees("Mattermost posts to chat.example.com/…. Send a test to see that it arrives."));
    assert!(!h.text().contains("verysecret"), "{}", h.text());
    assert!(h.world.data.alerts.channels[3].on);
    sound(&h);
    h.press_in("Mattermost", "Send a test").wait(1);
    assert!(h.sees("A test message was sent to chat.example.com/… through Mattermost."));
}

#[test]
fn the_email_server_is_checked_field_by_field_and_its_password_can_stay() {
    let mut h = Harness::at(SETTINGS);
    h.press_in("Email", "Change")
        .type_into("Encryption", "tls")
        .type_into("Sent from", "havn")
        .press("Save");
    assert!(error_at(&h, "Sent from").contains("is not an email address"));
    h.type_into("Sent from", "alerts@example.com").press("Save");
    let sent = h.sent();
    let [Command::Alerts(Cmd::SetUpEmail { server, password })] = &sent[..] else {
        panic!("{sent:?}")
    };
    assert_eq!((server.port, password.as_str()), (465, ""), "{server:?}");
    h.wait(1);
    assert!(h.sees("smtp.example.com, from alerts@example.com"));

    // A password is not sent to a server it was not given for.
    h.press_in("Email", "Change")
        .type_into("Email server", "smtp.example.net")
        .press("Save");
    assert!(error_at(&h, "Password").contains("A user needs a password"));
    sound(&h);
}

#[test]
fn a_channel_is_removed_after_asking_and_says_what_stops() {
    let mut h = Harness::at(SETTINGS);
    h.press_in("Email", "Remove");
    assert!(h.sees("sending the links of invitations"), "{}", h.text());
    h.press_in_dialog("Remove Email").wait(1);
    assert!(h.world.data.alerts.mail.is_none());
    h.open(Route::Account);
    assert!(h.sees("No email server is set up yet, so nothing is sent."));
    h.open(Route::Admin(AdminTab::People))
        .press("Invite a person");
    assert!(h.sees("because no email server is set up"), "{}", h.text());
    h.type_into("Email", "nina@example.com")
        .press("Send invitation")
        .wait(1);
    assert!(h.sees("No email server is set up, so give them the link yourself."));
    sound(&h);
}

#[test]
fn what_was_given_when_havn_started_cannot_be_changed_on_the_page() {
    let mut h = Harness::at(SETTINGS);
    h.world.data.alerts.channels[2].at_start = true;
    h.wait(1);
    assert!(h.sees("hooks.example.com/…, given with --alert-webhook"));
    h.press_in("Webhook", "Send a test").wait(1);
    let change: Action =
        channels::Msg::Remove(havn_ui_core::data::alerts::channels::ChannelKind::Webhook).into();
    let mut enabled = None;
    h.frame().walk(&mut |part| {
        if let Part::Button(button) = part
            && button.action == change
        {
            enabled = Some(button.is_enabled());
        }
    });
    assert_eq!(enabled, Some(false));
    sound(&h);
}

#[test]
fn an_invitation_whose_email_fails_still_hands_over_the_link() {
    let mut h = Harness::at(Route::Admin(AdminTab::People));
    h.happen(Scenario::Named("The email server stops answering"));
    h.press("Invite a person")
        .type_into("Email", "nina@example.com")
        .press("Send invitation")
        .wait(1);
    assert!(
        h.sees("The email with the link was not sent: smtp.example.com did not answer within 10 seconds. Give them the link yourself."),
        "{}",
        h.text()
    );
    assert!(h.sees("#link="));
}

#[test]
fn each_person_s_choice_counts_and_nobody_else_s() {
    let mut h = Harness::at(Route::Account);
    let (email, chat) = (false, false);
    send(&mut h, SystemCmd::SetNotify { email, chat });
    h.happen(Scenario::NodeStopsReporting("tor-2".into()))
        .wait(65);
    let key = "server-silent:tor-2";
    assert_eq!(reached(&h, key, "Tóra S."), Vec::<String>::new());
    assert_eq!(reached(&h, key, "Marin J."), ["Email", "Slack"]);
    assert_eq!(reached(&h, key, "Every admin"), ["Webhook"]);
}

#[test]
fn quiet_hours_hold_an_email_until_they_end() {
    let mut h = Harness::at(Route::Account);
    // It is 15:58 for Tóra.
    let (on, from, to) = (true, 15, 17);
    let note = send(&mut h, SystemCmd::SetQuietHours { on, from, to });
    assert_eq!(
        note,
        "Quiet from 15:00 to 17:00. What happens meanwhile is told afterwards. A critical alert while you are on call still gets through."
    );
    h.happen(Scenario::NodeStopsReporting("tor-2".into()))
        .wait(65);
    let key = "server-silent:tor-2";
    assert_eq!(reached(&h, key, "Tóra S."), Vec::<String>::new());
    assert_eq!(reached(&h, key, "Marin J."), ["Email", "Slack"]);
    h.wait(3_700);
    assert_eq!(reached(&h, key, "Tóra S."), ["Email"], "it is after 17:00");
    assert_eq!(reached(&h, key, "Marin J."), ["Email", "Slack"], "once");
}

#[test]
fn an_alert_given_back_in_quiet_hours_is_still_told_when_they_end() {
    let mut h = Harness::at(Route::Account);
    let (on, from, to) = (true, 15, 17);
    send(&mut h, SystemCmd::SetQuietHours { on, from, to });
    h.happen(Scenario::NodeStopsReporting("tor-2".into()))
        .wait(65);
    let key = "server-silent:tor-2";
    let id = alert(&h, key).id;
    send(&mut h, Cmd::Acknowledge { id });
    h.wait(10);
    send(&mut h, Cmd::Reopen { id });
    h.wait(3_700);
    assert_eq!(reached(&h, key, "Tóra S."), ["Email"]);
}

#[test]
fn whoever_was_told_is_told_that_it_is_over() {
    let mut h = Harness::at(Route::Attention(AttentionTab::Now));
    h.happen(Scenario::NodeStopsReporting("tor-2".into()))
        .wait(65);
    let key = "server-silent:tor-2";
    h.happen(Scenario::NodeReturns("tor-2".into())).wait(300);
    assert!(matches!(alert(&h, key).status, Status::Resolved { .. }));
    assert_eq!(
        reached(&h, key, "Marin J."),
        ["Email", "Slack"],
        "it may come back"
    );
    h.wait(310);
    let twice = ["Email", "Slack", "Email", "Slack"];
    assert_eq!(reached(&h, key, "Marin J."), twice);
    h.wait(700);
    assert_eq!(reached(&h, key, "Marin J."), twice, "and that is all");
}

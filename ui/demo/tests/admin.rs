//! The admin pages for people and access: people, tokens, sessions
//! and the audit log. Every flow, the things that go wrong in each, and an
//! exploration of each page that presses whatever can be pressed.

#![allow(clippy::unwrap_used)]

use havn_ui_core::data::Command;
use havn_ui_core::data::admin::{Cmd, RequestState, Scope, TokenKind};
use havn_ui_core::data::audit;
use havn_ui_core::data::session::{self, Joining, Session};
use havn_ui_core::kit::Part;
use havn_ui_core::route::AdminTab;
use havn_ui_core::screens::people;
use havn_ui_core::{Action, Route};
use havn_ui_demo::{Harness, Report, Scenario, World};

fn at(tab: AdminTab) -> Harness {
    Harness::at(Route::Admin(tab))
}

fn first_day(tab: AdminTab) -> Harness {
    Harness::with(World::first_run(), Route::Admin(tab))
}

fn admin(command: Cmd) -> Vec<Command> {
    vec![Command::Admin(command)]
}

/// What is written under the field with this label, if anything.
fn error_of(h: &Harness, label: &str) -> Option<String> {
    let frame = h.frame();
    let mut error = None;
    frame.walk(&mut |part| {
        if let Part::Field(field) = part
            && field.label == label
        {
            error = field.error.clone();
        }
    });
    error
}

/// The keys of the rows of the table whose first column has this heading.
fn rows_of(h: &Harness, first_column: &str) -> Vec<String> {
    let frame = h.frame();
    let mut keys = Vec::new();
    frame.walk(&mut |part| {
        if let Part::Table(table) = part
            && table
                .columns
                .first()
                .is_some_and(|column| column.label == first_column)
        {
            keys = table.rows.iter().map(|row| row.key.clone()).collect();
        }
    });
    keys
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

fn clean(name: &str, harness: &Harness, states: usize, depth: usize) -> Report {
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

fn reached(name: &str, report: &Report, commands: &[&str]) {
    for command in commands {
        assert!(
            report.commands.contains(command),
            "{name}: {command} was never sent: {:?}",
            report.commands
        );
    }
}

// ---- people ----

#[test]
fn everyone_is_an_admin_and_no_role_is_mentioned_anywhere() {
    for tab in [
        AdminTab::People,
        AdminTab::Tokens,
        AdminTab::Sessions,
        AdminTab::Audit,
    ] {
        let h = at(tab);
        assert!(
            !h.text().to_lowercase().contains(" role"),
            "{tab:?} talks about roles"
        );
        sound(&h);
    }
    let h = at(AdminTab::People);
    assert!(
        h.sees("4 people can sign in. Everyone here is an admin"),
        "{}",
        h.text()
    );
    assert!(h.sees("Tóra S. (you)"));
}

#[test]
fn inviting_a_person_puts_an_invitation_in_the_list() {
    let mut h = at(AdminTab::People);
    h.press("Invite a person");
    assert_eq!(
        error_of(&h, "Email"),
        None,
        "nothing is called out before anything is typed"
    );
    h.type_into("Email", " Nina@Example.com ")
        .press("Send invitation");
    assert_eq!(
        h.sent(),
        admin(Cmd::Invite {
            email: "nina@example.com".into(),
        })
    );
    h.wait(1);
    assert!(
        h.button("Send invitation").is_none(),
        "the form closes once it is sent"
    );
    assert_eq!(rows_of(&h, "Invited")[0], "nina@example.com");
    assert!(h.sees("The link was sent to them by email. It works once, for 7 days."));
    // The link is shown once, for the person who invited to pass on.
    assert!(h.sees("The invitation link for nina@example.com"));
    assert!(h.sees("#link="));
    sound(&h);
    h.press("I have passed it on");
    assert!(!h.sees("#link="));
    h.open(Route::Fleet).open(Route::Admin(AdminTab::People));
    assert!(!h.sees("#link="), "nothing can show it again");
}

#[test]
fn an_invitation_that_cannot_be_sent_says_why_and_sends_nothing() {
    let mut h = at(AdminTab::People);
    h.press("Invite a person").press("Send invitation");
    assert_eq!(
        error_of(&h, "Email").unwrap(),
        "Type the person's email address."
    );

    for (typed, expected) in [
        ("nina", "is not an email address"),
        (
            "marin@example.com",
            "Marin J. already has the address marin@example.com.",
        ),
        ("rannva@example.com", "already has an invitation"),
        ("oli@example.net", "expired. Make a new link for it"),
    ] {
        h.type_into("Email", typed).press("Send invitation");
        let error = error_of(&h, "Email").unwrap_or_default();
        assert!(error.contains(expected), "{typed}: {error}");
    }
    assert!(h.sent().is_empty());
}

#[test]
fn an_address_someone_else_invited_meanwhile_is_refused_at_the_field() {
    let mut h = at(AdminTab::People);
    h.press("Invite a person")
        .type_into("Email", "nina@example.com")
        .press("Send invitation");
    // A colleague's invitation to the same address lands first.
    let theirs = h.world.data.admin.invitations[0].clone();
    h.world
        .data
        .admin
        .invitations
        .push(havn_ui_core::data::admin::Invitation {
            email: "nina@example.com".into(),
            ..theirs
        });
    h.wait(1);
    assert!(h.button("Send invitation").is_some(), "the form stays open");
    assert!(
        error_of(&h, "Email")
            .unwrap()
            .contains("already has an invitation")
    );
    assert_eq!(
        h.world
            .data
            .admin
            .invitations
            .iter()
            .filter(|i| i.email == "nina@example.com")
            .count(),
        1
    );
}

#[test]
fn an_expired_invitation_says_so_and_can_be_sent_again() {
    let mut h = at(AdminTab::People);
    assert!(h.sees("expired 2 d ago"), "{}", h.text());
    h.press_in("oli@example.net", "New link");
    assert_eq!(
        h.sent(),
        admin(Cmd::ResendInvitation {
            email: "oli@example.net".into()
        })
    );
    h.wait(1);
    assert!(!h.sees("expired 2 d ago"));
    assert!(h.sees("The old link no longer works."));
    assert!(
        h.sees("The invitation link for oli@example.net"),
        "{}",
        h.text()
    );
}

#[test]
fn revoking_an_invitation_that_was_just_accepted_says_what_happened() {
    let mut h = at(AdminTab::People);
    h.press_in("rannva@example.com", "Revoke");
    h.world
        .apply(Scenario::Named("Rannvá accepts her invitation"));
    h.wait(1);
    assert!(
        h.sees("It was accepted or revoked meanwhile"),
        "{}",
        h.text()
    );
    assert!(h.sees("5 people can sign in"));
    assert!(h.sees("Rannvá D."));
    assert!(!rows_of(&h, "Invited").contains(&"rannva@example.com".to_owned()));
    sound(&h);
}

#[test]
fn removing_a_person_asks_first_and_says_exactly_what_happens() {
    let mut h = at(AdminTab::People);
    h.press_in("Jógvan H.", "Remove");
    assert!(h.sent().is_empty(), "asking sends nothing");
    let text = h.text();
    assert!(text.contains("Remove Jógvan H.?"));
    for line in [
        "Their sessions, in the browser and in the CLI.",
        "They can no longer get in",
        "Deploys and jobs they started.",
        "in the audit log, under their name",
        "Tokens Jógvan H. made for machines keep working: grafana-read, backup-check",
    ] {
        assert!(text.contains(line), "missing \"{line}\" in {text}");
    }
    h.press("Cancel");
    assert!(h.frame().page.dialog.is_none());

    h.press_in("Jógvan H.", "Remove").press("Remove Jógvan H.");
    assert_eq!(
        h.sent(),
        admin(Cmd::RemovePerson {
            name: "Jógvan H.".into()
        })
    );
    h.wait(1);
    assert!(!rows_of(&h, "Person").contains(&"Jógvan H.".to_owned()));
    assert!(
        h.world.data.admin.token("grafana-read").is_some(),
        "tokens made for machines stay"
    );
    assert!(
        h.world
            .data
            .audit
            .iter()
            .any(|entry| entry.who == "Jógvan H."),
        "what they did stays on record"
    );
}

#[test]
fn nobody_removes_themselves() {
    let mut h = at(AdminTab::People);
    let remove = h.button("Remove").unwrap();
    assert!(!remove.is_enabled());
    assert!(format!("{:?}", remove.ready).contains("cannot remove yourself"));

    // Asked anyway, by whatever means: no question opens, and the server says no.
    h.act(Action::from(people::Msg::Ask(people::Asking::Remove(
        "Tóra S.".into(),
    ))));
    assert!(h.frame().page.dialog.is_none());
    h.act(Action::from(people::Msg::Yes)).wait(1);
    assert!(h.sees("You cannot remove yourself"));
    assert!(h.world.data.admin.person("Tóra S.").is_some());
}

// ---- what an agent asked for ----

#[test]
fn denying_an_agent_changes_nothing_and_is_the_choice_that_stands_out() {
    let mut h = at(AdminTab::People);
    assert!(h.sees("An agent can never approve"));
    let deny = h.button("Deny").unwrap();
    assert_eq!(deny.look, havn_ui_core::kit::Look::Primary);
    h.press_in("request 1", "Deny");
    assert_eq!(h.sent(), admin(Cmd::DenyRequest { id: 1 }));
    h.wait(1);
    assert!(h.world.data.app("legacy-export").is_some());
    assert!(h.sees("denied"));
    assert!(h.sees("by Tóra S."));
    assert!(
        h.button("Deny").is_none(),
        "a decided request cannot be decided again"
    );
    let entry = &h.world.data.audit[0];
    assert_eq!(
        (entry.action.as_str(), entry.who.as_str()),
        ("deny_request", "Tóra S.")
    );
    let told = &h.world.data.audit[1];
    assert_eq!(told.who, "ops-agent");
    assert_eq!(
        told.result,
        audit::Result::Denied("Tóra S. said no.".into())
    );
}

#[test]
fn approving_an_agent_asks_first_and_then_really_deletes() {
    let mut h = at(AdminTab::People);
    h.press_in("request 1", "Approve");
    assert!(h.sent().is_empty(), "asking sends nothing");
    assert!(h.sees("Let ops-agent delete the app legacy-export?"));
    assert!(h.sees("Nothing of it is running"));
    assert!(h.sees("Databases, their backups, backups of volumes, and every other app."));
    h.press("Approve and delete legacy-export");
    assert_eq!(h.sent(), admin(Cmd::ApproveRequest { id: 1 }));
    h.wait(1);
    assert!(h.world.data.app("legacy-export").is_none());
    assert!(h.sees("approved"));
    let deletion = h
        .world
        .data
        .audit
        .iter()
        .find(|entry| entry.action == "delete_app")
        .unwrap();
    assert_eq!(deletion.who, "ops-agent");
    assert_eq!(deletion.result, audit::Result::Succeeded);
    assert!(deletion.detail.starts_with("Tóra S. approved."));
    sound(&h);
}

#[test]
fn approving_something_that_runs_says_that_it_stops() {
    let mut h = at(AdminTab::People);
    h.happen(Scenario::Named("An agent asks to delete docs"))
        .wait(1);
    assert_eq!(rows_of(&h, "Who asks"), ["request 2", "request 1"]);
    h.press_in("request 2", "Approve");
    assert!(h.sees("docs is running."), "{}", h.text());
    assert!(h.sees(
        "Its 1 container stops, and visitors get an error at once. Its releases, variables, domains, jobs, logs and pushed code go."
    ));
    h.press("Approve and delete docs").wait(5);
    assert!(h.world.data.app("docs").is_none());
    assert_eq!(h.world.data.cluster.of_app("docs").count(), 0);
}

#[test]
fn a_request_about_something_that_is_gone_has_nothing_left_to_decide() {
    let mut h = at(AdminTab::People);
    h.press_in("request 1", "Approve");
    assert!(h.frame().page.dialog.is_some());
    h.happen(Scenario::ColleagueDeletes("legacy-export".into()))
        .wait(1);
    assert!(
        h.frame().page.dialog.is_none(),
        "the question closes by itself"
    );
    assert!(h.sees("nothing left to decide"));
    assert!(
        h.sees("legacy-export no longer exists. Marin J. deleted it meanwhile."),
        "{}",
        h.text()
    );
    assert!(h.button("Deny").is_none() && h.button("Approve").is_none());
    sound(&h);
}

#[test]
fn a_request_someone_else_just_approved_cannot_be_approved_again() {
    let mut h = at(AdminTab::People);
    h.press_in("request 1", "Approve")
        .press("Approve and delete legacy-export");
    // Jógvan's approval lands a moment before this one.
    let now = h.world.now();
    h.world.data.admin.requests[0].state = RequestState::Approved {
        by: "Jógvan H.".into(),
        at: now,
    };
    h.wait(1);
    assert!(
        h.sees("Jógvan H. already approved this request."),
        "{}",
        h.text()
    );
    assert!(
        h.world.data.app("legacy-export").is_some(),
        "nothing is deleted twice or by the second approval"
    );
}

#[test]
fn a_request_lapses_when_the_agents_token_is_revoked() {
    let mut h = at(AdminTab::Tokens);
    h.press_in("ops-agent", "Revoke");
    assert!(h.sees("what it asked for and still waits is dropped"));
    h.press("Revoke ops-agent").wait(2);
    h.open(Route::Admin(AdminTab::People));
    assert!(
        h.sees("the token ops-agent was revoked, so what it asked for no longer stands."),
        "{}",
        h.text()
    );
    assert!(h.button("Approve").is_none());
    assert!(h.world.data.app("legacy-export").is_some());
}

// ---- tokens ----

#[test]
fn the_token_list_calls_out_what_needs_attention() {
    let h = at(AdminTab::Tokens);
    let text = h.text();
    for line in [
        "in 5 d",
        "Replace it before then.",
        "expired 1 d ago",
        "Its nightly image push to booking-api at 02:00 was refused.",
        "never",
        "92 d ago",
        "Revoke it if nothing needs it.",
        "old-billing (deleted)",
        "most of what destroys something waits for a person",
        "Approve a request, its own or another agent's.",
    ] {
        assert!(text.contains(line), "missing \"{line}\" in {text}");
    }
    sound(&h);
}

#[test]
fn the_page_tells_how_to_connect_an_agent() {
    let h = at(AdminTab::Tokens);
    assert!(h.sees("https://havn.example.com/mcp"));
    let mut configuration = None;
    h.frame().walk(&mut |part| {
        if let Part::Label(label) = part
            && label.contains("mcpServers")
        {
            configuration = Some(label.to_owned());
        }
    });
    let configuration: serde_json::Value = serde_json::from_str(&configuration.unwrap()).unwrap();
    let havn = &configuration["mcpServers"]["havn"];
    assert_eq!(havn["url"], "https://havn.example.com/mcp");
    assert_eq!(havn["headers"]["Authorization"], "Bearer <token>");
}

#[test]
fn creating_a_token_shows_its_secret_once() {
    let mut h = at(AdminTab::Tokens);
    h.press("Create a token")
        .type_into("Name", "CI-Docs")
        .type_into("May", "deploy")
        .press("docs")
        .press("Create token");
    assert_eq!(
        h.sent(),
        admin(Cmd::CreateToken {
            name: "ci-docs".into(),
            kind: TokenKind::Ci,
            scope: Scope::Deploy(vec!["docs".into()]),
            days: Some(90)
        })
    );
    h.wait(1);
    assert!(h.sees("The secret of ci-docs"), "{}", h.text());
    assert!(h.sees("havn_ci_"));
    assert!(h.sees("This is the only time it is shown"));
    assert!(h.sent().is_empty(), "the secret came with the answer");
    sound(&h);

    h.press("I have copied it");
    assert!(!h.sees("havn_ci_"));
    assert_eq!(rows_of(&h, "Token")[0], "ci-docs");
    assert!(h.sees("never used"));
}

#[test]
fn a_secret_that_was_on_screen_is_gone_after_leaving_the_page() {
    let mut h = at(AdminTab::Tokens);
    h.press("Create a token")
        .type_into("Name", "probe")
        .press("Create token")
        .wait(2);
    assert!(h.sees("havn_ci_"));
    h.open(Route::Fleet).open(Route::Admin(AdminTab::Tokens));
    assert!(!h.sees("havn_ci_"), "nothing can show it again");
    assert!(!h.sees("has not been shown yet"));
    assert!(
        h.world.data.admin.token("probe").is_some(),
        "the token itself is there, to be revoked"
    );
}

#[test]
fn a_secret_made_after_the_page_was_left_is_gone_and_that_is_said() {
    let mut h = at(AdminTab::Tokens);
    h.press("Create a token")
        .type_into("Name", "probe")
        .press("Create token");
    // Away before the answer arrives.
    h.open(Route::Fleet).wait(1);
    assert!(
        h.sees("The token probe was made after you left its page, so its secret was never shown"),
        "{}",
        h.text()
    );
    h.open(Route::Admin(AdminTab::Tokens));
    assert!(!h.sees("havn_ci_"));
    assert!(
        h.world.data.admin.token("probe").is_some(),
        "it can be revoked"
    );
    sound(&h);
}

#[test]
fn a_token_that_cannot_be_made_says_why_and_sends_nothing() {
    let mut h = at(AdminTab::Tokens);
    h.press("Create a token");
    assert_eq!(error_of(&h, "Name"), None);
    h.press("Create token");
    assert!(
        error_of(&h, "Name")
            .unwrap()
            .contains("Give the token a name")
    );
    h.type_into("Name", "ci-shop");
    assert_eq!(
        error_of(&h, "Name").unwrap(),
        "There is already a token called ci-shop."
    );
    h.type_into("Name", "Not valid!");
    assert!(
        error_of(&h, "Name")
            .unwrap()
            .contains("Lower-case letters, digits and dashes")
    );

    h.type_into("Name", "ci-new")
        .type_into("May", "deploy")
        .press("Create token");
    assert!(h.sees("Choose at least one app, or pick another scope."));
    assert!(h.sent().is_empty());

    h.type_into("Expires after", "never");
    assert!(h.sees("A token that never expires is a key nobody ever changes."));
    h.type_into("May", "full");
    assert!(h.sees("Choose it only for something you would hand your own login."));
}

#[test]
fn an_app_deleted_while_the_form_is_open_is_left_out_of_the_scope() {
    let mut h = at(AdminTab::Tokens);
    h.press("Create a token")
        .type_into("Name", "ci-two")
        .type_into("May", "deploy")
        .press("docs")
        .press("shop");
    h.happen(Scenario::ColleagueDeletes("docs".into())).wait(1);
    h.press("Create token");
    assert_eq!(
        h.sent(),
        admin(Cmd::CreateToken {
            name: "ci-two".into(),
            kind: TokenKind::Ci,
            scope: Scope::Deploy(vec!["shop".into()]),
            days: Some(90)
        })
    );

    // Deleted between sending and arriving: the server refuses, the form stays.
    let mut h = at(AdminTab::Tokens);
    h.press("Create a token")
        .type_into("Name", "ci-one")
        .type_into("May", "deploy")
        .press("docs")
        .press("Create token");
    h.world.apply(Scenario::ColleagueDeletes("docs".into()));
    h.wait(1);
    assert!(
        h.sees("docs no longer exists. Take it out of the token's apps."),
        "{}",
        h.text()
    );
    assert!(h.button("Create token").is_some());
    assert!(h.world.data.admin.token("ci-one").is_none());
}

#[test]
fn a_token_whose_apps_are_all_gone_says_it_can_do_nothing() {
    let mut h = at(AdminTab::Tokens);
    h.happen(Scenario::ColleagueDeletes("reports".into()))
        .wait(1);
    assert!(h.sees("reports (deleted)"));
    assert!(h.sees("nothing any more: its apps are gone"));
    sound(&h);
}

#[test]
fn revoking_a_token_asks_first_and_cannot_be_undone() {
    let mut h = at(AdminTab::Tokens);
    h.press_in("ci-shop", "Revoke");
    assert!(h.sent().is_empty());
    assert!(h.sees("Deploys to shop, shop-pr-212 with this token are refused from now on."));
    assert!(h.sees("A revoked token never works again."));
    h.press("Revoke ci-shop");
    assert_eq!(
        h.sent(),
        admin(Cmd::RevokeToken {
            name: "ci-shop".into()
        })
    );
    h.wait(1);
    assert!(!rows_of(&h, "Token").contains(&"ci-shop".to_owned()));

    // Revoked by someone else while the question was open: it closes.
    h.press_in("ci-booking", "Revoke");
    h.world
        .data
        .admin
        .tokens
        .retain(|token| token.name != "ci-booking");
    h.wait(1);
    assert!(h.frame().page.dialog.is_none());
}

#[test]
fn revoking_the_token_whose_secret_is_on_screen_takes_the_secret_away() {
    let mut h = at(AdminTab::Tokens);
    h.press("Create a token")
        .type_into("Name", "oops")
        .press("Create token")
        .wait(2);
    assert!(h.sees("havn_ci_"));
    h.press_in("oops", "Revoke").press("Revoke oops").wait(1);
    assert!(!h.sees("havn_ci_"));
    assert!(!h.sees("The secret of oops"));
}

// ---- sessions ----

#[test]
fn the_session_length_can_be_changed() {
    let mut h = at(AdminTab::Sessions);
    h.press("8 hours");
    assert_eq!(h.sent(), admin(Cmd::SetSessionHours(8)));
    h.wait(1);
    assert_eq!(h.world.data.admin.sessions.hours, 8);
    sound(&h);
}

#[test]
fn signing_everyone_out_asks_first_and_includes_you() {
    let mut h = at(AdminTab::Sessions);
    h.press("Sign everyone out");
    assert!(h.sent().is_empty());
    assert!(h.sees("Every session of all 4 people, yours included."));
    assert!(h.sees("Tokens for machines and agents"));
    h.press_in_dialog("Sign everyone out");
    assert_eq!(h.sent(), admin(Cmd::SignEveryoneOut));
    h.wait(1);
    assert!(h.sees("Your session ended"), "{}", h.text());
    h.press("Sign in again").wait(1);
    assert!(!h.sees("Your session ended"));
    assert!(h.sees("by Tóra S."));
    sound(&h);
}

// ---- the audit log ----

#[test]
fn the_audit_log_is_newest_first_and_says_how_much_of_it_is_loaded() {
    let h = at(AdminTab::Audit);
    let loaded = h.world.data.audit.len();
    assert!(
        h.sees(&format!(
            "18 {} entries in all, newest first. The newest {loaded} are loaded.",
            150 + loaded
        )),
        "{}",
        h.text()
    );
    let ids: Vec<String> = h
        .world
        .data
        .audit
        .iter()
        .map(|entry| entry.id.to_string())
        .collect();
    assert_eq!(rows_of(&h, "When"), ids);
    assert!(
        h.world
            .data
            .audit
            .windows(2)
            .all(|pair| pair[0].at >= pair[1].at)
    );
    assert!(h.sees("Nobody can edit or delete an entry, admins included."));
    assert!(h.sees("As long as this installation exists."));
    sound(&h);
}

#[test]
fn the_audit_log_moves_as_things_are_done() {
    let mut h = at(AdminTab::Audit);
    h.happen(Scenario::ColleaguePushes("shop".into())).wait(1);
    let newest = &h.world.data.audit[0];
    assert_eq!(
        (newest.who.as_str(), newest.action.as_str()),
        ("Marin J.", "deploy")
    );
    assert_eq!(rows_of(&h, "When")[0], newest.id.to_string());

    // What this person does elsewhere shows too.
    h.open(Route::app("shop")).wait(40);
    h.press_in("web", "More").wait(1);
    h.open(Route::Admin(AdminTab::Audit));
    assert!(h.sees("scale_process"));
    assert!(h.sees("shop / web to 4"));
}

#[test]
fn filters_look_through_what_is_loaded_and_say_so() {
    let mut h = at(AdminTab::Audit);
    let loaded = h.world.data.audit.len();
    h.type_into("Search", "never went live");
    assert!(
        h.sees("reports to v11"),
        "a failure can be found by its reason"
    );
    assert!(h.sees(&format!("1 of the {loaded} loaded entries match. 18 150 older ones are on the server and have not been looked at.")));
    h.press("Clear the filters");
    assert_eq!(rows_of(&h, "When").len(), loaded);

    h.type_into("Who", "ops-agent");
    assert!(h.sees("intranet / web") && h.sees("legacy-export") && !h.sees("crm-sync / worker"));
    h.type_into("Who", "")
        .type_into("How it arrived", "git push");
    assert!(h.sees("booking-api, git main 4f2c1a9") && !h.sees("intranet / web"));
    h.type_into("How it arrived", "")
        .type_into("Outcome", "Denied");
    assert!(
        h.sees("ci-booking")
            && h.sees("The token ci-booking expired the day before.")
            && !h.sees("restart_process")
    );
    h.type_into("Outcome", "").type_into("When", "hour");
    assert!(h.sees("crm-sync / worker") && !h.sees("release_variables"));

    // Everything at once, and nothing left.
    h.type_into("Outcome", "Waiting").type_into("Search", "zzz");
    assert!(h.sees("Nothing matches"));
    assert!(h.sees(
        "That does not mean it never happened: 18 150 older entries have not been looked at."
    ));
    let export = h.button("Export 0 entries as CSV").unwrap();
    assert!(!export.is_enabled());
    assert!(
        h.button("Load 50 older").unwrap().is_enabled(),
        "older ones can still be fetched"
    );
    sound(&h);
}

#[test]
fn a_row_opens_for_detail_and_outlives_what_it_is_about() {
    let mut h = at(AdminTab::Audit);
    let entry = h
        .world
        .data
        .audit
        .iter()
        .find(|entry| entry.target == "legacy-export")
        .unwrap()
        .clone();
    let key = entry.id.to_string();
    h.press_in(&key, "Details");
    assert!(h.sees(&format!("req_{:08}", entry.id)));
    assert!(h.sees("ops-agent, through the Agent"));
    assert!(h.sees("Waiting for a person to approve."));
    assert!(h.sees("Open legacy-export"));
    assert!(h.sees("Atlantic/Faroe"));
    sound(&h);

    h.happen(Scenario::ColleagueDeletes("legacy-export".into()))
        .wait(1);
    assert!(
        h.sees("legacy-export no longer exists. The entry stays exactly as it was written."),
        "{}",
        h.text()
    );
    sound(&h);
    h.press_in(&key, "Hide");
    assert!(!h.sees(&format!("req_{:08}", entry.id)));
}

#[test]
fn older_entries_come_in_pieces_and_filters_keep_holding() {
    let mut h = at(AdminTab::Audit);
    let before = h.world.data.audit.len();
    h.type_into("Outcome", "Denied");
    let matching = rows_of(&h, "When").len();
    h.press("Load 50 older");
    assert_eq!(h.sent(), admin(Cmd::LoadOlderAudit));
    h.wait(1);
    assert_eq!(
        h.world.data.audit.len(),
        before + 50,
        "fetching is not itself written to the log"
    );
    assert_eq!(h.world.data.admin.audit_older, 18_100);
    assert!(
        h.world
            .data
            .audit
            .windows(2)
            .all(|pair| pair[0].at >= pair[1].at),
        "still newest first"
    );
    let now_matching = rows_of(&h, "When").len();
    assert!(
        now_matching > matching,
        "the filter covers what was fetched: {matching} then {now_matching}"
    );
    assert!(h.sees(&format!(
        "{now_matching} of the {} loaded entries match.",
        before + 50
    )));
    sound(&h);

    // The last piece is as big as what is left, and then there is no more.
    h.world.data.admin.audit_older = 30;
    h.wait(1).press("Load 30 older").wait(1);
    assert!(h.sees("There are no older ones."));
    assert!(h.button("Load 30 older").is_none() && h.button("Load 50 older").is_none());
    h.press("Clear the filters");
    assert!(h.sees("All of them are loaded."));
    sound(&h);
}

#[test]
fn an_export_holds_what_the_filters_show_and_is_itself_on_record() {
    let mut h = at(AdminTab::Audit);
    h.type_into("Search", "rollback")
        .press("Export 1 entry as CSV");
    let filter = audit::Filter {
        query: "rollback".into(),
        ..audit::Filter::default()
    };
    assert_eq!(h.sent(), admin(Cmd::ExportAudit { entries: 1, filter }));
    h.wait(1);
    assert!(
        h.sees("Exported 1 entry as havn-audit-2026-12-19.csv."),
        "{}",
        h.text()
    );
    h.press("Clear the filters");
    assert!(h.sees("export_audit"));
    assert_eq!(h.world.data.audit[0].target, "1 entries");
}

// ---- things only a keyboard finds ----

/// What the field with this label holds.
fn value_of(h: &Harness, label: &str) -> String {
    let frame = h.frame();
    let mut value = None;
    frame.walk(&mut |part| {
        if let Part::Field(field) = part
            && field.label == label
        {
            value = Some(field.value.clone());
        }
    });
    value.unwrap_or_else(|| panic!("no field \"{label}\""))
}

/// Types the way a person does: each key is added to what the field shows.
/// A field that tidies its text on every key loses what a paste keeps.
fn type_slowly(h: &mut Harness, label: &str, text: &str) -> String {
    for key in text.chars() {
        let shown = value_of(h, label);
        h.type_into(label, &format!("{shown}{key}"));
    }
    value_of(h, label)
}

#[test]
fn typing_key_by_key_keeps_every_space() {
    let mut h = at(AdminTab::People);
    h.press("Invite a person");
    assert_eq!(
        type_slowly(&mut h, "Email", "Nina Smith@Example.com"),
        "nina smith@example.com"
    );
    assert!(
        error_of(&h, "Email")
            .unwrap()
            .contains("is not an email address"),
        "a space is called out, not dropped"
    );

    let mut h = at(AdminTab::Tokens);
    h.press("Create a token");
    assert_eq!(type_slowly(&mut h, "Name", "CI docs"), "ci docs");
    assert!(
        error_of(&h, "Name")
            .unwrap()
            .contains("Lower-case letters, digits and dashes")
    );

    let mut h = at(AdminTab::Audit);
    assert_eq!(
        type_slowly(&mut h, "Search", "restart process "),
        "restart process "
    );
}

#[test]
fn a_token_outlives_the_person_who_made_it_and_says_so() {
    let mut h = at(AdminTab::People);
    h.press_in("Jógvan H.", "Remove")
        .press("Remove Jógvan H.")
        .wait(1);
    h.open(Route::Admin(AdminTab::Tokens));
    assert!(h.sees("no longer here"), "{}", h.text());
    assert!(h.world.data.admin.token("backup-check").is_some());
}

#[test]
fn no_second_token_while_a_secret_is_on_screen() {
    let mut h = at(AdminTab::Tokens);
    h.press("Create a token")
        .type_into("Name", "first")
        .press("Create token")
        .wait(2);
    let again = h.button("Create a token").unwrap();
    assert!(!again.is_enabled());
    assert!(format!("{:?}", again.ready).contains("Copy the secret that is on screen first."));
    h.press("I have copied it");
    assert!(h.button("Create a token").unwrap().is_enabled());
}

// ---- following a setup or invitation link ----

/// The sign-in page, signed out, as opened with a link offering `joining`.
fn opened_with(joining: Joining) -> Harness {
    let mut world = World::seeded();
    world.data.session = Session {
        joining: Some(joining),
        ..Session::default()
    };
    Harness::with(world, Route::Fleet)
}

#[test]
fn the_setup_link_asks_for_a_name_an_address_and_a_passkey_name() {
    let mut h = opened_with(Joining::Setup);
    assert!(
        h.sees("You are about to become the first admin"),
        "{}",
        h.text()
    );
    assert_eq!(
        error_of(&h, "Your name"),
        None,
        "nothing is called out before trying"
    );
    h.press("Make my passkey");
    assert!(h.sent().is_empty());
    assert_eq!(
        error_of(&h, "Your name").unwrap(),
        "Type your name as the others should see it."
    );
    assert!(
        error_of(&h, "Your email")
            .unwrap()
            .contains("email address")
    );
    h.type_into("Your name", "Tóra S.")
        .type_into("Your email", "Tora@Example.com")
        .type_into("Name of the passkey", "Laptop")
        .press("Make my passkey");
    assert_eq!(
        h.sent(),
        vec![Command::Session(session::Cmd::Join {
            name: "Tóra S.".into(),
            email: Some("tora@example.com".into()),
            passkey: "Laptop".into(),
        })]
    );
    // The demo has no links to follow, and says so where the person looks.
    h.wait(1);
    assert!(
        h.sees("not opened with a setup or invitation link"),
        "{}",
        h.text()
    );
    sound(&h);
}

#[test]
fn an_invitation_link_names_who_invited_and_asks_no_address() {
    let mut h = opened_with(Joining::Invitation {
        email: "rannva@example.com".into(),
        by: "Tóra S.".into(),
        person: None,
    });
    assert!(
        h.sees("Tóra S. invited rannva@example.com."),
        "{}",
        h.text()
    );
    assert!(error_of(&h, "Your email").is_none() && !h.sees("Your email"));
    h.type_into("Your name", "Rannvá D.")
        .type_into("Name of the passkey", "Phone")
        .press("Make my passkey and join");
    assert_eq!(
        h.sent(),
        vec![Command::Session(session::Cmd::Join {
            name: "Rannvá D.".into(),
            email: None,
            passkey: "Phone".into(),
        })]
    );
}

#[test]
fn a_link_for_somebody_who_is_here_asks_only_what_to_call_the_passkey() {
    let mut h = opened_with(Joining::Invitation {
        email: "marin@example.com".into(),
        by: "bootstrap".into(),
        person: Some("Marin J.".into()),
    });
    assert!(
        h.sees("bootstrap made this link for Marin J."),
        "{}",
        h.text()
    );
    assert!(
        !h.sees("Your name") && !h.sees("Your email"),
        "{}",
        h.text()
    );
    h.type_into("Name of the passkey", "Phone")
        .press("Make my passkey and sign in");
    assert_eq!(
        h.sent(),
        vec![Command::Session(session::Cmd::Join {
            name: "Marin J.".into(),
            email: None,
            passkey: "Phone".into(),
        })]
    );
    sound(&h);
}

#[test]
fn a_spent_link_says_why_and_still_offers_signing_in() {
    let h = opened_with(Joining::Spent(
        "It was used already, revoked, or replaced by a newer link.".into(),
    ));
    assert!(h.sees("This link does not let anyone in."), "{}", h.text());
    assert!(h.sees("It was used already"));
    assert!(h.button("Sign in with a passkey").is_some());
    sound(&h);
}

// ---- the first day ----

#[test]
fn on_the_first_day_each_page_says_what_it_is_for() {
    let people = first_day(AdminTab::People);
    assert!(people.sees("1 person can sign in."));
    assert!(
        !people.sees("Waiting for a person"),
        "no agent exists that could have asked"
    );
    assert!(people.sees("Nobody is invited right now"));
    sound(&people);

    let mut tokens = first_day(AdminTab::Tokens);
    assert!(tokens.sees("No tokens yet"));
    tokens.press("Create a token").type_into("May", "deploy");
    assert!(
        tokens.sees("There are no apps yet, so there is nothing such a token could deploy to.")
    );
    sound(&tokens);

    let audit = first_day(AdminTab::Audit);
    assert!(audit.sees("Nothing has been done yet"));
    assert!(
        !audit
            .button("Export 0 entries as CSV")
            .unwrap()
            .is_enabled()
    );
    sound(&audit);
}

// ---- pressing everything ----

#[test]
fn exploring_people() {
    let report = clean("people", &at(AdminTab::People), 300, 3);
    reached(
        "people",
        &report,
        &[
            "deny_request",
            "approve_request",
            "remove_person",
            "resend_invitation",
            "revoke_invitation",
        ],
    );
    clean("people, first day", &first_day(AdminTab::People), 150, 3);
}

#[test]
fn exploring_tokens() {
    let report = clean("tokens", &at(AdminTab::Tokens), 300, 3);
    reached("tokens", &report, &["create_token", "revoke_token"]);
    clean("tokens, first day", &first_day(AdminTab::Tokens), 150, 3);
}

#[test]
fn exploring_sessions() {
    let report = clean("sessions", &at(AdminTab::Sessions), 300, 3);
    reached(
        "sessions",
        &report,
        &["set_session_length", "sign_everyone_out"],
    );
    clean(
        "sessions, first day",
        &first_day(AdminTab::Sessions),
        200,
        3,
    );
}

#[test]
fn exploring_the_audit_log() {
    let report = clean("audit", &at(AdminTab::Audit), 200, 3);
    reached("audit", &report, &["load_older_audit", "export_audit"]);
    clean("audit, first day", &first_day(AdminTab::Audit), 100, 3);
}

#[test]
fn exploring_on_a_bad_day() {
    for (name, scenario) in [
        ("no connection", Scenario::ConnectionLost),
        ("an ended session", Scenario::SessionEnds),
        (
            "an agent asks again",
            Scenario::Named("An agent asks to delete docs"),
        ),
    ] {
        for tab in [
            AdminTab::People,
            AdminTab::Tokens,
            AdminTab::Sessions,
            AdminTab::Audit,
        ] {
            let mut harness = at(tab);
            harness.happen(scenario.clone()).wait(2);
            clean(&format!("{name} at {tab:?}"), &harness, 80, 2);
        }
    }
}

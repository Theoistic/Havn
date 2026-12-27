//! The one place for what needs a person: alerts, which say something is
//! wrong, the advisor's suggestions, which say something could be better,
//! and what waits to be allowed. All keep their own data, commands and
//! actions (`alerts.rs`, `channels.rs`, `advisor.rs`, `people.rs`,
//! `deploy_run.rs`); this module lays them out on one page with four views.

use super::{advisor, alerts, channels};
use crate::data::Snapshot;
use crate::data::deploys::{Deploy, DeployState};
use crate::kit::{Block, Button, Chip, Empty, Notice, Page, Tab, Text, Tone, text};
use crate::route::{AdminTab, AttentionTab, Route};
use crate::ui::View;

/// How much needs a person now, for the menu. It is red while an alert is
/// open.
pub fn badge(data: &Snapshot) -> Option<Chip> {
    let alerts = data.alerts.open_count();
    let waiting = data.admin.waiting().count() + waiting_deploys(data).count();
    let count = alerts + data.advice.open_count() + waiting;
    let tone = if alerts > 0 { Tone::Bad } else { Tone::Warn };
    (count > 0).then(|| Chip::new(tone, count.to_string()))
}

fn waiting_deploys(data: &Snapshot) -> impl Iterator<Item = &Deploy> {
    let deploys = data.deploys.iter();
    deploys.filter(|deploy| deploy.state == DeployState::WaitingForApproval)
}

/// What waits for a person to allow it, and where to do that.
fn waiting(data: &Snapshot) -> Vec<Notice> {
    let mut notices = Vec::new();
    let mut agents: Vec<&str> = data
        .admin
        .waiting()
        .map(|asks| asks.agent.as_str())
        .collect();
    let asked = match agents.len() {
        0 => None,
        1 => Some("1 request waits for a person. ".to_owned()),
        n => Some(format!("{n} requests wait for a person. ")),
    };
    if let Some(asked) = asked {
        agents.sort_unstable();
        agents.dedup();
        let words = Text::new()
            .toned(Tone::Warn, asked)
            .and(format!("Asked for by {}.", agents.join(", ")));
        let review = Button::go("Review the requests", Route::Admin(AdminTab::People));
        notices.push(Notice::new(Tone::Warn, words).action(review));
    }
    notices.extend(waiting_deploys(data).map(|deploy| {
        let words = Text::new()
            .toned(Tone::Warn, format!("A deploy of {} waits. ", deploy.app))
            .and("It goes on once a second admin approves it.");
        let open = Route::Deploy(deploy.app.clone(), deploy.id);
        Notice::new(Tone::Warn, words).action(Button::go(
            format!("Review the deploy of {}", deploy.app),
            open,
        ))
    }));
    notices
}

/// A line that names the part of the list that follows.
fn heading(words: String) -> Block {
    Text::new().strong(words).into()
}

pub fn view(
    tab: AttentionTab,
    alerts_state: &alerts::State,
    channels_state: &channels::State,
    advisor_state: &advisor::State,
    v: &View,
) -> Page {
    let mut page = Page::new("Attention").tabs(
        AttentionTab::ALL
            .into_iter()
            .map(|entry| Tab {
                label: entry.label().to_owned(),
                to: Route::Attention(entry),
                on: entry == tab,
            })
            .collect(),
    );
    for notice in alerts::health(v) {
        page = page.notice(notice);
    }
    match tab {
        AttentionTab::Now => now(page, advisor_state, v),
        AttentionTab::Alerts => page
            .summary("Alerts someone has taken on, and alerts whose cause went away by itself.")
            .with_all(alerts::earlier(alerts_state, v)),
        AttentionTab::Advice => {
            let (summary, blocks) = advisor::earlier(advisor_state, v);
            match summary {
                Some(summary) => page.summary(summary),
                None => page,
            }
            .with_all(blocks)
        }
        AttentionTab::Settings => page
            .summary("What raises an alert, where alerts are sent, and how the noise is kept down.")
            .with_all(alerts::settings(alerts_state, channels_state, v))
            .dialog(channels::dialog(channels_state, v)),
    }
}

fn now(page: Page, advisor_state: &advisor::State, v: &View) -> Page {
    let open_alerts = alerts::open(v);
    let open_advice = advisor::open(advisor_state, v);
    let acknowledged = alerts::acknowledged_count(v);
    let snoozed = advisor::snoozed_count(v);
    let mut page = page.summary(
        "Review active alerts and suggested improvements. Advice only takes effect when you apply it.",
    );

    let to_allow = waiting(v.data);
    let nothing_to_allow = to_allow.is_empty();
    for notice in to_allow {
        page = page.notice(notice);
    }

    if open_alerts.is_empty() && open_advice.is_empty() {
        let mut waiting = Vec::new();
        if acknowledged > 0 {
            waiting.push(format!("{acknowledged} acknowledged and still going on"));
        }
        if snoozed > 0 {
            waiting.push(format!("{snoozed} pieces of advice snoozed"));
        }
        let words = if v.data.apps.is_empty() {
            "The advisor starts checking each app after it has run for 15 minutes.".to_owned()
        } else if waiting.is_empty() {
            "No alert is open and the advisor has nothing it would change.".to_owned()
        } else {
            format!("Nothing is open. {}.", waiting.join(", "))
        };
        let title = if nothing_to_allow {
            "Nothing needs you right now"
        } else {
            "Nothing else needs you right now"
        };
        let empty = Empty::new(title, text(words));
        page = page.with(if v.data.apps.is_empty() {
            empty.action(Button::go("Go to the apps", Route::Apps))
        } else if acknowledged > 0 {
            empty.action(Button::go(
                "See earlier alerts",
                Route::Attention(AttentionTab::Alerts),
            ))
        } else {
            empty
        });
    } else {
        page = page.with(heading(match open_alerts.len() {
            0 => "No alert is open".to_owned(),
            1 => "1 alert".to_owned(),
            n => format!("{n} alerts"),
        }));
        page = page.with_all(open_alerts);
        page = page.with(heading(match open_advice.len() {
            0 => "The advisor has nothing it would change".to_owned(),
            1 => "1 piece of advice".to_owned(),
            n => format!("{n} pieces of advice"),
        }));
        page = page.with_all(open_advice);
    }
    match advisor::watching(v) {
        Some(watching) => page.with(watching),
        None => page,
    }
}

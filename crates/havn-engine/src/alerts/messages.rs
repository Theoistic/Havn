//! The words of a message, and the form each channel wants them in.
//!
//! A message says what is wrong, since when, and where to look, and later
//! that it is over. What it quotes comes from outside (a container's last
//! words, a registry's answer), so it is made harmless first: one line,
//! not endless, and without its secrets ([`super::scrub`]). Each channel
//! then gets it so that nothing in it is taken for formatting, a link or a
//! call to everyone.

use havn_types::Timestamp;
use havn_ui_contract::clock::{Clock, span};
use havn_ui_contract::data::alerts::channels::ChannelKind;
use havn_ui_contract::data::alerts::{Alert, EARLIER_PAGE, PAGE, Status};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::scrub::without_secrets;
use crate::notify::Mail;

/// The most characters of a title and of a text that are sent.
const TITLE_LENGTH: usize = 200;
const TEXT_LENGTH: usize = 1_500;

/// Why a message is sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Occasion {
    Raised,
    MuteEnded,
    StillOpen,
    Resolved,
}

impl Occasion {
    /// What the webhook's receiver knows it by.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Raised => "raised",
            Self::MuteEnded => "mute_ended",
            Self::StillOpen => "still_open",
            Self::Resolved => "resolved",
        }
    }
}

/// Where a message comes from.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Sender<'a> {
    /// The installation's name.
    pub installation: &'a str,
    /// Where people open Havn.
    pub origin: &'a str,
}

/// A message, before it takes the form of a channel.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Message {
    pub title: String,
    pub lines: Vec<String>,
    pub link: String,
}

impl Message {
    /// What is said about `alert` as it is `now`, with times by `clock`.
    pub fn about(
        alert: &Alert,
        occasion: Occasion,
        sender: Sender<'_>,
        clock: Clock,
        now: Timestamp,
    ) -> Self {
        let when = |at| format!("{} ({})", clock.stamp(at), clock.zone.label());
        let secs = |until: Timestamp| until.duration_since(alert.since).as_secs();
        let what = match occasion {
            Occasion::Raised => alert.level.label(),
            Occasion::MuteEnded => "Open again",
            Occasion::StillOpen => "Still open",
            Occasion::Resolved => "Over",
        };
        let (lines, page) = match &alert.status {
            Status::Resolved { at, how } => (
                vec![
                    harmless(how, TEXT_LENGTH),
                    format!(
                        "It began {} and ended {}, after {}.",
                        when(alert.since),
                        when(*at),
                        span(secs(*at))
                    ),
                ],
                EARLIER_PAGE,
            ),
            _ => (
                vec![
                    harmless(&alert.text, TEXT_LENGTH),
                    match secs(now) {
                        0..60 => format!("Since {}.", when(alert.since)),
                        secs => format!("Since {}, {} so far.", when(alert.since), span(secs)),
                    },
                ],
                PAGE,
            ),
        };
        Self {
            title: format!("{what}: {}", one_line(&alert.title, TITLE_LENGTH)),
            lines,
            link: format!("{}{page}", sender.origin),
        }
    }

    /// A test, sent by `by`.
    pub fn test(by: &str, sender: Sender<'_>) -> Self {
        Self {
            title: "A test message from Havn".to_owned(),
            lines: vec![format!(
                "{} sent it to see whether alerts arrive here. There is nothing to do.",
                one_line(by, TITLE_LENGTH)
            )],
            link: format!("{}{PAGE}", sender.origin),
        }
    }

    /// The title and the lines, one paragraph.
    fn body(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.title.as_str()).chain(self.lines.iter().map(String::as_str))
    }

    /// The JSON an incoming webhook of the chat `kind` takes.
    pub fn for_chat(&self, kind: ChannelKind, sender: Sender<'_>) -> String {
        let from = format!("Havn, {}", one_line(sender.installation, TITLE_LENGTH));
        let lines: Vec<&str> = self.body().chain([from.as_str()]).collect();
        let text = |escape: fn(&str) -> String| {
            let lines: Vec<String> = lines.iter().map(|line| escape(line)).collect();
            format!("{}\n{}", lines.join("\n"), self.link)
        };
        match kind {
            ChannelKind::Teams => teams_card(&lines, &self.link),
            ChannelKind::Mattermost => json!({ "text": text(escape_markdown) }),
            _ => json!({
                "text": text(escape_slack),
                "mrkdwn": false,
                "unfurl_links": false,
            }),
        }
        .to_string()
    }

    /// The email to `to`, whose id is `id`. It ends with `why`, the reason
    /// the reader gets it.
    pub fn mail(&self, to: Vec<String>, id: String, why: &str, sender: Sender<'_>) -> Mail {
        let installation = one_line(sender.installation, TITLE_LENGTH);
        let lines = self.lines.join("\n\n");
        let title = &self.title;
        let link = &self.link;
        let paragraphs: String = self
            .lines
            .iter()
            .map(|line| format!("<p>{}</p>\n", escape_html(line)))
            .collect();
        Mail {
            to,
            id,
            subject: format!("[{installation}] {title}"),
            text: format!("{title}\n\n{lines}\n\n{link}\n\n-- \n{why}\n"),
            html: format!(
                "<!doctype html>\n<html><body>\n<p><b>{}</b></p>\n{paragraphs}<p><a href=\"{1}\">{1}</a></p>\n<p><small>{2}</small></p>\n</body></html>\n",
                escape_html(title),
                escape_html(link),
                escape_html(why),
            ),
        }
    }
}

/// What the webhook gets about `alert`: for a program, so in fields.
pub(crate) fn for_program(
    alert: &Alert,
    occasion: Occasion,
    who: &str,
    id: &str,
    sender: Sender<'_>,
) -> String {
    let page = if alert.is_over() { EARLIER_PAGE } else { PAGE };
    let mut body = json!({
        "id": id,
        "installation": sender.installation,
        "event": occasion.name(),
        "for": who,
        "link": format!("{}{page}", sender.origin),
        "alert": {
            "id": alert.id,
            "rule": alert.rule.label(),
            "level": alert.level.label(),
            "title": one_line(&alert.title, TITLE_LENGTH),
            "text": harmless(&alert.text, TEXT_LENGTH),
            "since_ms": alert.since.as_millis(),
        },
    });
    if let Status::Resolved { at, how } = &alert.status {
        body["alert"]["how"] = harmless(how, TEXT_LENGTH).into();
        body["alert"]["ended_ms"] = at.as_millis().into();
    }
    body.to_string()
}

/// The webhook's test message.
pub(crate) fn test_for_program(by: &str, sender: Sender<'_>) -> String {
    json!({
        "installation": sender.installation,
        "event": "test",
        "text": format!("A test message from Havn, sent by {by}."),
    })
    .to_string()
}

/// A card for Teams. Its text runs take no formatting.
fn teams_card(lines: &[&str], link: &str) -> Value {
    let paragraphs: Vec<Value> = lines
        .iter()
        .enumerate()
        .map(|(at, line)| {
            let weight = if at == 0 { "Bolder" } else { "Default" };
            json!({
                "type": "RichTextBlock",
                "inlines": [{ "type": "TextRun", "text": line, "weight": weight }],
            })
        })
        .collect();
    json!({
        "type": "message",
        "attachments": [{
            "contentType": "application/vnd.microsoft.card.adaptive",
            "content": {
                "$schema": "http://adaptivecards.io/schemas/adaptive-card.json",
                "type": "AdaptiveCard",
                "version": "1.4",
                "body": paragraphs,
                "actions": [{ "type": "Action.OpenUrl", "title": "Open Havn", "url": link }],
            },
        }],
    })
}

/// `text` from outside as one line, without its secrets.
fn harmless(text: &str, most: usize) -> String {
    shortened(without_secrets(&on_one_line(text)), most)
}

/// `text` as one line of at most `most` characters, without anything that
/// controls a terminal, a header or a page. For names, which are nobody's
/// secret, and for what a mail server or a chat answered.
pub(crate) fn one_line(text: &str, most: usize) -> String {
    shortened(on_one_line(text), most)
}

fn on_one_line(text: &str) -> String {
    let words: Vec<&str> = text
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|word| !word.is_empty())
        .collect();
    words.join(" ")
}

fn shortened(line: String, most: usize) -> String {
    match line.char_indices().nth(most) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line,
    }
}

fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Slack takes `<…>` for links and for calls to everyone.
fn escape_slack(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Mattermost reads Markdown, and tells everyone at an `@all`.
fn escape_markdown(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(
            c,
            '\\' | '`' | '*' | '_' | '[' | ']' | '#' | '|' | '~' | '<' | '>' | '!'
        ) {
            escaped.push('\\');
        }
        escaped.push(c);
        if c == '@' {
            escaped.push('\u{200b}');
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use havn_ui_contract::clock::{Zone, utc};
    use havn_ui_contract::data::alerts::{Level, RuleKind, Subject};

    use super::*;

    const SENDER: Sender<'_> = Sender {
        installation: "torshavn-prod",
        origin: "https://havn.example.com",
    };

    fn alert(title: &str, text: &str, status: Status) -> Alert {
        Alert {
            id: 7,
            key: "app-down:shop".to_owned(),
            rule: RuleKind::AppDown,
            level: Level::Critical,
            subject: Subject::App("shop".to_owned()),
            title: title.to_owned(),
            text: text.to_owned(),
            since: utc(2026, 12, 19, 15, 52, 0),
            status,
            told: Vec::new(),
            flapped: 0,
            planned: false,
            escalated: false,
        }
    }

    fn about(alert: &Alert, occasion: Occasion) -> Message {
        let clock = Clock {
            zone: Zone::Utc,
            twelve_hour: false,
        };
        Message::about(alert, occasion, SENDER, clock, utc(2026, 12, 19, 15, 58, 0))
    }

    #[test]
    fn a_message_says_what_since_when_and_where_to_look() {
        let open = alert(
            "shop has nothing running",
            "Its container exited.",
            Status::Open,
        );
        let message = about(&open, Occasion::Raised);
        assert_eq!(message.title, "Critical: shop has nothing running");
        assert_eq!(
            message.lines,
            [
                "Its container exited.",
                "Since Sat 19 Dec, 15:52 (UTC), 6 min so far."
            ]
        );
        assert_eq!(message.link, "https://havn.example.com/attention");
    }

    #[test]
    fn a_message_that_it_is_over_says_how_and_how_long() {
        let over = Status::Resolved {
            at: utc(2026, 12, 19, 16, 5, 0),
            how: "It is running again.".to_owned(),
        };
        let message = about(
            &alert("shop has nothing running", "Gone.", over),
            Occasion::Resolved,
        );
        assert_eq!(message.title, "Over: shop has nothing running");
        assert_eq!(message.lines[0], "It is running again.");
        assert_eq!(
            message.lines[1],
            "It began Sat 19 Dec, 15:52 (UTC) and ended Sat 19 Dec, 16:05 (UTC), after 13 min."
        );
        assert!(message.link.ends_with("/attention/alerts"));
    }

    #[test]
    fn no_secret_and_no_second_line_gets_into_a_message() {
        let text = "The image could not be built:\r\nBcc: x@example.com\u{7} password:\n hunter2.";
        let open = alert("keycloak.example.com: its\ncertificate", text, Status::Open);
        let message = about(&open, Occasion::Raised);
        assert_eq!(
            message.lines[0],
            "The image could not be built: Bcc: x@example.com password: …."
        );
        // Its own names are no secret, whatever they are.
        assert_eq!(
            message.title,
            "Critical: keycloak.example.com: its certificate"
        );
        let for_program = for_program(&open, Occasion::Raised, "Every admin", "1", SENDER);
        assert!(!for_program.contains("hunter2"), "{for_program}");
        assert_eq!(one_line("hæst å", 4), "hæst…");
    }

    #[test]
    fn nothing_in_a_message_is_taken_for_formatting() {
        let open = alert("<!channel> *shop* @all", "<b>x</b>", Status::Open);
        let message = about(&open, Occasion::Raised);
        let text = |kind| {
            let body: Value = serde_json::from_str(&message.for_chat(kind, SENDER)).unwrap();
            body["text"].as_str().unwrap().to_owned()
        };
        let slack = text(ChannelKind::Slack);
        assert!(
            slack.starts_with("Critical: &lt;!channel&gt; *shop* @all\n"),
            "{slack}"
        );
        assert!(slack.ends_with("\nHavn, torshavn-prod\nhttps://havn.example.com/attention"));
        let mattermost = text(ChannelKind::Mattermost);
        assert!(
            mattermost.starts_with("Critical: \\<\\!channel\\> \\*shop\\* @\u{200b}all\n"),
            "{mattermost}"
        );
        let mail = message.mail(
            vec!["a@b.fo".to_owned()],
            "1".to_owned(),
            "Because.",
            SENDER,
        );
        assert!(mail.html.contains("&lt;b&gt;x&lt;/b&gt;"), "{}", mail.html);
        assert!(mail.text.contains("<b>x</b>"), "{}", mail.text);
        assert_eq!(
            mail.subject,
            "[torshavn-prod] Critical: <!channel> *shop* @all"
        );
    }

    #[test]
    fn teams_gets_a_card_with_a_button() {
        let open = alert("shop is down", "Gone.", Status::Open);
        let body = about(&open, Occasion::StillOpen).for_chat(ChannelKind::Teams, SENDER);
        let body: Value = serde_json::from_str(&body).unwrap();
        let card = &body["attachments"][0]["content"];
        assert_eq!(card["type"], "AdaptiveCard");
        assert_eq!(
            card["body"][0]["inlines"][0]["text"],
            "Still open: shop is down"
        );
        assert_eq!(
            card["actions"][0]["url"],
            "https://havn.example.com/attention"
        );
    }
}

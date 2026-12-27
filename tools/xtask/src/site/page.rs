//! One page of the documentation: Markdown in, what the site shows out.

use std::collections::{BTreeMap, BTreeSet};
use std::vec::IntoIter;

use pulldown_cmark::{
    BlockQuoteKind, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd, html,
};

/// How wide and high each picture is, by its file name. The page says so,
/// so that text does not jump when a picture arrives.
pub type Pictures = BTreeMap<String, (u32, u32)>;

/// What a block of code can be. Only those marked `sh` are held against the
/// command line, so no other name for a shell is taken.
const LANGUAGES: [&str; 6] = ["sh", "toml", "yaml", "dockerfile", "json", "text"];

/// How many characters of code there is room for beside each other.
const CODE_WIDTH: usize = 78;

/// A page, ready to be put into the frame around it.
#[derive(Debug)]
pub struct Page {
    pub title: String,
    /// The first paragraph: what the page is for, as plain text.
    pub lead: String,
    /// Everything after the title, as HTML.
    pub body: String,
    pub headings: Vec<Heading>,
    pub passages: Vec<Passage>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Heading {
    pub level: HeadingLevel,
    pub id: String,
    pub text: String,
}

/// What search looks through: the text under one heading.
#[derive(Debug, PartialEq, Eq)]
pub struct Passage {
    /// The heading's id. `None` for what comes before the first one.
    pub id: Option<String>,
    pub heading: String,
    pub text: String,
}

type Events<'a> = IntoIter<Event<'a>>;

impl Page {
    /// Reads a page. Its links are written for a page two folders below the
    /// site's root (`docs/<name>/`).
    pub fn read(markdown: &str, pictures: &Pictures) -> Result<Self, String> {
        let options = Options::ENABLE_TABLES | Options::ENABLE_GFM;
        let events: Vec<_> = Parser::new_ext(markdown, options).collect();
        refuse_html(&events)?;
        let mut events = events.into_iter();
        let (title, lead) = title_and_lead(&mut events)?;

        let mut writer = Writer::new(pictures);
        writer.passages.push(Passage {
            id: None,
            heading: title.clone(),
            text: format!("{lead} "),
        });
        while let Some(event) = events.next() {
            writer.take(event, &mut events)?;
        }
        let mut body = String::new();
        html::push_html(&mut body, writer.out.into_iter());
        for passage in &mut writer.passages {
            passage.text = passage
                .text
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
        }
        Ok(Self {
            title,
            lead,
            body,
            headings: writer.headings,
            passages: writer.passages,
        })
    }
}

/// Markdown lets HTML through, also a name such as `<app>`, which a browser
/// then takes for a tag and does not show.
fn refuse_html(events: &[Event]) -> Result<(), String> {
    for event in events {
        if let Event::Html(html) | Event::InlineHtml(html) = event {
            return Err(format!(
                "`{}` is read as HTML and would not be seen: put it in backticks",
                html.trim()
            ));
        }
    }
    Ok(())
}

/// What a page begins with: its title, and a paragraph of plain text.
fn title_and_lead(events: &mut Events) -> Result<(String, String), String> {
    if !matches!(
        events.next(),
        Some(Event::Start(Tag::Heading {
            level: HeadingLevel::H1,
            ..
        }))
    ) {
        return Err("it does not begin with a title (`# …`)".to_owned());
    }
    let title = plain(&until_end(events));
    if !matches!(events.next(), Some(Event::Start(Tag::Paragraph))) {
        return Err("no paragraph after the title says what the page is for".to_owned());
    }
    let lead = until_end(events);
    if !lead
        .iter()
        .all(|event| matches!(event, Event::Text(_) | Event::SoftBreak))
    {
        return Err("its first paragraph is shown in lists, so it can only be text".to_owned());
    }
    Ok((title, plain(&lead)))
}

/// Goes through a page's events and leaves those the HTML is written from.
struct Writer<'a> {
    pictures: &'a Pictures,
    out: Vec<Event<'a>>,
    headings: Vec<Heading>,
    ids: BTreeSet<String>,
    passages: Vec<Passage>,
}

impl<'a> Writer<'a> {
    fn new(pictures: &'a Pictures) -> Self {
        Self {
            pictures,
            out: Vec::new(),
            headings: Vec::new(),
            // The frame has this one.
            ids: BTreeSet::from(["main".to_owned()]),
            passages: Vec::new(),
        }
    }

    fn html(&mut self, html: String) {
        self.out.push(Event::Html(html.into()));
    }

    /// Adds words for search to find.
    fn note(&mut self, text: &str) {
        if let Some(passage) = self.passages.last_mut() {
            passage.text.push_str(text);
        }
    }

    fn take(&mut self, event: Event<'a>, rest: &mut Events<'a>) -> Result<(), String> {
        match event {
            Event::Start(Tag::Heading { level, .. }) => self.heading(level, until_end(rest))?,
            Event::Start(Tag::CodeBlock(kind)) => {
                let code = plain(&until_end(rest));
                self.note(&code);
                self.html(code_block(&kind, &code)?);
            }
            Event::Start(Tag::Image { dest_url, .. }) => {
                let alt = plain(&until_end(rest));
                let picture = self.picture(&dest_url, &alt)?;
                self.html(picture);
            }
            Event::Start(Tag::Link {
                link_type,
                dest_url,
                title,
                id,
            }) => {
                let dest_url = destination(&dest_url)?.into();
                self.out.push(Event::Start(Tag::Link {
                    link_type,
                    dest_url,
                    title,
                    id,
                }));
            }
            // A table wider than the page scrolls by itself.
            Event::Start(Tag::Table(columns)) => {
                self.html(
                    "<div class=\"table\" role=\"group\" aria-label=\"Table\" tabindex=\"0\">"
                        .to_owned(),
                );
                self.out.push(Event::Start(Tag::Table(columns)));
            }
            Event::End(TagEnd::Table) => {
                self.out.push(event);
                self.html("</div>\n".to_owned());
            }
            Event::Start(Tag::BlockQuote(kind)) => {
                let (name, label) = match kind {
                    Some(BlockQuoteKind::Note) => ("note", "Note"),
                    Some(BlockQuoteKind::Warning) => ("warning", "Warning"),
                    _ => {
                        return Err(format!(
                            "a quote is neither a [!NOTE] nor a [!WARNING]: {}",
                            plain(&until_end(rest))
                        ));
                    }
                };
                self.html(format!(
                    "<aside class=\"note\" data-kind=\"{name}\"><p class=\"note-label\">{label}</p>\n"
                ));
            }
            Event::End(TagEnd::BlockQuote(_)) => self.html("</aside>\n".to_owned()),
            // A browser may end a line after a dash. The style keeps an
            // option in one piece.
            Event::Code(option) if option.starts_with('-') && !option.contains(' ') => {
                self.note(&option);
                let option = escape(&option);
                self.html(format!("<code class=\"option\">{option}</code>"));
            }
            Event::Text(ref text) | Event::Code(ref text) => {
                self.note(text);
                self.out.push(event);
            }
            Event::SoftBreak | Event::HardBreak | Event::End(_) => {
                // The end of a word in bold is not the end of a word.
                if !matches!(
                    event,
                    Event::End(TagEnd::Strong | TagEnd::Emphasis | TagEnd::Link)
                ) {
                    self.note(" ");
                }
                self.out.push(event);
            }
            other => self.out.push(other),
        }
        Ok(())
    }

    fn heading(&mut self, level: HeadingLevel, words: Vec<Event<'a>>) -> Result<(), String> {
        let text = plain(&words);
        if !matches!(level, HeadingLevel::H2 | HeadingLevel::H3) {
            return Err(format!("only ## and ### are used below the title: {text}"));
        }
        let id = id_of(&text);
        if id.is_empty() || !self.ids.insert(id.clone()) {
            return Err(format!(
                "the heading \"{text}\" is empty, or its address #{id} is taken"
            ));
        }
        self.html(format!("<{level} id=\"{id}\">"));
        self.out.extend(words);
        self.html(format!(
            " <a class=\"anchor\" href=\"#{id}\" aria-label=\"Link to: {}\">#</a></{level}>\n",
            escape(&text)
        ));
        self.passages.push(Passage {
            id: Some(id.clone()),
            heading: text.clone(),
            text: String::new(),
        });
        self.headings.push(Heading { level, id, text });
        Ok(())
    }

    fn picture(&self, address: &str, alt: &str) -> Result<String, String> {
        let name = address
            .strip_prefix("../pictures/")
            .ok_or_else(|| format!("the picture {address} is not in ../pictures/"))?;
        let (width, height) = self
            .pictures
            .get(name)
            .ok_or_else(|| format!("there is no picture {name}"))?;
        if alt.is_empty() {
            return Err(format!("the picture {name} does not say what it shows"));
        }
        Ok(format!(
            "<img src=\"../../pictures/{name}\" alt=\"{}\" width=\"{width}\" height=\"{height}\" loading=\"lazy\">",
            escape(alt)
        ))
    }
}

/// The events up to the end of what was just begun, without that end.
fn until_end<'a>(events: &mut Events<'a>) -> Vec<Event<'a>> {
    let mut inner = Vec::new();
    let mut open = 0;
    for event in events.by_ref() {
        match event {
            Event::Start(_) => open += 1,
            Event::End(_) if open == 0 => break,
            Event::End(_) => open -= 1,
            _ => {}
        }
        inner.push(event);
    }
    inner
}

fn plain(events: &[Event]) -> String {
    events
        .iter()
        .map(|event| match event {
            Event::Text(text) | Event::Code(text) => text,
            Event::SoftBreak | Event::HardBreak => " ",
            _ => "",
        })
        .collect()
}

/// A heading's address on its page: its words, with hyphens between them.
/// Only what an address may have as it is, so that a link to it reads the
/// same everywhere.
pub fn id_of(text: &str) -> String {
    text.to_lowercase()
        .replace(['\'', '’'], "")
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

/// Where a link written in Markdown leads on the site.
fn destination(link: &str) -> Result<String, String> {
    if let Some(place) = link.strip_prefix("demo:/") {
        return Ok(format!("../../demo/#/{place}"));
    }
    if link.starts_with('#') || link.starts_with("https://") {
        return Ok(link.to_owned());
    }
    let (file, section) = link.split_once('#').unwrap_or((link, ""));
    match file.strip_suffix(".md") {
        Some(name) if !name.contains(['/', ':']) => Ok(if section.is_empty() {
            format!("../{name}/")
        } else {
            format!("../{name}/#{section}")
        }),
        _ => Err(format!(
            "the link {link} is neither a page (name.md), a place in the demo (demo:/…) nor https"
        )),
    }
}

/// A block of code. Comments are marked, so that the look can quieten them.
fn code_block(kind: &CodeBlockKind, code: &str) -> Result<String, String> {
    let language = match kind {
        CodeBlockKind::Fenced(language) => language.trim(),
        CodeBlockKind::Indented => "",
    };
    if !LANGUAGES.contains(&language) {
        return Err(format!(
            "a code block is marked as none of {}: {}",
            LANGUAGES.join(", "),
            code.lines().next().unwrap_or_default()
        ));
    }
    let comments = !matches!(language, "json" | "text");
    let code = if comments {
        lift_comments(code)
    } else {
        code.to_owned()
    };
    let lines: String = code
        .lines()
        .map(|line| {
            let at = comments.then(|| comment_start(line)).flatten();
            let (code, comment) = line.split_at(at.unwrap_or(line.len()));
            let mut line = escape(code);
            if !comment.is_empty() {
                line += &format!("<span class=\"comment\">{}</span>", escape(comment));
            }
            format!("<span class=\"line\">{line}\n</span>")
        })
        .collect();
    Ok(format!(
        "<div class=\"code\" data-language=\"{language}\"><pre tabindex=\"0\"><code>{lines}</code></pre></div>\n"
    ))
}

/// In a block that is too wide, puts the comments behind its lines above
/// them, so that neither has to be scrolled to.
fn lift_comments(code: &str) -> String {
    if code.lines().all(|line| line.chars().count() <= CODE_WIDTH) {
        return code.to_owned();
    }
    let mut lines: Vec<String> = Vec::new();
    for line in code.lines() {
        let command = comment_start(line).map(|at| (line[..at].trim_end(), &line[at..]));
        match command {
            Some((command, comment)) if !command.is_empty() => {
                if lines.last().is_some_and(|before| !before.is_empty()) {
                    lines.push(String::new());
                }
                let indent = &line[..line.len() - line.trim_start().len()];
                lines.push(format!("{indent}{comment}"));
                lines.push(command.to_owned());
            }
            _ => lines.push(line.to_owned()),
        }
    }
    lines.join("\n")
}

/// Where a line's comment begins: at a `#` that starts a word and is not
/// inside quotes.
fn comment_start(line: &str) -> Option<usize> {
    let mut quote = None;
    let mut before = ' ';
    for (at, c) in line.char_indices() {
        match (quote, c) {
            (None, '#') if before.is_whitespace() => return Some(at),
            (None, '"' | '\'') => quote = Some(c),
            (Some(open), _) if open == c => quote = None,
            _ => {}
        }
        before = c;
    }
    None
}

pub fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(markdown: &str) -> Result<Page, String> {
        let pictures = Pictures::from([("deploy.png".to_owned(), (1200, 800))]);
        Page::read(markdown, &pictures)
    }

    fn body(markdown: &str) -> String {
        read(&format!("# Title\n\nLead.\n\n{markdown}"))
            .unwrap()
            .body
    }

    #[test]
    fn a_page_has_a_title_a_lead_and_what_search_finds() {
        let page = read(
            "# Volumes\n\nDisk that\nstays.\n\nBefore.\n\n## Add **one**\n\nRun `havn volumes:add`.\n\n```sh\nhavn volumes:list shop\n```\n",
        )
        .unwrap();
        assert_eq!(page.title, "Volumes");
        assert_eq!(page.lead, "Disk that stays.");
        assert!(!page.body.contains("Disk that"), "the frame shows the lead");
        assert_eq!(page.headings.len(), 1);
        assert_eq!(page.headings[0].id, "add-one");
        assert_eq!(page.passages[0].text, "Disk that stays. Before.");
        assert_eq!(
            page.passages[1],
            Passage {
                id: Some("add-one".to_owned()),
                heading: "Add one".to_owned(),
                text: "Run havn volumes:add. havn volumes:list shop".to_owned(),
            }
        );
    }

    #[test]
    fn links_lead_to_pages_of_the_site_and_the_demo() {
        let html = body("[a](volumes.md#back-up) [b](https.md) [c](#here) [d](demo:/apps/shop)");
        for href in [
            "../volumes/#back-up",
            "../https/",
            "#here",
            "../../demo/#/apps/shop",
        ] {
            assert!(html.contains(&format!("href=\"{href}\"")), "{href}: {html}");
        }
        for bad in ["volumes", "../README.md", "http://example.com", "demo:apps"] {
            assert!(destination(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_heading_gives_an_address_that_needs_no_escaping() {
        assert_eq!(id_of("What's `havn ps:scale`?"), "whats-havn-ps-scale");
        assert_eq!(id_of("Café & bar"), "caf-bar");
    }

    #[test]
    fn comments_in_commands_are_marked_and_quotes_are_respected() {
        let html = body("```sh\nhavn ps:list shop   # all of <them>\necho \"a # b\"  # c\n```");
        assert!(html.contains("shop   <span class=\"comment\"># all of &lt;them&gt;</span>"));
        assert!(html.contains("&quot;a # b&quot;  <span class=\"comment\"># c</span>"));
        assert_eq!(comment_start("https://havn/#link"), None);
    }

    #[test]
    fn comments_go_above_only_where_there_is_no_room_beside() {
        let long = format!("havn a  # {}", "x".repeat(80));
        assert_eq!(
            lift_comments("havn a  # short\nhavn b"),
            "havn a  # short\nhavn b"
        );
        assert_eq!(
            lift_comments(&format!("cd x\n  {long}\nhavn b")),
            format!("cd x\n\n  # {}\n  havn a\nhavn b", "x".repeat(80))
        );
    }

    #[test]
    fn an_option_stays_in_one_piece() {
        let html = body("Give `--to <file>` or `--yes`.");
        assert!(html.contains("<code>--to &lt;file&gt;</code>"));
        assert!(html.contains("<code class=\"option\">--yes</code>"));
    }

    #[test]
    fn notes_tables_and_pictures_are_drawn() {
        let html = body(
            "> [!WARNING]\n> Gone.\n\n| a |\n|---|\n| b |\n\n![The deploy page](../pictures/deploy.png)",
        );
        assert!(html.contains("<aside class=\"note\" data-kind=\"warning\">"));
        assert!(html.contains("tabindex=\"0\"><table>"));
        assert!(html.contains("alt=\"The deploy page\" width=\"1200\" height=\"800\""));
    }

    #[test]
    fn mistakes_are_refused_rather_than_shown() {
        let refused = |markdown: &str| read(markdown).unwrap_err();
        assert!(refused("No title").contains("title"));
        assert!(refused("# T\n\n## Straight on").contains("what the page is for"));
        assert!(refused("# T\n\nWith `code`.").contains("only be text"));
        let page = |rest: &str| refused(&format!("# T\n\nLead.\n\n{rest}"));
        assert!(page("Run it for <app>.").contains("backticks"));
        assert!(page("## Restore <app>").contains("backticks"));
        assert!(page("## Same\n\n## Same").contains("#same is taken"));
        assert!(page("## Main").contains("#main is taken"));
        assert!(page("```\nx\n```").contains("none of sh"));
        assert!(page("```bash\nx\n```").contains("none of sh"));
        assert!(page("> [!NOTES]\n> Mistyped.").contains("neither a [!NOTE]"));
        assert!(page("![](../pictures/deploy.png)").contains("what it shows"));
        assert!(page("![x](../pictures/none.png)").contains("no picture"));
        assert!(page("#### Deep").contains("only ##"));
    }
}

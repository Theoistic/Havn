//! The website: the home page, the demo and the documentation, made from
//! `website/` (its README says how to write for it) into plain files that
//! any web server can serve.
//!
//! The whole site is put together in memory and checked there: a link that
//! leads nowhere, a page nobody listed or a picture nobody uses stops it.
//! All links are relative, so the folder works wherever it is put. Only the
//! page for lost addresses has to know where that is (`Plan::host_root`).

mod page;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::Deserialize;
use serde_json::json;

use crate::ui::ASSETS;
use page::{Heading, Page, Pictures, escape, id_of};

/// The site's files, by their path from its root, with `/` between folders.
pub type Files = BTreeMap<String, Vec<u8>>;

/// What the documentation is for, on its first page and in search engines.
const DOCS_LEAD: &str = "How to install Havn, deploy apps and keep them running.";

/// `site.toml`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    name: String,
    description: String,
    /// Empty when the site has none yet.
    address: String,
    section: Vec<Section>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Section {
    title: String,
    pages: Vec<String>,
}

struct Templates {
    /// Around every page.
    frame: String,
    /// Around a page of the documentation, inside the frame.
    docs: String,
    home: String,
    /// The picture on the home page, which `harbour.js` moves.
    harbour: String,
    demo: String,
    missing: String,
}

/// Puts the site together from the folder `source`. `demo` is the folder of
/// the web UI's bundle; without it the page of the demo has nothing to show.
pub fn build(source: &Path, demo: Option<&Path>) -> Result<Files, String> {
    let site = Site::read(source)?;
    let mut files = Files::new();
    for name in [
        "site.css",
        "site.js",
        "harbour.css",
        "harbour.js",
        "contours.svg",
        "icon.svg",
    ] {
        let contents = text(&source.join("style").join(name))?;
        files.insert(name.to_owned(), contents.into_bytes());
    }
    for name in site.pictures.keys() {
        let path = source.join("pictures").join(name);
        files.insert(format!("pictures/{name}"), read(&path)?);
    }
    site.write(&mut files)?;
    if let Some(bundle) = demo {
        copy_demo(bundle, &mut files)?;
    }
    let mut problems = broken_links(&files);
    problems.extend(unused_pictures(&site.pictures, &files));
    if problems.is_empty() {
        Ok(files)
    } else {
        Err(problems.join("\n"))
    }
}

/// Leaves the site, and nothing else, in the folder `out`.
pub fn write(files: &Files, out: &Path) -> Result<(), String> {
    let failed = |path: &Path| {
        let path = path.display().to_string();
        move |error| format!("cannot write {path}: {error}")
    };
    if out.exists() {
        fs::remove_dir_all(out).map_err(failed(out))?;
    }
    for (name, contents) in files {
        let path = out.join(name);
        let folder = path.parent().unwrap_or(out);
        fs::create_dir_all(folder).map_err(failed(folder))?;
        fs::write(&path, contents).map_err(failed(&path))?;
    }
    Ok(())
}

struct Site {
    plan: Plan,
    templates: Templates,
    pictures: Pictures,
    /// The documentation, by the name of each page.
    pages: BTreeMap<String, Page>,
}

/// What the frame needs to know of a page.
struct Framed<'a> {
    /// Its address, from the site's root: `docs/volumes/`.
    path: String,
    /// The way back from there to the root.
    root: &'a str,
    /// What the browser's tab says.
    title: String,
    description: &'a str,
    kind: &'a str,
    /// Finished HTML: a page may show `{{ this }}` as it is.
    main: String,
}

impl Plan {
    fn read(file: &Path) -> Result<Self, String> {
        toml::from_str(&text(file)?).map_err(|error| format!("{}: {error}", file.display()))
    }

    /// The names of the documentation's pages, in the order they are read.
    fn listed(&self) -> impl Iterator<Item = &String> {
        self.section.iter().flat_map(|section| &section.pages)
    }

    /// What is wrong with it, when `pages` are the pages there are.
    fn problems(&self, pages: &[String]) -> Vec<String> {
        let mut problems = Vec::new();
        let wrong = !self.address.starts_with("https://") || self.address.ends_with('/');
        if wrong && !self.address.is_empty() {
            problems.push(format!(
                "site.toml: the address {} does not begin with https://, or ends in a slash",
                self.address
            ));
        }
        for name in pages {
            match self.listed().filter(|listed| *listed == name).count() {
                0 => problems.push(format!("docs/{name}.md is not listed in site.toml")),
                1 => {}
                _ => problems.push(format!("site.toml lists {name} more than once")),
            }
        }
        for name in self.listed().filter(|name| !pages.contains(name)) {
            problems.push(format!(
                "site.toml lists {name}, and there is no docs/{name}.md"
            ));
        }
        problems
    }

    /// Where the site begins on its host: at `/`, or at the path that its
    /// address has.
    fn host_root(&self) -> String {
        match self.address.splitn(4, '/').nth(3) {
            Some(path) => format!("/{path}/"),
            None => "/".to_owned(),
        }
    }
}

impl Templates {
    fn read(folder: &Path) -> Result<Self, String> {
        let template = |name: &str| text(&folder.join(name));
        Ok(Self {
            frame: template("frame.html")?,
            docs: template("docs.html")?,
            home: template("home.html")?,
            harbour: template("harbour.svg")?,
            demo: template("demo.html")?,
            missing: template("missing.html")?,
        })
    }
}

impl Site {
    fn read(source: &Path) -> Result<Self, String> {
        let plan = Plan::read(&source.join("site.toml"))?;
        let templates = Templates::read(&source.join("templates"))?;
        let pictures = read_pictures(&source.join("pictures"))?;
        let docs = source.join("docs");
        let written = names(&docs, ".md")?;
        let mut problems = plan.problems(&written);
        let mut pages = BTreeMap::new();
        for name in written {
            let markdown = text(&docs.join(format!("{name}.md")))?;
            match Page::read(&markdown, &pictures) {
                Ok(page) => {
                    pages.insert(name, page);
                }
                Err(problem) => problems.push(format!("docs/{name}.md: {problem}")),
            }
        }
        if !problems.is_empty() {
            return Err(problems.join("\n"));
        }
        Ok(Self {
            plan,
            templates,
            pictures,
            pages,
        })
    }

    /// The documentation in the order it is read.
    fn in_order(&self) -> Vec<(&str, &Page)> {
        self.plan
            .listed()
            .map(|name| (name.as_str(), &self.pages[name]))
            .collect()
    }

    fn write(&self, files: &mut Files) -> Result<(), String> {
        let pages = self.framed()?;
        for page in &pages {
            files.insert(format!("{}index.html", page.path), self.frame(page)?);
        }
        files.insert("404.html".to_owned(), self.missing()?);
        files.insert("search.js".to_owned(), self.search().into_bytes());
        if !self.plan.address.is_empty() {
            let addresses: String = pages
                .iter()
                .map(|page| format!("{}/{}\n", self.plan.address, page.path))
                .collect();
            files.insert("sitemap.txt".to_owned(), addresses.into_bytes());
        }
        Ok(())
    }

    /// Every page that has an address of its own.
    fn framed(&self) -> Result<Vec<Framed<'_>>, String> {
        let mut framed = vec![
            Framed {
                path: String::new(),
                root: "./",
                title: format!("{}: your apps on a server of your own", self.plan.name),
                description: &self.plan.description,
                kind: "home",
                main: fill(
                    &self.templates.home,
                    &[("root", "./"), ("harbour", &self.templates.harbour)],
                )?,
            },
            Framed {
                path: "demo/".to_owned(),
                root: "../",
                title: self.titled("Demo"),
                description: "Havn's web UI on a simulated cluster, in your browser.",
                kind: "demo",
                main: fill(&self.templates.demo, &[("root", "../")])?,
            },
            Framed {
                path: "docs/".to_owned(),
                root: "../",
                title: self.titled("Documentation"),
                description: DOCS_LEAD,
                kind: "docs",
                main: self.docs("../", None, &self.overview("../"))?,
            },
        ];
        for (name, page) in self.in_order() {
            framed.push(Framed {
                path: folder(name),
                root: "../../",
                title: self.titled(&page.title),
                description: &page.lead,
                kind: "docs",
                main: self.docs("../../", Some(name), &self.article("../../", name))?,
            });
        }
        Ok(framed)
    }

    /// What a server shows for an address that there is not. That can be in
    /// any folder, so its links begin at the root of the host.
    fn missing(&self) -> Result<Vec<u8>, String> {
        let root = self.plan.host_root();
        self.frame(&Framed {
            path: "404.html".to_owned(),
            root: &root,
            title: self.titled("Not found"),
            description: &self.plan.description,
            kind: "missing",
            main: fill(&self.templates.missing, &[("root", &root)])?,
        })
    }

    fn titled(&self, title: &str) -> String {
        format!("{title} · {}", self.plan.name)
    }

    fn frame(&self, page: &Framed) -> Result<Vec<u8>, String> {
        let address = match self.plan.address.as_str() {
            "" => String::new(),
            address => {
                let address = escape(&format!("{address}/{}", page.path));
                format!(
                    "<link rel=\"canonical\" href=\"{address}\">\n<meta property=\"og:url\" content=\"{address}\">"
                )
            }
        };
        let here = |kind| {
            if page.kind == kind {
                " aria-current=\"true\""
            } else {
                ""
            }
        };
        fill(
            &self.templates.frame,
            &[
                ("in_docs", here("docs")),
                ("in_demo", here("demo")),
                ("root", page.root),
                ("title", &escape(&page.title)),
                ("description", &escape(page.description)),
                ("address", &address),
                ("kind", page.kind),
                ("main", &page.main),
            ],
        )
        .map(String::into_bytes)
    }

    /// The article of a page, or of the overview, with the list of all pages
    /// and what is on this one beside it.
    fn docs(&self, root: &str, open: Option<&str>, article: &str) -> Result<String, String> {
        let on_page = open.map_or(String::new(), |name| contents(&self.pages[name].headings));
        fill(
            &self.templates.docs,
            &[
                ("menu", &self.menu(root, open)),
                ("article", article),
                ("on_page", &on_page),
                ("neighbours", &self.neighbours(root, open)),
            ],
        )
    }

    /// The section that a page is in.
    fn section_of(&self, name: &str) -> Option<&Section> {
        let mut sections = self.plan.section.iter();
        sections.find(|section| section.pages.iter().any(|page| page == name))
    }

    /// A page with what stands above it: where it is, its title, what it is
    /// for, and for narrow screens what is on it.
    fn article(&self, root: &str, name: &str) -> String {
        let page = &self.pages[name];
        let section = self
            .section_of(name)
            .map_or("", |section| section.title.as_str());
        let contents = contents(&page.headings);
        format!(
            "<p class=\"trail\"><a href=\"{root}docs/\">Documentation</a> <a href=\"{root}docs/#{}\">{}</a></p>\n\
             <h1>{}</h1>\n<p class=\"lead\">{}</p>\n\
             <details class=\"contents\"><summary>On this page</summary>\n<ul>\n{contents}</ul></details>\n{}",
            id_of(section),
            escape(section),
            escape(&page.title),
            escape(&page.lead),
            page.body
        )
    }

    /// Every page, by section. Only the section one is in is open, so that
    /// all of them fit on a screen.
    fn menu(&self, root: &str, open: Option<&str>) -> String {
        let link = |name: &String| {
            let here = if open == Some(name) {
                " aria-current=\"page\""
            } else {
                ""
            };
            format!(
                "<li><a href=\"{root}{}\"{here}>{}</a></li>\n",
                folder(name),
                escape(&self.pages[name].title)
            )
        };
        self.plan
            .section
            .iter()
            .enumerate()
            .map(|(at, section)| {
                let here = open.map_or(at == 0, |open| {
                    section.pages.iter().any(|page| page == open)
                });
                format!(
                    "<details{}><summary>{}</summary>\n<ul>\n{}</ul></details>\n",
                    if here { " open" } else { "" },
                    escape(&section.title),
                    section.pages.iter().map(link).collect::<String>()
                )
            })
            .collect()
    }

    /// The pages before and after the open one.
    fn neighbours(&self, root: &str, open: Option<&str>) -> String {
        let pages = self.in_order();
        let Some(at) = pages.iter().position(|(name, _)| Some(*name) == open) else {
            return String::new();
        };
        [
            (at.checked_sub(1), "prev", "Before"),
            (Some(at + 1), "next", "Next"),
        ]
        .into_iter()
        .filter_map(|(at, rel, label)| {
            let (name, page) = pages.get(at?)?;
            Some(format!(
                "<a rel=\"{rel}\" href=\"{root}{}\"><span>{label}</span>{}</a>\n",
                folder(name),
                escape(&page.title)
            ))
        })
        .collect()
    }

    /// The first page of the documentation: every page, and what it is for.
    fn overview(&self, root: &str) -> String {
        let sections: String = self
            .plan
            .section
            .iter()
            .map(|section| {
                let pages: String = section
                    .pages
                    .iter()
                    .map(|name| {
                        let page = &self.pages[name];
                        format!(
                            "<li><a href=\"{root}{}\"><strong>{}</strong> <span>{}</span></a></li>\n",
                            folder(name),
                            escape(&page.title),
                            escape(&page.lead)
                        )
                    })
                    .collect();
                format!(
                    "<section class=\"shelf\" id=\"{}\">\n<h2>{}</h2>\n<ul>\n{pages}</ul>\n</section>\n",
                    id_of(&section.title),
                    escape(&section.title)
                )
            })
            .collect();
        format!(
            "<div class=\"overview\">\n<h1>Documentation</h1>\n<p class=\"lead\">{DOCS_LEAD}</p>\n\
             <button type=\"button\" class=\"search-open wide-search\" data-search hidden>Search the documentation <kbd>/</kbd></button>\n\
             {sections}</div>"
        )
    }

    /// What search looks through, as a script: it is only fetched when
    /// somebody searches.
    fn search(&self) -> String {
        let passages: Vec<_> = self
            .in_order()
            .into_iter()
            .flat_map(|(name, page)| {
                page.passages.iter().map(move |passage| {
                    let section = passage.id.as_ref().map(|id| format!("#{id}"));
                    json!({
                        "page": page.title,
                        "heading": passage.heading,
                        "path": format!("{}{}", folder(name), section.unwrap_or_default()),
                        "text": passage.text,
                    })
                })
            })
            .collect();
        format!("window.havnPassages = {};\n", json!(passages))
    }
}

/// The folder of a page of the documentation, from the site's root.
fn folder(name: &str) -> String {
    format!("docs/{name}/")
}

/// The headings of a page as a list, with those below a heading in a list of
/// its own.
fn contents(headings: &[Heading]) -> String {
    let link = |heading: &Heading| {
        let text = escape(&heading.text);
        format!("<a href=\"#{}\">{text}</a>", heading.id)
    };
    let mut out = String::new();
    let mut headings = headings.iter().peekable();
    while let Some(heading) = headings.next() {
        out += &format!("<li>{}", link(heading));
        let mut below = String::new();
        while let Some(heading) = headings.next_if(|next| next.level > heading.level) {
            below += &format!("<li>{}</li>\n", link(heading));
        }
        if !below.is_empty() {
            out += &format!("\n<ul>\n{below}</ul>");
        }
        out += "</li>\n";
    }
    out
}

/// Puts values in the places of a template: `{{name}}`.
fn fill(template: &str, values: &[(&str, &str)]) -> Result<String, String> {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some((before, after)) = rest.split_once("{{") {
        let (name, after) = after
            .split_once("}}")
            .ok_or("a template has {{ without }}")?;
        let (_, value) = values
            .iter()
            .find(|(known, _)| *known == name)
            .ok_or_else(|| format!("a template asks for {{{{{name}}}}}, which there is not"))?;
        out.push_str(before);
        out.push_str(value);
        rest = after;
    }
    out.push_str(rest);
    Ok(out)
}

/// The web UI's bundle, changed so that it runs in a frame of the demo's
/// page. The UI keeps its place in the address bar (`/apps/shop`), which is
/// the frame's here: nobody sees it, and the page around it stays put.
fn copy_demo(bundle: &Path, files: &mut Files) -> Result<(), String> {
    // The addresses of the UI's own files are fixed to this folder first,
    // then the frame goes to the page that was asked for behind the `#`.
    const START: &str = "<head>\n<base href=\"./\"><script>history.replaceState(null, \"\", location.hash.slice(1) || \"/\")</script>";
    let index = text(&bundle.join("index.html"))?;
    if !index.contains(ASSETS) || !index.contains("<head>") {
        return Err(format!(
            "{} is not the bundle this was written for",
            bundle.join("index.html").display()
        ));
    }
    let index = index
        .replace(ASSETS, "./assets/")
        .replacen("<head>", START, 1);
    files.insert("demo/app/index.html".to_owned(), index.into_bytes());
    copy_folder(&bundle.join("assets"), "demo/app/assets", files)
}

/// Every file in `folder` and in the folders there, as files below `to`.
fn copy_folder(folder: &Path, to: &str, files: &mut Files) -> Result<(), String> {
    for name in names(folder, "")? {
        let (path, to) = (folder.join(&name), format!("{to}/{name}"));
        if path.is_dir() {
            copy_folder(&path, &to, files)?;
        } else {
            files.insert(to, read(&path)?);
        }
    }
    Ok(())
}

/// Every link of every page that leads to no file, or to no place in one.
fn broken_links(files: &Files) -> Vec<String> {
    let mut problems = Vec::new();
    for (from, contents) in files {
        // The page for lost addresses links from the host's root, and the
        // demo's own files are not pages of the site.
        if !from.ends_with(".html") || from == "404.html" || from.starts_with("demo/app/") {
            continue;
        }
        let html = String::from_utf8_lossy(contents);
        for link in links(&html).filter(|link| !link.starts_with("https://")) {
            let (path, section) = link.split_once('#').unwrap_or((link, ""));
            let to = resolve(from, path).and_then(|to| files.get(&to));
            let found = to.is_some_and(|contents| {
                // `#/apps/shop` is a page of the demo.
                section.is_empty()
                    || section.starts_with('/')
                    || String::from_utf8_lossy(contents).contains(&format!("id=\"{section}\""))
            });
            if !found {
                problems.push(format!("{from}: the link {link} leads nowhere"));
            }
        }
    }
    problems
}

/// What the tags of a page lead to or show.
fn links(html: &str) -> impl Iterator<Item = &str> {
    html.split('<')
        .filter_map(|rest| rest.split('>').next())
        .flat_map(|tag| [" href=\"", " src=\""].map(|name| tag.split_once(name)))
        .flatten()
        .filter_map(|(_, rest)| rest.split('"').next())
}

/// The file that the relative link `path` on the page `from` leads to.
/// `None` when it leaves the site.
fn resolve(from: &str, path: &str) -> Option<String> {
    if path.is_empty() {
        return Some(from.to_owned());
    }
    if path.starts_with('/') {
        return None;
    }
    let mut parts: Vec<&str> = from.split('/').collect();
    parts.pop();
    for part in path.split('/') {
        match part {
            "." | "" => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    if path.ends_with('/') || path.ends_with('.') {
        parts.push("index.html");
    }
    Some(parts.join("/"))
}

fn unused_pictures(pictures: &Pictures, files: &Files) -> Vec<String> {
    let pages: Vec<_> = files
        .iter()
        .filter(|(name, _)| name.ends_with(".html"))
        .map(|(_, contents)| String::from_utf8_lossy(contents))
        .collect();
    pictures
        .keys()
        .filter(|name| {
            let used = format!("pictures/{name}\"");
            !pages.iter().any(|page| page.contains(&used))
        })
        .map(|name| format!("no page shows pictures/{name}"))
        .collect()
}

fn read_pictures(folder: &Path) -> Result<Pictures, String> {
    let mut pictures = Pictures::new();
    for name in names(folder, ".png")? {
        let name = format!("{name}.png");
        let path = folder.join(&name);
        let size = png_size(&read(&path)?)
            .ok_or_else(|| format!("{} is not a PNG picture", path.display()))?;
        pictures.insert(name, size);
    }
    Ok(pictures)
}

/// The width and height in a PNG file's first block.
fn png_size(file: &[u8]) -> Option<(u32, u32)> {
    let block = file.strip_prefix(b"\x89PNG\r\n\x1a\n")?;
    let number = |at: usize| Some(u32::from_be_bytes(block.get(at..at + 4)?.try_into().ok()?));
    Some((number(8)?, number(12)?))
}

/// The files in `folder` whose names end in `ending`, without it.
fn names(folder: &Path, ending: &str) -> Result<Vec<String>, String> {
    let entries = fs::read_dir(folder)
        .map_err(|error| format!("cannot look into {}: {error}", folder.display()))?;
    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|entry| Some(entry.file_name().to_str()?.strip_suffix(ending)?.to_owned()))
        .collect();
    names.sort();
    Ok(names)
}

fn read(path: &Path) -> Result<Vec<u8>, String> {
    fs::read(path).map_err(|error| format!("cannot read {}: {error}", path.display()))
}

/// A text file. Git may have given it the line ends of Windows, and the site
/// is the same wherever it is made.
fn text(path: &Path) -> Result<String, String> {
    fs::read_to_string(path)
        .map(|text| text.replace("\r\n", "\n"))
        .map_err(|error| format!("cannot read {}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The site of this repository has no broken link and no page left out.
    #[test]
    fn the_website_is_whole() {
        let site = build(&crate::root().join("website"), None);
        if let Err(problems) = site {
            panic!("{problems}");
        }
    }

    #[test]
    fn links_are_followed_from_the_page_they_are_on() {
        let page = "docs/volumes/index.html";
        for (link, file) in [
            ("", page),
            ("../https/", "docs/https/index.html"),
            ("../../", "index.html"),
            ("../..", "index.html"),
            ("../../site.css", "site.css"),
        ] {
            assert_eq!(resolve(page, link).as_deref(), Some(file), "{link}");
        }
        let home = "index.html";
        assert_eq!(resolve(home, "./docs/").unwrap(), "docs/index.html");
        // Both work until the site is put below a path of a host.
        assert_eq!(resolve(home, "../site.css"), None);
        assert_eq!(resolve(home, "/site.css"), None);
    }

    #[test]
    fn a_link_to_nowhere_is_named() {
        let files = Files::from([
            (
                "index.html".to_owned(),
                b"<a href=\"docs/#a\"><a href=\"docs/#b\"><img src=\"none.png\"><a href=\"https://x.org/\"> href=\"no link\"".to_vec(),
            ),
            ("docs/index.html".to_owned(), b"<h2 id=\"a\">".to_vec()),
        ]);
        assert_eq!(
            broken_links(&files),
            [
                "index.html: the link docs/#b leads nowhere",
                "index.html: the link none.png leads nowhere"
            ]
        );
    }

    fn plan(address: &str, pages: &[&str]) -> Plan {
        Plan {
            name: "Havn".to_owned(),
            description: String::new(),
            address: address.to_owned(),
            section: vec![Section {
                title: "All".to_owned(),
                pages: pages.iter().map(|&name| name.to_owned()).collect(),
            }],
        }
    }

    #[test]
    fn every_page_is_listed_once() {
        let pages = ["apps", "logs", "tokens"].map(str::to_owned);
        assert!(
            plan("", &["logs", "apps", "tokens"])
                .problems(&pages)
                .is_empty()
        );
        assert_eq!(
            plan("", &["apps", "logs", "Logs", "apps"]).problems(&pages),
            [
                "site.toml lists apps more than once",
                "docs/tokens.md is not listed in site.toml",
                "site.toml lists Logs, and there is no docs/Logs.md",
            ]
        );
    }

    #[test]
    fn the_address_says_where_the_site_begins() {
        for (address, root) in [
            ("", "/"),
            ("https://havn.example.com", "/"),
            ("https://example.com/projects/havn", "/projects/havn/"),
        ] {
            let plan = plan(address, &[]);
            assert!(plan.problems(&[]).is_empty(), "{address}");
            assert_eq!(plan.host_root(), root, "{address}");
        }
        for wrong in ["havn.example.com", "https://havn.example.com/"] {
            assert_eq!(plan(wrong, &[]).problems(&[]).len(), 1, "{wrong}");
        }
    }

    #[test]
    fn a_template_gets_every_value_and_no_other() {
        // What is put in is not looked through again.
        assert_eq!(fill("a {{b}} c", &[("b", "{{x}}")]).unwrap(), "a {{x}} c");
        assert!(fill("{{none}}", &[]).is_err());
        assert!(fill("{{open", &[]).is_err());
    }

    #[test]
    fn the_size_of_a_picture_is_read() {
        let mut file = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        file.extend([0, 0, 4, 176, 0, 0, 3, 32]);
        assert_eq!(png_size(&file), Some((1200, 800)));
        assert_eq!(png_size(b"GIF89a"), None);
    }
}

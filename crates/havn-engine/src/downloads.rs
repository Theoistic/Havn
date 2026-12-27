//! Files handed to a browser: a database's backup, the audit log, log lines.
//!
//! The answer to a command cannot carry a file, so the command leaves an
//! offer here and answers with an address ([`World::offer`]). The address
//! ends in a random secret and works once, for a short while, and only for
//! the viewer who asked ([`Engine::download`]). As with tokens only the
//! secret's hash is kept, and that in memory: after a restart the file is
//! asked for again.

use std::path::PathBuf;
use std::time::Duration;

use havn_types::Timestamp;
use havn_ui_contract::data::Download;

use crate::engine::Engine;
use crate::identity::{hash, secret, viewer_key};
use crate::world::{Actor, World};

/// Where files are fetched, followed by the secret. The same as
/// `havn_api_types::paths::DOWNLOAD`, which the server answers at.
const DOWNLOAD_PATH: &str = "/api/ui/v1/files/";

/// How long an address works. The browser opens it at once.
pub(crate) const KEPT: Duration = Duration::from_secs(120);
/// The most files that wait at a time, and the most bytes of text they take
/// in memory together. The oldest gives way.
const MOST: usize = 20;
const MOST_BYTES: usize = 64 << 20;

/// What is in a file on offer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Contents {
    Text(String),
    /// A file on this server, to be sent as it is read: it can be large.
    File(PathBuf),
}

/// A file that waits to be fetched.
#[derive(Clone, Debug)]
pub struct Offer {
    /// The hash of the secret in its address.
    key: String,
    /// Who asked for it, by [`viewer_key`].
    viewer: String,
    until: Timestamp,
    /// Letters, digits, dots, dashes and underscores only.
    pub name: String,
    pub content_type: &'static str,
    pub contents: Contents,
}

/// The files that wait, oldest first.
#[derive(Debug, Default)]
pub(crate) struct Downloads {
    waiting: Vec<Offer>,
}

impl Downloads {
    /// `viewer` is gone, and nobody else may have what they asked for.
    pub fn forget_viewer(&mut self, viewer: &str) {
        self.waiting.retain(|offer| offer.viewer != viewer);
    }
}

impl World {
    /// Has a file called `name` wait for whoever the command being carried
    /// out is from, and says where.
    pub(crate) fn offer(
        &mut self,
        name: &str,
        content_type: &'static str,
        contents: Contents,
    ) -> Download {
        self.offer_to(self.viewer(), name, content_type, contents)
    }

    /// The same for `viewer`, once the command that asked for the file is
    /// behind.
    pub(crate) fn offer_to(
        &mut self,
        viewer: String,
        name: &str,
        content_type: &'static str,
        contents: Contents,
    ) -> Download {
        let secret = secret();
        // It goes into a header and onto someone's disk.
        let name: String = name
            .chars()
            .map(|c| match c {
                'a'..='z' | 'A'..='Z' | '0'..='9' | '.' | '-' | '_' => c,
                _ => '-',
            })
            .collect();
        let offer = Offer {
            key: hash(&secret),
            viewer,
            until: self.now().plus(KEPT),
            name: name.clone(),
            content_type,
            contents,
        };
        let waiting = &mut self.downloads.waiting;
        waiting.push(offer);
        while waiting.len() > MOST || (waiting.len() > 1 && in_memory(waiting) > MOST_BYTES) {
            waiting.remove(0);
        }
        Download {
            address: format!("{DOWNLOAD_PATH}{secret}"),
            name,
        }
    }
}

impl Engine {
    /// The file at the address that ends in `secret`, if it waits for
    /// `actor`. With `use_up` the address stops working.
    pub fn download(&self, actor: &Actor, secret: &str, use_up: bool) -> Option<Offer> {
        let (key, viewer, now) = (hash(secret), viewer_key(actor), self.inner.clock.now());
        let mut world = self.world();
        let waiting = &mut world.downloads.waiting;
        let position = waiting
            .iter()
            .position(|offer| offer.key == key && offer.viewer == viewer && offer.until > now)?;
        Some(if use_up {
            waiting.remove(position)
        } else {
            waiting[position].clone()
        })
    }
}

/// How many bytes of text wait in `offers`.
fn in_memory(offers: &[Offer]) -> usize {
    let sizes = offers.iter().map(|offer| match &offer.contents {
        Contents::Text(text) => text.len(),
        Contents::File(_) => 0,
    });
    sizes.sum()
}

/// Lets go of the files nobody fetched in time.
pub(crate) fn tick(world: &mut World) {
    let now = world.now();
    world.downloads.waiting.retain(|offer| offer.until > now);
}

/// One row of a CSV file, every cell quoted.
pub(crate) fn csv_row<'a>(cells: impl IntoIterator<Item = &'a str>) -> String {
    let cells: Vec<String> = cells.into_iter().map(csv_cell).collect();
    format!("{}\r\n", cells.join(","))
}

fn csv_cell(text: &str) -> String {
    // A spreadsheet runs a cell that starts like this as a formula, and
    // others than the reader chose what it says: the target of a refused
    // command, a token's name. After an apostrophe it is text.
    let guard = if text.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        "'"
    } else {
        ""
    };
    format!("\"{guard}{}\"", text.replace('"', "\"\""))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_csv_cell_is_quoted_and_never_a_formula() {
        assert_eq!(
            csv_row(["shop, the web one", "said \"no\"\nand left", ""]),
            "\"shop, the web one\",\"said \"\"no\"\"\nand left\",\"\"\r\n"
        );
        for formula in ["=1+1", "+1", "-1", "@SUM(A1)", "\t=1+1", "\r=1+1"] {
            assert_eq!(csv_cell(formula), format!("\"'{formula}\""));
        }
        assert_eq!(csv_cell("a=b"), "\"a=b\"");
    }

    #[test]
    fn a_file_gets_a_name_that_is_safe_in_a_header_and_on_a_disk() {
        let mut world = World::new(Timestamp::from_millis(0));
        let file = world.offer(
            "../a \"b\"\r\nX: ø.csv",
            "text/csv",
            Contents::Text(String::new()),
        );
        assert_eq!(file.name, "..-a--b---X---.csv");
    }

    #[test]
    fn only_so_many_files_wait_and_the_oldest_gives_way() {
        let mut world = World::new(Timestamp::from_millis(0));
        for number in 0..=MOST {
            let contents = Contents::Text(String::new());
            world.offer(&format!("{number}.log"), "text/plain", contents);
        }
        let waiting = &world.downloads.waiting;
        assert_eq!(waiting.len(), MOST);
        assert_eq!(waiting[0].name, "1.log");

        // Nor do they take more memory than there is for them.
        let half = "x".repeat(MOST_BYTES / 2);
        for name in ["a.log", "b.log", "c.log"] {
            world.offer(name, "text/plain", Contents::Text(half.clone()));
        }
        let waiting = world.downloads.waiting.iter();
        let names: Vec<&str> = waiting.map(|offer| offer.name.as_str()).collect();
        assert_eq!(names, ["b.log", "c.log"]);
    }
}

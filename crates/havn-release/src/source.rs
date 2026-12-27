//! Where a build of Havn looks for newer versions, and the key it knows them
//! by: `packaging/release.toml`, which is built into the program.

use serde::Deserialize;

use crate::{PublicKey, ReleaseError};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    pub key: PublicKey,
    /// The address of the folder that holds the list, without the last slash.
    pub feed: String,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct File {
    public_key: String,
    feed: String,
}

impl Source {
    /// Reads the file. `None` while it names no key: such a build looks for
    /// nothing.
    pub fn parse(text: &str) -> Result<Option<Self>, ReleaseError> {
        let file: File =
            toml::from_str(text).map_err(|error| ReleaseError::Source(error.to_string()))?;
        if file.public_key.is_empty() {
            return Ok(None);
        }
        let key = PublicKey::parse(&file.public_key)?;
        let feed = file.feed.trim_end_matches('/').to_owned();
        if !feed_is_valid(&feed) {
            let why = format!("feed = \"{feed}\" is not the address of a folder");
            return Err(ReleaseError::Source(why));
        }
        Ok(Some(Self { key, feed }))
    }

    /// The file that says this.
    pub fn render(&self) -> String {
        let Self { key, feed } = self;
        format!(
            "\
# Where Havn looks for newer versions of itself, and the public half of the key
# they are signed with. Built into the program. Written by
# `cargo xtask release-key`; a build without a key never looks for updates.
public_key = \"{key}\"
feed = \"{feed}\"
"
        )
    }
}

/// Whether `address` can be that of a feed: http or https and a host, and
/// nothing after the folder. A name or password in it would be shown wherever
/// the address is.
pub fn feed_is_valid(address: &str) -> bool {
    address
        .strip_prefix("https://")
        .or_else(|| address.strip_prefix("http://"))
        .is_some_and(|rest| {
            !rest.is_empty()
                && !rest.starts_with('/')
                && !rest.contains(['?', '#', '@', '"', '\\'])
                && !rest.contains(char::is_whitespace)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ReleaseKey;

    #[test]
    fn the_file_is_read_as_it_was_written() {
        let source = Source {
            key: ReleaseKey::generate().public(),
            feed: "https://example.com/havn".to_owned(),
        };
        assert_eq!(Source::parse(&source.render()), Ok(Some(source)));
    }

    #[test]
    fn the_file_that_is_built_in_is_right_and_an_empty_one_means_no_key() {
        // The one that ships, whatever is in it.
        Source::parse(include_str!("../../../packaging/release.toml")).unwrap();
        assert_eq!(Source::parse(""), Ok(None));
        assert!(Source::parse("public_key = \"abc\"").is_err());
        assert!(Source::parse("key = \"abc\"").is_err(), "a misspelt name");
        let key = ReleaseKey::generate().public();
        assert!(Source::parse(&format!("public_key = \"{key}\"")).is_err());
    }

    #[test]
    fn a_feed_is_the_address_of_a_folder() {
        for good in ["https://example.com/havn", "http://10.0.0.5:8080"] {
            assert!(feed_is_valid(good), "{good}");
        }
        for bad in [
            "",
            "example.com",
            "https://",
            "https:///havn",
            "ftp://example.com",
            "https://me:secret@example.com",
            "https://example.com/x?y",
            "https://example.com/a b",
        ] {
            assert!(!feed_is_valid(bad), "{bad}");
        }
    }
}

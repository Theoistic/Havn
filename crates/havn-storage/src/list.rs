//! Listing a bucket's keys the way S3 does: in byte order, after a prefix,
//! with keys that share what comes before a delimiter rolled up into one
//! "common prefix", a page at a time.

use std::collections::BTreeMap;
use std::ops::Bound;

use crate::object::Object;

/// What a listing asks for.
#[derive(Clone, Debug, Default)]
pub struct Ask<'a> {
    pub prefix: &'a str,
    pub delimiter: Option<&'a str>,
    /// Only what sorts after this: the last key or common prefix of the
    /// page before, or the client's `start-after`.
    pub after: Option<&'a str>,
    /// Keys and common prefixes on one page together.
    pub max: usize,
}

/// One page of a listing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Page {
    pub objects: Vec<Object>,
    pub prefixes: Vec<String>,
    /// Where the next page starts, if there is more.
    pub next: Option<String>,
}

/// The common prefix `key` is rolled up into, if it has `delimiter` after
/// `prefix`.
pub fn rolled_up(key: &str, prefix: &str, delimiter: Option<&str>) -> Option<String> {
    let delimiter = delimiter.filter(|delimiter| !delimiter.is_empty())?;
    let at = key[prefix.len()..].find(delimiter)?;
    Some(key[..prefix.len() + at + delimiter.len()].to_owned())
}

/// One page of `objects` as `ask` wants it.
pub fn page(objects: &BTreeMap<String, Object>, ask: &Ask<'_>) -> Page {
    let start = match ask.after {
        Some(after) if after >= ask.prefix => Bound::Excluded(after),
        _ => Bound::Included(ask.prefix),
    };
    // A page that ended on a common prefix goes on after every key under it.
    let skip_under = ask.after.filter(|after| {
        ask.delimiter
            .is_some_and(|delimiter| after.ends_with(delimiter))
    });
    let mut page = Page::default();
    let mut last = None;
    for (key, object) in objects.range::<str, _>((start, Bound::Unbounded)) {
        if !key.starts_with(ask.prefix) {
            break;
        }
        if skip_under.is_some_and(|under| key.starts_with(under)) {
            continue;
        }
        let rolled = rolled_up(key, ask.prefix, ask.delimiter);
        if let Some(common) = &rolled
            && page.prefixes.last() == Some(common)
        {
            continue;
        }
        if page.objects.len() + page.prefixes.len() == ask.max {
            page.next = last;
            return page;
        }
        match rolled {
            Some(common) => {
                last = Some(common.clone());
                page.prefixes.push(common);
            }
            None => {
                last = Some(key.clone());
                page.objects.push(object.clone());
            }
        }
    }
    page
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bucket(keys: &[&str]) -> BTreeMap<String, Object> {
        keys.iter()
            .map(|key| {
                let object = Object {
                    key: (*key).to_owned(),
                    data: String::new(),
                    size: 1,
                    etag: String::new(),
                    content_type: None,
                    headers: Default::default(),
                    modified: 0,
                    metadata: BTreeMap::new(),
                };
                ((*key).to_owned(), object)
            })
            .collect()
    }

    fn keys(page: &Page) -> Vec<&str> {
        page.objects
            .iter()
            .map(|object| object.key.as_str())
            .collect()
    }

    #[test]
    fn a_prefix_and_a_delimiter_roll_up_folders() {
        let objects = bucket(&["a.txt", "docs/1", "docs/2", "docs/x/3", "img/1", "zz"]);
        let all = page(
            &objects,
            &Ask {
                max: 1000,
                ..Ask::default()
            },
        );
        assert_eq!(all.objects.len(), 6);
        assert_eq!(all.next, None);

        let top = page(
            &objects,
            &Ask {
                delimiter: Some("/"),
                max: 1000,
                ..Ask::default()
            },
        );
        assert_eq!(keys(&top), ["a.txt", "zz"]);
        assert_eq!(top.prefixes, ["docs/", "img/"]);

        let docs = page(
            &objects,
            &Ask {
                prefix: "docs/",
                delimiter: Some("/"),
                max: 1000,
                ..Ask::default()
            },
        );
        assert_eq!(keys(&docs), ["docs/1", "docs/2"]);
        assert_eq!(docs.prefixes, ["docs/x/"]);
    }

    #[test]
    fn pages_follow_on_without_repeats_or_gaps() {
        let objects = bucket(&["a", "b/1", "b/2", "b/3", "c", "d"]);
        let mut seen = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let ask = Ask {
                delimiter: Some("/"),
                after: after.as_deref(),
                max: 2,
                ..Ask::default()
            };
            let page = page(&objects, &ask);
            seen.extend(keys(&page).into_iter().map(str::to_owned));
            seen.extend(page.prefixes.iter().cloned());
            match page.next {
                Some(next) => after = Some(next),
                None => break,
            }
        }
        assert_eq!(seen, ["a", "b/", "c", "d"]);
    }

    #[test]
    fn start_after_before_the_prefix_starts_at_the_prefix() {
        let objects = bucket(&["a/1", "b/1", "b/2"]);
        let ask = Ask {
            prefix: "b/",
            after: Some("a"),
            max: 10,
            ..Ask::default()
        };
        assert_eq!(keys(&page(&objects, &ask)), ["b/1", "b/2"]);
        let ask = Ask {
            prefix: "b/",
            after: Some("b/1"),
            max: 10,
            ..Ask::default()
        };
        assert_eq!(keys(&page(&objects, &ask)), ["b/2"]);
    }
}

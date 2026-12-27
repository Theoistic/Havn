//! The code in repositories elsewhere. Which commit a branch points at is
//! asked the way `git ls-remote` asks: the references a server advertises
//! over Git's smart HTTP (`<repository>/info/refs?service=git-upload-pack`).
//!
//! The engine knows no HTTP and no Git, so asking and fetching is a trait:
//! the binary gives one that does it over HTTPS, tests give one that answers
//! as told. Reading the answer is here, and so is where the token of a
//! private repository goes, so that every implementation does it the same way.

use std::fmt;

use async_trait::async_trait;

use super::repositories::Pieces;

/// `token` reads a private repository: a token, or `user:token`. What goes
/// wrong is said in words for a person, such as `it asked for a token that
/// may read it`, without a full stop and never with the token in them.
#[async_trait]
pub trait GitRemote: Send + Sync + fmt::Debug {
    /// The commit `reference` (a branch or a tag) of `repository` points at
    /// now.
    async fn head(
        &self,
        repository: &str,
        reference: &str,
        token: Option<&str>,
    ) -> Result<String, String>;

    /// `folder` of `commit` of `repository` as a tar; empty for the top.
    fn archive(&self, repository: &str, commit: &str, folder: &str, token: Option<&str>) -> Pieces;
}

/// The user name sent with a token that came without one. GitHub takes
/// it for every kind of token; GitLab and Gitea look at the token alone.
const TOKEN_USER: &str = "x-access-token";

/// The user and the secret in a repository's token: `user:token`, or a
/// token alone.
pub fn credentials(token: &str) -> (&str, &str) {
    token.split_once(':').unwrap_or((TOKEN_USER, token))
}

/// `text` with every spelling of `token` replaced by `***`: as given,
/// as it appears in an address, and its secret part alone.
pub(super) fn scrub(text: &str, token: Option<&str>) -> String {
    let Some(token) = token.filter(|token| !token.is_empty()) else {
        return text.to_owned();
    };
    let (_, secret) = credentials(token);
    let mut spellings = vec![token.to_owned(), encoded(token), secret.to_owned()];
    spellings.push(encoded(secret));
    spellings.retain(|spelling| !spelling.is_empty());
    // The longest first, so a part never leaves the rest of a whole behind.
    spellings.sort_by_key(|spelling| std::cmp::Reverse(spelling.len()));
    spellings.iter().fold(text.to_owned(), |text, spelling| {
        text.replace(spelling, "***")
    })
}

/// `part` as it may stand in the user or password of an address.
fn encoded(part: &str) -> String {
    part.bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
                char::from(byte).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

/// Where a repository's references are advertised.
pub fn refs_url(repository: &str) -> String {
    format!(
        "{}/info/refs?service=git-upload-pack",
        repository.trim_end_matches('/')
    )
}

/// The commit `reference` points at in `body`, a smart HTTP advertisement:
/// a branch of that name first, then a tag (the commit an annotated tag
/// points at, not the tag itself).
pub fn advertised_head(body: &[u8], reference: &str) -> Result<String, String> {
    let refs =
        advertised(body).ok_or_else(|| "its answer is not a list of Git references".to_owned())?;
    let find = |name: String| {
        refs.iter()
            .find(|(_, advertised)| *advertised == name)
            .map(|(commit, _)| commit.clone())
    };
    find(format!("refs/heads/{reference}"))
        .or_else(|| find(format!("refs/tags/{reference}^{{}}")))
        .or_else(|| find(format!("refs/tags/{reference}")))
        .ok_or_else(|| format!("it has no branch or tag called {reference}"))
}

/// Every `(commit, name)` in an advertisement, or `None` if `body` is not
/// one. Each line is a pkt-line: four hex digits giving its length, then
/// `<commit> <name>`, the first one followed by a NUL and the server's
/// capabilities; `0000` separates sections.
fn advertised(body: &[u8]) -> Option<Vec<(String, String)>> {
    let mut refs = Vec::new();
    let mut rest = body;
    while !rest.is_empty() {
        let length = usize::from_str_radix(std::str::from_utf8(rest.get(..4)?).ok()?, 16).ok()?;
        if length == 0 {
            rest = &rest[4..];
            continue;
        }
        let line = std::str::from_utf8(rest.get(4..length)?).ok()?;
        rest = &rest[length..];
        let line = line.trim_end_matches('\n');
        if line.starts_with('#') {
            continue;
        }
        let line = line.split('\0').next().unwrap_or_default();
        let (commit, name) = line.split_once(' ')?;
        if commit.len() < 40 || !commit.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        refs.push((commit.to_owned(), name.to_owned()));
    }
    Some(refs)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `text` as one pkt-line.
    fn pkt(text: &str) -> String {
        format!("{:04x}{text}", text.len() + 4)
    }

    fn advertisement() -> Vec<u8> {
        let main = "a".repeat(40);
        let tag = "b".repeat(40);
        let tagged = "c".repeat(40);
        [
            pkt("# service=git-upload-pack\n"),
            "0000".to_owned(),
            pkt(&format!(
                "{main} HEAD\0multi_ack side-band-64k symref=HEAD:refs/heads/main\n"
            )),
            pkt(&format!("{main} refs/heads/main\n")),
            pkt(&format!("{tag} refs/tags/v1.0\n")),
            pkt(&format!("{tagged} refs/tags/v1.0^{{}}\n")),
            "0000".to_owned(),
        ]
        .concat()
        .into_bytes()
    }

    #[test]
    fn a_branch_is_found_and_a_tag_gives_the_commit_it_points_at() {
        let body = advertisement();
        assert_eq!(advertised_head(&body, "main"), Ok("a".repeat(40)));
        assert_eq!(advertised_head(&body, "v1.0"), Ok("c".repeat(40)));
        assert_eq!(
            advertised_head(&body, "release"),
            Err("it has no branch or tag called release".to_owned())
        );
    }

    #[test]
    fn what_is_not_an_advertisement_says_so() {
        assert_eq!(
            advertised_head(b"<html>Sign in</html>", "main"),
            Err("its answer is not a list of Git references".to_owned())
        );
    }

    #[test]
    fn the_references_are_asked_for_at_the_smart_http_address() {
        assert_eq!(
            refs_url("https://github.com/acme/shop/"),
            "https://github.com/acme/shop/info/refs?service=git-upload-pack"
        );
    }

    #[test]
    fn a_token_may_come_with_its_user() {
        assert_eq!(credentials("ghp_s3cret"), ("x-access-token", "ghp_s3cret"));
        assert_eq!(credentials("oauth2:a:b"), ("oauth2", "a:b"));
    }

    #[test]
    fn a_token_is_scrubbed_however_it_is_spelled() {
        let scrubbed = |text| scrub(text, Some("oauth2:a/b@c"));
        assert_eq!(
            scrubbed("no access to https://oauth2:a%2Fb%40c@gitlab.com/acme/shop"),
            "no access to https://oauth2:***@gitlab.com/acme/shop"
        );
        assert_eq!(scrubbed("refused oauth2:a/b@c, a/b@c"), "refused ***, ***");
        assert_eq!(scrub("text", Some("")), "text");
    }
}

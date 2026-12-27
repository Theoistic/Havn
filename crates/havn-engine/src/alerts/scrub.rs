//! Takes secrets out of words that come from outside, before they are sent
//! to a chat, a mailbox or a program: a build's last words, a registry's
//! answer, why a container did not start.
//!
//! Only what says that it is a secret can be found: the login and the query
//! of an address, and the value of whatever is called a password, a secret,
//! a token or a key. So a command that Docker quotes is left out as a whole,
//! and when in doubt a word too many goes: the page has all of it.

/// What the name of a secret contains.
const IN_NAMES: [&str; 7] = [
    "password",
    "passwd",
    "passphrase",
    "secret",
    "token",
    "credential",
    "authorization",
];
/// What it may end with instead: `API_KEY`, `DB_PASS`, `_auth`.
const NAMES_END: [&str; 5] = ["key", "pass", "pwd", "dsn", "_auth"];
/// How a secret is announced in an `Authorization` header.
const SCHEMES: [&str; 4] = ["bearer", "basic", "token", "digest"];
/// Between these Docker quotes the line of the Dockerfile that failed.
const COMMANDS: [(&str, &str); 2] = [
    ("The command '", "' returned a non-zero code"),
    ("process \"", "\" did not complete successfully"),
];
/// What may close around a value and does not belong to it.
const CLOSING: [char; 12] = ['"', '\'', '`', ')', ']', '}', ',', '.', ';', ':', '!', '?'];

/// `line`, whose words are one space apart, without its secrets.
pub(super) fn without_secrets(line: &str) -> String {
    let words: Vec<String> = without_commands(line)
        .split(' ')
        .map(without_login)
        .collect();
    without_values(&words.join(" "))
}

fn without_commands(line: &str) -> String {
    let mut line = line.to_owned();
    for (before, after) in COMMANDS {
        if let Some(start) = line.find(before).map(|at| at + before.len())
            && let Some(length) = line[start..].rfind(after)
        {
            line.replace_range(start..start + length, "…");
        }
    }
    line
}

/// `word` without the login and the query, if it is an address. A password
/// may hold a slash, so the login of `user:password@host` goes up to the
/// last `@`.
fn without_login(word: &str) -> String {
    let Some((scheme, rest)) = word.split_once("://") else {
        return word.to_owned();
    };
    let login = rest.rfind('@').filter(|at| {
        let before = &rest[..*at];
        before.contains(':') || !before.contains('/')
    });
    let rest = login.map_or(rest, |at| &rest[at + 1..]);
    match rest.find(['?', '#']) {
        Some(at) => format!("{scheme}://{}…", &rest[..=at]),
        None => format!("{scheme}://{rest}"),
    }
}

/// `line` with `…` for the value of everything whose name says that it is
/// a secret.
fn without_values(line: &str) -> String {
    let in_name = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-');
    let mut kept = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(start) = rest.find(in_name) {
        let end = rest[start..]
            .find(|c: char| !in_name(c))
            .map_or(rest.len(), |length| start + length);
        let name = &rest[start..end];
        kept.push_str(&rest[..end]);
        rest = &rest[end..];
        if is_secret(name)
            && let Some((value, length)) = value_of(name, rest)
        {
            kept.push_str(&rest[..value]);
            kept.push('…');
            rest = &rest[value + length..];
        }
    }
    kept + rest
}

fn is_secret(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    IN_NAMES.iter().any(|word| name.contains(word))
        || NAMES_END.iter().any(|word| name.ends_with(word))
        || is_scheme(&name)
}

fn is_scheme(word: &str) -> bool {
    SCHEMES.iter().any(|it| it.eq_ignore_ascii_case(word))
}

/// Where in `after`, the text behind `name`, its value starts, and how long
/// it is. The name may be quoted; `=`, `:` or a space comes before the value,
/// or a comma in a list of quoted words.
fn value_of(name: &str, after: &str) -> Option<(usize, usize)> {
    let behind = after.trim_start_matches(['\\', '"', '\'', '`']);
    let was_quoted = behind.len() < after.len();
    let sign = behind.trim_start_matches(' ');
    let assigned = sign.starts_with([':', '=']) || (was_quoted && sign.starts_with(','));
    let value = if assigned {
        sign.trim_start_matches([':', '=', '>', ','])
            .trim_start_matches(' ')
    } else if sign.len() < behind.len() {
        sign
    } else {
        return None;
    };
    let start = after.len() - value.len();
    let quote = opening_quote(value);
    let (start, length) = if quote.is_empty() {
        let word = value.split(' ').next().unwrap_or_default();
        let bare = word.trim_end_matches(CLOSING);
        if says_something(name, bare, assigned) {
            return None;
        }
        match value[word.len()..].strip_prefix(' ') {
            // `Authorization: Bearer abc`: the secret is the word after.
            Some(next) if is_scheme(bare) => {
                let next = next.split(' ').next().unwrap_or_default();
                let length = word.len() + 1 + next.trim_end_matches(CLOSING).len();
                (start, length)
            }
            _ => (start, bare.len()),
        }
    } else {
        let value = &value[quote.len()..];
        let mut ends = value.match_indices(quote).map(|(at, _)| at);
        // One that is escaped is part of the value.
        let end = ends.find(|at| !value[..*at].ends_with('\\'));
        (start + quote.len(), end.unwrap_or(value.len()))
    };
    (length > 0).then_some((start, length))
}

/// The quote `value` begins with, with the backslashes that escape it.
fn opening_quote(value: &str) -> &str {
    let quote = value.trim_start_matches('\\');
    if quote.starts_with(['"', '\'', '`']) {
        &value[..value.len() - quote.len() + 1]
    } else {
        ""
    }
}

/// Whether `word`, behind `name`, is part of a sentence about the secret
/// (`password authentication failed`, `the token: no longer works`) and not
/// the secret.
fn says_something(name: &str, word: &str, assigned: bool) -> bool {
    let is_option = name.starts_with('-');
    let is_plain = word.chars().all(|c| c.is_lowercase() || c == '\'');
    matches!(word, "no" | "not") || (!assigned && !is_option && is_plain)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_value_of_what_is_called_a_secret_goes() {
        for (written, sent) in [
            ("DB_PASSWORD=hunter2 is wrong", "DB_PASSWORD=… is wrong"),
            ("api_key: abc", "api_key: …"),
            ("password: hunter2", "password: …"),
            ("user=shop;password=hunter2", "user=shop;password=…"),
            (
                r#"{"user":"shop","password":"hunter2"}"#,
                r#"{"user":"shop","password":"…"}"#,
            ),
            (
                r#"{\"password\":\"hun ter2\",\"user\":\"shop\"}"#,
                r#"{\"password\":\"…\",\"user\":\"shop\"}"#,
            ),
            (r#"password = "hun\"ter2" set"#, r#"password = "…" set"#),
            ("--password hunter2 --user shop", "--password … --user shop"),
            ("--password hunter failed", "--password … failed"),
            (r#"["login","--token","abc"]"#, r#"["login","--token","…"]"#),
            (
                "npm config set //registry.npmjs.org/:_authToken=npm_abc123' failed",
                "npm config set //registry.npmjs.org/:_authToken=…' failed",
            ),
            ("_authToken npm_abc123", "_authToken …"),
            (
                "ALTER USER shop PASSWORD 'hun ter'",
                "ALTER USER shop PASSWORD '…'",
            ),
            ("Authorization: Bearer abc123", "Authorization: …"),
            (
                "-H 'Authorization: Basic c2hvcDpwdw==' https://x.fo",
                "-H 'Authorization: …' https://x.fo",
            ),
            ("sent Bearer abc123, refused", "sent Bearer …, refused"),
            ("DB_PASS=hunter2 _auth=c2hvcA==", "DB_PASS=… _auth=…"),
            ("password='hunter2 and no end", "password='…"),
        ] {
            assert_eq!(without_secrets(written), sent);
        }
    }

    #[test]
    fn an_address_loses_its_login_and_its_query() {
        for (written, sent) in [
            (
                "pull https://bot:hunter2@ghcr.io/v2/x?token=abc failed",
                "pull https://ghcr.io/v2/x?… failed",
            ),
            ("https://ghp_abc@github.com/acme", "https://github.com/acme"),
            (
                "postgres://shop:pw@db/shop refused",
                "postgres://db/shop refused",
            ),
            ("postgres://shop:p/w1@db/shop", "postgres://db/shop"),
            ("open https://havn.fo/#link=abc", "open https://havn.fo/#…"),
        ] {
            assert_eq!(without_secrets(written), sent);
        }
        for plain in [
            "https://registry.npmjs.org/@acme/shop: 404",
            "dial tcp 10.0.0.5:5432: connection refused",
        ] {
            assert_eq!(without_secrets(plain), plain);
        }
    }

    #[test]
    fn a_command_docker_quotes_is_left_out() {
        for (written, sent) in [
            (
                "The command '/bin/sh -c npm config set //registry.npmjs.org/:_authToken=npm_abc123' returned a non-zero code: 1",
                "The command '…' returned a non-zero code: 1",
            ),
            (
                "process \"/bin/sh -c mysql -phunter2\" did not complete successfully: exit code: 1",
                "process \"…\" did not complete successfully: exit code: 1",
            ),
        ] {
            assert_eq!(without_secrets(written), sent);
        }
    }

    #[test]
    fn a_sentence_about_a_secret_stays_readable() {
        for plain in [
            "the token: no longer works",
            "password authentication failed for user \"shop\"",
            "no basic auth credentials",
            "The secret was not found.",
            "Passwords don't match",
            "duplicate key value violates a constraint",
            "the token.",
        ] {
            assert_eq!(without_secrets(plain), plain);
        }
    }
}

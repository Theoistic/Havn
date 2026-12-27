//! The session cookie: what a browser carries once a passkey proved who
//! is at the keyboard.
//!
//! The cookie holds a random secret that the engine keeps only as a hash,
//! with the session's person, device and length; whether it is still good
//! is the engine's to say (`Engine::authenticate`). Here is only how the
//! cookie is written and read.

/// The cookie that carries the session.
pub const COOKIE: &str = "havn_session";

/// How long the browser keeps the cookie. The session itself ends earlier
/// when nothing is done for its length; the engine decides that.
const KEPT_SECS: u64 = 30 * 86_400;

/// The `Set-Cookie` value that gives the browser the session `secret`. Not
/// sent to scripts (`HttpOnly`), nor with requests from other sites
/// (`SameSite`), and only over HTTPS when Havn is reached that way.
pub fn set_cookie(secret: &str, secure: bool) -> String {
    format!(
        "{COOKIE}={secret}; Path=/; HttpOnly; SameSite=Strict; Max-Age={KEPT_SECS}{}",
        if secure { "; Secure" } else { "" }
    )
}

/// The `Set-Cookie` value that makes the browser forget its session.
pub fn clear_cookie() -> String {
    format!("{COOKIE}=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0")
}

/// The session secret in a `Cookie` header, if there is one.
pub fn from_cookie_header(header: &str) -> Option<&str> {
    header
        .split(';')
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(name, _)| *name == COOKIE)
        .map(|(_, value)| value)
        .filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_session_is_found_among_other_cookies() {
        assert_eq!(
            from_cookie_header("theme=dark; havn_session=abc; x=1"),
            Some("abc")
        );
        assert_eq!(from_cookie_header("havn_session="), None);
        assert_eq!(from_cookie_header("other=1"), None);
    }

    #[test]
    fn the_cookie_is_secure_only_over_https() {
        assert!(set_cookie("s", true).ends_with("; Secure"));
        assert!(!set_cookie("s", false).contains("Secure"));
        assert!(set_cookie("s", false).contains("HttpOnly; SameSite=Strict"));
    }
}

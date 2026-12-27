//! The few browser APIs the UI calls directly: the address bar, the clock,
//! the time zone, what stands behind the page, saving a file, and the
//! passkey prompt.
//! Outside a browser each one does nothing, so the crate builds natively
//! and its drawing can be tested with `cargo test`.
//!
//! The passkey prompt is reached through `havn-ui-http`'s `Platform`: the
//! UI sends a command (sign in, add a passkey, follow a link), the HTTP
//! backend runs the ceremony with the server, and [`Page`] is where it
//! meets `navigator.credentials`. Nothing above this file knows a browser
//! is asked anything.

#[cfg(target_arch = "wasm32")]
mod imp {
    use havn_ui_core::Route;
    use havn_ui_core::data::Download;
    use havn_ui_http::{Browser, HttpBackend, PasskeyError, PasskeyTask, Platform, Task};
    use web_sys::HtmlElement;
    use web_sys::wasm_bindgen::{JsCast, JsValue};

    /// The page in the browser: its event loop and timers, and the
    /// authenticators the browser can reach.
    #[derive(Clone, Copy, Debug, Default)]
    pub struct Page;

    impl Platform for Page {
        fn spawn(&self, task: Task) {
            Browser.spawn(task);
        }

        fn sleep(&self, millis: u32) -> Task {
            Browser.sleep(millis)
        }

        fn create_passkey(&self, options: String) -> PasskeyTask {
            Box::pin(ceremony(CREATE, options))
        }

        fn use_passkey(&self, options: String) -> PasskeyTask {
            Box::pin(ceremony(GET, options))
        }

        /// Clicks a link of its own that asks for a download. Unlike going
        /// to the address, that leaves the page alone also when the answer
        /// is no file, and no pop-up blocker minds it.
        fn download(&self, file: &Download) {
            let link = web_sys::window()
                .and_then(|window| window.document())
                .and_then(|document| document.create_element("a").ok())
                .and_then(|link| link.dyn_into::<HtmlElement>().ok());
            if let Some(link) = link {
                let _ = link.set_attribute("href", &file.address);
                let _ = link.set_attribute("download", &file.name);
                link.click();
            }
        }
    }

    /// Turns WebAuthn's JSON (binary values in unpadded base64url) into
    /// what `navigator.credentials` takes, and its answer back into JSON.
    /// Members that are `null` are dropped: the browser takes a missing
    /// member, not a null one.
    const HELPERS: &str = r#"
        const b64 = (buffer) => {
            let text = "";
            for (const byte of new Uint8Array(buffer)) text += String.fromCharCode(byte);
            return btoa(text).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
        };
        const bin = (text) => {
            const plain = text.replace(/-/g, "+").replace(/_/g, "/") + "===".slice((text.length + 3) % 4);
            return Uint8Array.from(atob(plain), (c) => c.charCodeAt(0));
        };
        const clean = (value) => {
            if (Array.isArray(value)) return value.map(clean);
            if (value && typeof value === "object") {
                const out = {};
                for (const [key, inner] of Object.entries(value)) if (inner !== null) out[key] = clean(inner);
                return out;
            }
            return value;
        };
        if (!window.PublicKeyCredential || !navigator.credentials) {
            const error = new Error("no passkeys in this browser");
            error.name = "NotSupportedError";
            throw error;
        }
        const publicKey = clean(JSON.parse(options).publicKey);
        publicKey.challenge = bin(publicKey.challenge);
    "#;

    const CREATE: &str = r#"
        publicKey.user.id = bin(publicKey.user.id);
        for (const known of publicKey.excludeCredentials || []) known.id = bin(known.id);
        const made = await navigator.credentials.create({ publicKey });
        const results = made.getClientExtensionResults ? made.getClientExtensionResults() : {};
        return JSON.stringify({
            id: made.id,
            rawId: b64(made.rawId),
            type: made.type,
            response: {
                attestationObject: b64(made.response.attestationObject),
                clientDataJSON: b64(made.response.clientDataJSON),
                transports: made.response.getTransports ? made.response.getTransports() : undefined,
            },
            extensions: results.credProps ? { credProps: results.credProps } : {},
        });
    "#;

    const GET: &str = r#"
        for (const known of publicKey.allowCredentials || []) known.id = bin(known.id);
        const used = await navigator.credentials.get({ publicKey });
        return JSON.stringify({
            id: used.id,
            rawId: b64(used.rawId),
            type: used.type,
            response: {
                authenticatorData: b64(used.response.authenticatorData),
                clientDataJSON: b64(used.response.clientDataJSON),
                signature: b64(used.response.signature),
                userHandle: used.response.userHandle ? b64(used.response.userHandle) : null,
            },
            extensions: {},
        });
    "#;

    /// Runs one half of a passkey ceremony in the page.
    async fn ceremony(step: &str, options: String) -> Result<String, PasskeyError> {
        let body = format!("return (async () => {{ {HELPERS} {step} }})();");
        let function = js_sys::Function::new_with_args("options", &body);
        let promise = function
            .call1(&JsValue::NULL, &JsValue::from_str(&options))
            .map_err(failure)?
            .dyn_into::<js_sys::Promise>()
            .map_err(failure)?;
        let answer = wasm_bindgen_futures::JsFuture::from(promise)
            .await
            .map_err(failure)?;
        answer
            .as_string()
            .ok_or_else(|| PasskeyError::Failed("the browser gave no answer".to_owned()))
    }

    /// What a DOMException from `navigator.credentials` means here.
    fn failure(error: JsValue) -> PasskeyError {
        let read = |key: &str| {
            js_sys::Reflect::get(&error, &JsValue::from_str(key))
                .ok()
                .and_then(|value| value.as_string())
                .unwrap_or_default()
        };
        match read("name").as_str() {
            // Closed, timed out, or no passkey of Havn's on this device.
            "NotAllowedError" | "AbortError" => PasskeyError::Cancelled,
            "NotSupportedError" | "SecurityError" => PasskeyError::Unsupported,
            "InvalidStateError" => PasskeyError::Failed(
                "this authenticator already holds a passkey for you here. Use another one."
                    .to_owned(),
            ),
            _ => {
                let message = read("message");
                PasskeyError::Failed(if message.is_empty() {
                    "it gave no reason.".to_owned()
                } else {
                    message
                })
            }
        }
    }

    /// The Havn server that served this page, connected, unless the page
    /// runs on the simulated cluster.
    ///
    /// The page runs on a server when the server put
    /// `<meta name="havn-backend" content="server">` in it (`havn-api` does,
    /// in every page it serves) and the address does not ask for the demo
    /// with `?demo`. A page from `cargo xtask ui` has none, so it runs on
    /// the simulated cluster without anyone asking.
    pub fn server() -> Option<HttpBackend> {
        let window = web_sys::window()?;
        let location = window.location();
        let demo = location.search().ok().is_some_and(|search| {
            search
                .trim_start_matches('?')
                .split('&')
                .any(|pair| pair == "demo" || pair.starts_with("demo="))
        });
        let served = window
            .document()?
            .query_selector(r#"meta[name="havn-backend"][content="server"]"#)
            .ok()
            .flatten()
            .is_some();
        if demo || !served {
            return None;
        }
        let origin = location.origin().ok()?;
        Some(HttpBackend::connect(&origin, take_link(), Page))
    }

    /// The setup or invitation link in the address (`#link=…`, as Havn
    /// hands it out), taken out of the address so it is neither kept in
    /// the history nor shown. The fragment never reaches a server log.
    fn take_link() -> Option<String> {
        let window = web_sys::window()?;
        let location = window.location();
        let hash = location.hash().ok()?;
        let link = hash.strip_prefix("#link=")?.to_owned();
        let path = location.pathname().ok()?;
        let search = location.search().unwrap_or_default();
        if let Ok(history) = window.history() {
            let nothing = web_sys::wasm_bindgen::JsValue::NULL;
            let _ = history.replace_state_with_url(&nothing, "", Some(&format!("{path}{search}")));
        }
        (!link.is_empty()).then_some(link)
    }

    /// The path in the address bar.
    pub fn path() -> String {
        web_sys::window()
            .and_then(|window| window.location().pathname().ok())
            .unwrap_or_else(|| "/".to_owned())
    }

    /// Puts `path` in the address bar. A new place becomes a step in the
    /// browser's history and is shown from its top; the same place written
    /// differently only tidies the address, so Back never lands on the page
    /// it left.
    pub fn show(path: &str) {
        let current = self::path();
        if current == path {
            return;
        }
        let Some(window) = web_sys::window() else {
            return;
        };
        let Ok(history) = window.history() else {
            return;
        };
        let nothing = web_sys::wasm_bindgen::JsValue::NULL;
        // The query (`?demo`) stays with the page through every move.
        let search = window.location().search().unwrap_or_default();
        let address = format!("{path}{search}");
        // A refusal (a sandboxed frame, say) costs only the address bar.
        if Route::parse(&current) == Route::parse(path) {
            let _ = history.replace_state_with_url(&nothing, "", Some(&address));
        } else {
            let _ = history.push_state_with_url(&nothing, "", Some(&address));
            // A new page is read from its top.
            window.scroll_to_with_x_and_y(0.0, 0.0);
        }
    }

    /// Minutes east of UTC where the browser is, right now.
    pub fn offset_minutes() -> i32 {
        // JavaScript counts minutes west of UTC.
        -(js_sys::Date::new_0().get_timezone_offset() as i32)
    }

    /// The real clock, in milliseconds.
    pub fn now_ms() -> f64 {
        js_sys::Date::now()
    }

    pub async fn sleep(millis: u32) {
        gloo_timers::future::TimeoutFuture::new(millis).await;
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    /// Outside a browser no server served the page.
    pub fn server() -> Option<havn_ui_http::HttpBackend> {
        None
    }

    pub fn path() -> String {
        "/".to_owned()
    }

    pub fn show(_path: &str) {}

    pub fn offset_minutes() -> i32 {
        0
    }

    pub fn now_ms() -> f64 {
        0.0
    }

    /// There is no timer to wait on outside a browser.
    pub async fn sleep(_millis: u32) {
        std::future::pending::<()>().await;
    }
}

pub use imp::*;

/// `text` as a JavaScript string literal, for the one-line scripts handed
/// to the browser.
pub fn js_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            // Would end a surrounding script element, or a line, early.
            '<' | '\u{2028}' | '\u{2029}' => out.push_str(&format!("\\u{:04x}", character as u32)),
            other if (other as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", other as u32)),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_becomes_one_safe_string_literal() {
        assert_eq!(
            js_string("havn run -- echo \"hi\""),
            r#""havn run -- echo \"hi\"""#
        );
        assert_eq!(js_string("a\\b\nc"), r#""a\\b\nc""#);
        assert_eq!(js_string("</script>"), r#""\u003c/script>""#);
        assert_eq!(js_string("tab\there"), r#""tab\u0009here""#);
        assert_eq!(js_string("Tórshavn"), "\"Tórshavn\"");
    }
}

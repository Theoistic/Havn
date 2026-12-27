//! The messages of the Model Context Protocol, as far as a server with
//! tools and no sessions needs them: JSON-RPC, one message per request, one
//! JSON answer.
//!
//! The protocol changed its shape in 2026. A *modern* client says with every
//! request which version it speaks, in the body and in a header. A *legacy*
//! one asks once with `initialize`, and names the agreed version in the
//! header from then on. Both are answered here; the tools are the same.

use axum::Json;
use axum::http::header::{HeaderValue, WWW_AUTHENTICATE};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Map, Value, json};

/// The versions Havn speaks, newest first.
const MODERN: [&str; 1] = ["2026-07-28"];
const LEGACY: [&str; 2] = ["2025-11-25", "2025-06-18"];

/// Milliseconds a client may keep what does not change while this Havn runs.
const KEPT_MS: u64 = 3_600_000;

const VERSION_HEADER: &str = "mcp-protocol-version";
const METHOD_HEADER: &str = "mcp-method";
const NAME_HEADER: &str = "mcp-name";

/// What a modern request says about itself, under `params._meta`.
const META_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const META_ABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";
const META_SERVER: &str = "io.modelcontextprotocol/serverInfo";

/// JSON-RPC's own error codes, and the two the protocol adds.
const NOT_JSON: i64 = -32700;
const NOT_A_REQUEST: i64 = -32600;
const UNKNOWN_METHOD: i64 = -32601;
const WRONG_PARAMS: i64 = -32602;
const HEADER_MISMATCH: i64 = -32020;
const UNSUPPORTED_VERSION: i64 = -32022;

/// The fields of a result, and of a request's `params`.
pub(super) type Fields = Map<String, Value>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Era {
    Modern,
    Legacy,
}

#[derive(Debug)]
pub(super) enum Message {
    Request(Request),
    /// Something the client tells and wants no answer to.
    Notice,
}

#[derive(Debug)]
pub(super) struct Request {
    pub id: Value,
    pub method: String,
    pub params: Fields,
    era: Era,
}

impl Request {
    pub fn is_legacy(&self) -> bool {
        self.era == Era::Legacy
    }

    /// The answer to `initialize`: the version asked for, or the newest of
    /// those that begin this way.
    pub fn greeting(&self, instructions: &str) -> Fields {
        let asked = self.params.get("protocolVersion").and_then(Value::as_str);
        let agreed = LEGACY.into_iter().find(|version| Some(*version) == asked);
        fields([
            ("protocolVersion", json!(agreed.unwrap_or(LEGACY[0]))),
            ("capabilities", abilities()),
            ("serverInfo", about_havn()),
            ("instructions", json!(instructions)),
        ])
    }

    pub fn unknown_method(&self) -> Fault {
        let status = match self.era {
            Era::Modern => StatusCode::NOT_FOUND,
            Era::Legacy => StatusCode::OK,
        };
        let message = format!("Method not found: {}", self.method);
        Fault::new(status, UNKNOWN_METHOD, message)
    }

    pub fn answer(self, mut result: Fields) -> Response {
        if self.era == Era::Modern {
            result.insert("resultType".to_owned(), json!("complete"));
            result.insert("_meta".to_owned(), json!({ META_SERVER: about_havn() }));
        }
        Json(json!({ "jsonrpc": "2.0", "id": self.id, "result": result })).into_response()
    }
}

/// The answer to `server/discover`.
pub(super) fn discovery(instructions: &str) -> Fields {
    kept(fields([
        ("supportedVersions", json!(versions())),
        ("capabilities", abilities()),
        ("instructions", json!(instructions)),
    ]))
}

/// `result`, which is the same for every caller while this Havn runs. A
/// legacy client does not read that and is not harmed by it.
pub(super) fn kept(mut result: Fields) -> Fields {
    result.insert("ttlMs".to_owned(), json!(KEPT_MS));
    result.insert("cacheScope".to_owned(), json!("public"));
    result
}

pub(super) fn fields<const N: usize>(fields: [(&str, Value); N]) -> Fields {
    let named = fields.into_iter();
    named
        .map(|(name, value)| (name.to_owned(), value))
        .collect()
}

fn versions() -> Vec<&'static str> {
    MODERN.into_iter().chain(LEGACY).collect()
}

fn abilities() -> Value {
    json!({ "tools": {} })
}

fn about_havn() -> Value {
    json!({ "name": "havn", "title": "Havn", "version": env!("CARGO_PKG_VERSION") })
}

/// Why a message gets no result: a JSON-RPC error with its HTTP status.
#[derive(Debug)]
pub(super) struct Fault {
    status: StatusCode,
    id: Option<Value>,
    code: i64,
    message: String,
    data: Option<Value>,
}

impl Fault {
    fn new(status: StatusCode, code: i64, message: impl Into<String>) -> Self {
        Self {
            status,
            id: None,
            code,
            message: message.into(),
            data: None,
        }
    }

    /// Refused before anyone read the message. The status is the code too:
    /// the protocol has none for this.
    pub fn http(status: StatusCode, message: impl Into<String>) -> Self {
        Self::new(status, i64::from(status.as_u16()), message)
    }

    /// What a method was given does not fit it.
    pub fn params(message: impl Into<String>) -> Self {
        Self::new(StatusCode::OK, WRONG_PARAMS, message)
    }

    fn malformed(code: i64, message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, code, message)
    }

    fn mismatch(what: impl std::fmt::Display) -> Self {
        Self::malformed(HEADER_MISMATCH, format!("Header mismatch: {what}"))
    }

    fn unsupported(version: &str) -> Self {
        Self {
            data: Some(json!({ "supported": versions(), "requested": version })),
            ..Self::malformed(UNSUPPORTED_VERSION, "Unsupported protocol version")
        }
    }

    /// The same, as the answer to request `id`.
    pub fn about(self, id: Value) -> Self {
        Self {
            id: Some(id),
            ..self
        }
    }
}

impl IntoResponse for Fault {
    fn into_response(self) -> Response {
        let mut error = json!({ "code": self.code, "message": self.message });
        if let Some(data) = self.data {
            error["data"] = data;
        }
        let mut body = json!({ "jsonrpc": "2.0", "error": error });
        // Left out, not null, when it is not known which request failed.
        if let Some(id) = self.id {
            body["id"] = id;
        }
        let mut response = (self.status, Json(body)).into_response();
        if self.status == StatusCode::UNAUTHORIZED {
            let scheme = HeaderValue::from_static("Bearer");
            response.headers_mut().insert(WWW_AUTHENTICATE, scheme);
        }
        response
    }
}

/// Reads the one message in `body`.
pub(super) fn read(headers: &HeaderMap, body: &[u8]) -> Result<Message, Fault> {
    let message: Value = serde_json::from_slice(body)
        .map_err(|error| Fault::malformed(NOT_JSON, format!("This is not JSON: {error}.")))?;
    let wrong = |message: &str| Fault::malformed(NOT_A_REQUEST, message);
    let Value::Object(mut message) = message else {
        return Err(wrong(
            "Send one message at a time, as a JSON object. No version Havn speaks has batches.",
        ));
    };
    if message.get("jsonrpc") != Some(&json!("2.0")) {
        return Err(wrong("This is not a JSON-RPC 2.0 message."));
    }
    let id = message.remove("id");
    let method = match message.remove("method") {
        Some(Value::String(method)) => method,
        // An answer to a question, though Havn asks none.
        None if message.contains_key("result") || message.contains_key("error") => {
            return Ok(Message::Notice);
        }
        _ => return Err(wrong("The message names no method.")),
    };
    let Some(id) = id else {
        return Ok(Message::Notice);
    };
    if !(id.is_string() || id.is_i64() || id.is_u64()) {
        return Err(wrong("The id of a request is text or a whole number."));
    }
    let params = match message.remove("params") {
        None => Fields::new(),
        Some(Value::Object(params)) => params,
        Some(_) => return Err(Fault::params("params is an object.").about(id)),
    };
    match era(headers, &method, &params) {
        Ok(era) => Ok(Message::Request(Request {
            id,
            method,
            params,
            era,
        })),
        Err(fault) => Err(fault.about(id)),
    }
}

/// How the client speaks, from what it says in the request and beside it.
fn era(headers: &HeaderMap, method: &str, params: &Fields) -> Result<Era, Fault> {
    let meta = params.get("_meta").and_then(Value::as_object);
    if let Some(version) = meta.and_then(|meta| meta.get(META_VERSION)) {
        check_modern(headers, method, params, version)?;
        return match meta.and_then(|meta| meta.get(META_ABILITIES)) {
            Some(Value::Object(_)) => Ok(Era::Modern),
            _ => Err(missing(META_ABILITIES)),
        };
    }
    if method == "initialize" {
        return Ok(Era::Legacy);
    }
    match header(headers, VERSION_HEADER) {
        Some(version) if LEGACY.contains(&version.as_str()) => Ok(Era::Legacy),
        Some(version) if MODERN.contains(&version.as_str()) => Err(missing(META_VERSION)),
        Some(version) => Err(Fault::unsupported(&version)),
        None => Err(Fault::mismatch(
            "the MCP-Protocol-Version header is missing",
        )),
    }
}

fn missing(field: &str) -> Fault {
    Fault::malformed(WRONG_PARAMS, format!("params._meta has no {field}."))
}

/// Refuses a modern request whose headers say something else than its body:
/// what stands between a client and Havn goes by the headers.
fn check_modern(
    headers: &HeaderMap,
    method: &str,
    params: &Fields,
    version: &Value,
) -> Result<(), Fault> {
    let Some(version) = version.as_str() else {
        return Err(missing(META_VERSION));
    };
    let name = params.get("name").and_then(Value::as_str);
    let mirrored = [
        (VERSION_HEADER, "MCP-Protocol-Version", Some(version)),
        (METHOD_HEADER, "Mcp-Method", Some(method)),
        (
            NAME_HEADER,
            "Mcp-Name",
            name.filter(|_| method == "tools/call"),
        ),
    ];
    for (name, shown, said) in mirrored {
        let Some(said) = said else { continue };
        match header(headers, name) {
            None => return Err(Fault::mismatch(format!("the {shown} header is missing"))),
            Some(value) if value != said => {
                return Err(Fault::mismatch(format!(
                    "{shown} header value '{value}' does not match body value '{said}'"
                )));
            }
            Some(_) => {}
        }
    }
    if !MODERN.contains(&version) {
        return Err(Fault::unsupported(version));
    }
    Ok(())
}

/// The value of a header, which may be wrapped as `=?base64?…?=` when it is
/// not plain text. What cannot be read counts as not there.
fn header(headers: &HeaderMap, name: &str) -> Option<String> {
    let value = headers.get(name)?.to_str().ok()?;
    let wrapped = value.strip_prefix("=?base64?");
    match wrapped.and_then(|value| value.strip_suffix("?=")) {
        Some(encoded) => String::from_utf8(STANDARD.decode(encoded).ok()?).ok(),
        None => Some(value.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(given: &[(&'static str, &str)]) -> HeaderMap {
        given
            .iter()
            .map(|(name, value)| {
                let name = axum::http::HeaderName::from_static(name);
                (name, value.parse().unwrap())
            })
            .collect()
    }

    fn code(headers: &HeaderMap, body: &str) -> i64 {
        match read(headers, body.as_bytes()) {
            Ok(message) => panic!("{message:?} was let through"),
            Err(fault) => fault.code,
        }
    }

    #[test]
    fn what_is_no_single_request_is_refused_and_a_notice_wants_no_answer() {
        let none = HeaderMap::new();
        assert_eq!(code(&none, "{"), NOT_JSON);
        assert_eq!(code(&none, "[]"), NOT_A_REQUEST);
        assert_eq!(code(&none, r#"{"id":1,"method":"ping"}"#), NOT_A_REQUEST);
        for id in ["null", "1.5", "[]"] {
            let body = format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"ping"}}"#);
            assert_eq!(code(&none, &body), NOT_A_REQUEST, "{id}");
        }
        for notice in [
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            r#"{"jsonrpc":"2.0","id":1,"result":{}}"#,
        ] {
            let read = read(&none, notice.as_bytes()).unwrap();
            assert!(matches!(read, Message::Notice), "{notice}");
        }
    }

    #[test]
    fn a_name_that_is_no_plain_text_is_unwrapped_before_it_is_compared() {
        let called = |name: &str| {
            let headers = headers(&[
                (VERSION_HEADER, MODERN[0]),
                (METHOD_HEADER, "tools/call"),
                (NAME_HEADER, name),
            ]);
            let body = json!({
                "jsonrpc": "2.0", "id": "a", "method": "tools/call",
                "params": {
                    "name": "list_apps",
                    "_meta": { META_VERSION: MODERN[0], META_ABILITIES: {} },
                },
            });
            read(&headers, body.to_string().as_bytes()).map(|_| ())
        };
        assert!(called("list_apps").is_ok());
        assert!(called("=?base64?bGlzdF9hcHBz?=").is_ok());
        for other in ["List_apps", "=?base64?c3RvcF9hcHA=?=", "=?base64?%%?="] {
            assert_eq!(called(other).unwrap_err().code, HEADER_MISMATCH, "{other}");
        }
    }
}

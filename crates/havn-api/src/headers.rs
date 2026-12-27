//! What every answer tells the browser about itself.

use axum::extract::Request;
use axum::http::HeaderValue;
use axum::http::header::{
    CACHE_CONTROL, CONTENT_SECURITY_POLICY, REFERRER_POLICY, X_CONTENT_TYPE_OPTIONS,
    X_FRAME_OPTIONS,
};
use axum::middleware::Next;
use axum::response::Response;
use havn_api_types::paths;

/// Adds the headers. No page may show Havn in a frame: the apps Havn hosts
/// are often on the same site, where the session cookie comes along. Files
/// are only what their type says, and no address is passed on to where a
/// link leads. The state can hold a secret someone asked to see, so nothing
/// from the API is kept.
pub(crate) async fn add(request: Request, next: Next) -> Response {
    let path = request.uri().path();
    let api = path.starts_with(paths::API_PREFIX) || path == paths::MCP;
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    for (name, value) in [
        (CONTENT_SECURITY_POLICY, "frame-ancestors 'none'"),
        (X_FRAME_OPTIONS, "DENY"),
        (X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (REFERRER_POLICY, "no-referrer"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    if api {
        headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    response
}

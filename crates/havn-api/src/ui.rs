use std::borrow::Cow;

use axum::extract::State;
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::http::{Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use havn_api_types::paths;

use crate::AppState;
use crate::error::ApiFailure;

/// The built web UI as files. Implemented by whoever embeds a UI build;
/// the files can come from any framework's output directory.
pub trait UiAssets: Send + Sync + 'static {
    /// `path` is relative, without a leading slash, such as `assets/app.js`.
    fn get(&self, path: &str) -> Option<UiAsset>;
}

pub struct UiAsset {
    pub content_type: String,
    pub bytes: Cow<'static, [u8]>,
}

/// Put in the page this server serves, so the UI knows a server stands
/// behind it. A page without it (from `cargo xtask ui`, say) runs on the
/// simulated cluster. The UI reads the name; see `ui/dioxus`.
pub const BACKEND_META: &str = r#"<meta name="havn-backend" content="server">"#;

/// Where a program looks for what a site says about itself. An AI agent
/// whose token is refused looks here for another way to sign in.
const WELL_KNOWN: &str = "/.well-known/";

/// The fallback for every path no API route claimed. Only a browser that
/// opens a page is given one: a program would take it for its answer.
pub(crate) async fn serve(State(state): State<AppState>, method: Method, uri: Uri) -> Response {
    if uri.path().starts_with(paths::API_PREFIX) {
        return ApiFailure::not_found("no such API endpoint").into_response();
    }
    if uri.path().starts_with(paths::GIT) {
        return crate::git::elsewhere();
    }
    let opens = method == Method::GET || method == Method::HEAD;
    if !opens || uri.path().starts_with(WELL_KNOWN) {
        return ApiFailure::not_found("Havn has nothing at this address.").into_response();
    }
    let Some(ui) = &state.ui else {
        return (
            StatusCode::NOT_FOUND,
            "This build of Havn has no web UI embedded. The API is under /api/ui/v1.",
        )
            .into_response();
    };

    let file = uri.path().trim_start_matches('/');
    // The UI routes on the client, so any unknown path gets the app shell.
    let (shell, asset) = match ui.get(file).filter(|_| !file.is_empty()) {
        Some(asset) => (file == "index.html", Some(asset)),
        None => (true, ui.get("index.html")),
    };
    match asset {
        // Asked for again each time: after Havn is replaced, a page kept from
        // before would not understand the new server.
        Some(asset) if shell => (
            [
                (CONTENT_TYPE, asset.content_type),
                (CACHE_CONTROL, "no-cache".to_owned()),
            ],
            with_backend(&asset.bytes),
        )
            .into_response(),
        Some(asset) => ([(CONTENT_TYPE, asset.content_type)], asset.bytes).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            "The embedded web UI has no index.html.",
        )
            .into_response(),
    }
}

/// The app shell with [`BACKEND_META`] in its head.
fn with_backend(page: &[u8]) -> Vec<u8> {
    let page = String::from_utf8_lossy(page);
    match page.find("</head>") {
        Some(end) => format!("{}{BACKEND_META}{}", &page[..end], &page[end..]).into_bytes(),
        None => format!("{BACKEND_META}{page}").into_bytes(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shell_says_a_server_stands_behind_it() {
        let page = with_backend(b"<html><head><title>Havn</title></head><body></body></html>");
        let page = String::from_utf8(page).unwrap();
        assert!(page.contains(&format!("{BACKEND_META}</head>")), "{page}");
    }
}

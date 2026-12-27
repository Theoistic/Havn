//! The web UI, embedded at compile time from `ui/dist/public`.
//!
//! This is the whole coupling between the server and the UI: a directory
//! of static files. Whatever builds that directory can be swapped freely.

use havn_api::{UiAsset, UiAssets};

#[derive(rust_embed::RustEmbed)]
#[folder = "../../ui/dist/public"]
struct Dist;

pub struct EmbeddedUi;

impl UiAssets for EmbeddedUi {
    fn get(&self, path: &str) -> Option<UiAsset> {
        let file = Dist::get(path)?;
        Some(UiAsset {
            content_type: mime_guess::from_path(path)
                .first_or_octet_stream()
                .to_string(),
            bytes: file.data,
        })
    }
}

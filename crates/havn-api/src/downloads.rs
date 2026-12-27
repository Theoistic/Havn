//! Files: what a command made for the caller, at an address that works once.

use axum::body::Body;
use axum::extract::{Path, State as Shared};
use axum::http::Method;
use axum::http::header::{CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_TYPE};
use axum::response::{IntoResponse, Response};
use havn_engine::Contents;
use tokio::fs::File;
use tokio_util::io::ReaderStream;

use crate::AppState;
use crate::error::ApiFailure;
use crate::extract::Caller;

/// The same for an address that never was, was used, is too old or is
/// somebody else's, so that it says nothing about any of them.
fn nothing_here() -> ApiFailure {
    ApiFailure::not_found(
        "There is no file for you at this address. An address works once and for a short while: ask for the file again.",
    )
}

/// Sends the file. A `HEAD` request gets here too, and does not use the
/// address up: only a `GET` hands the file over.
pub(crate) async fn fetch(
    Shared(state): Shared<AppState>,
    Path(secret): Path<String>,
    method: Method,
    caller: Caller,
) -> Result<Response, ApiFailure> {
    let offer = state
        .engine
        .download(caller.signed_in()?, &secret, method == Method::GET)
        .ok_or_else(nothing_here)?;
    let (length, body) = match offer.contents {
        Contents::Text(text) => (text.len() as u64, Body::from(text)),
        // It may have been removed since it was asked for.
        Contents::File(path) => {
            let file = File::open(path).await.map_err(|_| nothing_here())?;
            let length = file.metadata().await.map_err(|_| nothing_here())?.len();
            (length, Body::from_stream(ReaderStream::new(file)))
        }
    };
    let headers = [
        (CONTENT_TYPE, offer.content_type.to_owned()),
        (CONTENT_LENGTH, length.to_string()),
        (
            CONTENT_DISPOSITION,
            format!("attachment; filename=\"{}\"", offer.name),
        ),
    ];
    Ok((headers, body).into_response())
}

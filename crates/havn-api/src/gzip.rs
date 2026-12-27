//! Compresses the state for a client that can read it so, and unpacks what
//! a client sent compressed. On a busy
//! installation it is megabytes of JSON, and every open page is sent it
//! once a second.
//!
//! Compressing a secret together with words someone else chose can give the
//! secret away by the size of the answer. That takes a site that makes the
//! browser ask for the state again and again, and the session cookie is not
//! sent with requests from other sites. The passkey ceremonies are left as
//! they are.

use std::io::{self, Write};

use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::http::header::{ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_LENGTH};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use flate2::Compression;
use flate2::write::{GzDecoder, GzEncoder};
use futures_util::stream;
use futures_util::{StreamExt as _, TryStreamExt as _};
use havn_engine::builds::Pieces;

/// What is smaller than this is sent as it is.
const WORTH_IT: usize = 4 * 1024;

/// How much of what a client packed is unpacked at a time. It can become a
/// thousand times as much, and all of that is in memory at once.
const SLICE: usize = 4 * 1024;

pub(crate) async fn compress(request: Request, next: Next) -> Response {
    let accepted = reads_gzip(request.headers());
    let response = next.run(request).await;
    if !accepted {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    let Ok(plain) = to_bytes(body, usize::MAX).await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    if plain.len() < WORTH_IT {
        return Response::from_parts(parts, Body::from(plain));
    }
    match gzip(&plain) {
        Ok(small) => {
            parts.headers.remove(CONTENT_LENGTH);
            parts
                .headers
                .insert(CONTENT_ENCODING, HeaderValue::from_static("gzip"));
            Response::from_parts(parts, Body::from(small))
        }
        Err(_) => Response::from_parts(parts, Body::from(plain)),
    }
}

/// `packed` as it was before a client packed it.
pub(crate) fn unpack(packed: Pieces) -> Pieces {
    let sliced = packed.map_ok(|piece| {
        let slices = piece.chunks(SLICE).map(|part| Ok(part.to_vec()));
        stream::iter(slices.collect::<Vec<io::Result<_>>>())
    });
    let sliced = sliced.try_flatten().boxed();
    let decoder = Some(GzDecoder::new(Vec::new()));
    stream::try_unfold((sliced, decoder), |(mut packed, decoder)| async move {
        let Some(mut decoder) = decoder else {
            return Ok(None);
        };
        Ok(Some(match packed.try_next().await? {
            Some(piece) => {
                decoder.write_all(&piece)?;
                let plain = std::mem::take(decoder.get_mut());
                (plain, (packed, Some(decoder)))
            }
            // Fails if what came was cut off.
            None => (decoder.finish()?, (packed, None)),
        }))
    })
    .boxed()
}

/// The fastest level: what the slower ones save is not worth a second of
/// every open page.
fn gzip(plain: &[u8]) -> io::Result<Vec<u8>> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(plain)?;
    encoder.finish()
}

fn reads_gzip(headers: &HeaderMap) -> bool {
    headers
        .get_all(ACCEPT_ENCODING)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|coding| {
            let (name, weight) = coding.split_once(';').unwrap_or((coding, ""));
            // `q=0` is how a client says it does not want one.
            let refused = weight
                .trim()
                .strip_prefix("q=")
                .is_some_and(|weight| weight.parse() == Ok(0.0));
            name.trim().eq_ignore_ascii_case("gzip") && !refused
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn what_a_client_packed_is_unpacked_and_a_part_of_it_is_an_error() {
        let plain = b"0032want 4f2c1a9".repeat(500);
        let packed = gzip(&plain).unwrap();
        let unpacked = |packed: &[u8]| {
            let pieces: Vec<_> = packed.chunks(7).map(|piece| Ok(piece.to_vec())).collect();
            unpack(stream::iter(pieces).boxed()).try_concat()
        };
        assert_eq!(unpacked(&packed).await.unwrap(), plain);
        assert!(unpacked(&packed[..packed.len() / 2]).await.is_err());
    }

    #[tokio::test]
    async fn little_that_becomes_a_lot_is_never_all_in_memory() {
        let plain = vec![0; 64 * 1024 * 1024];
        let packed = gzip(&plain).unwrap();
        assert!(packed.len() < plain.len() / 200, "{}", packed.len());
        let mut unpacked = unpack(stream::iter([Ok(packed)]).boxed());
        let (mut all, mut longest) = (0, 0);
        while let Some(piece) = unpacked.try_next().await.unwrap() {
            all += piece.len();
            longest = longest.max(piece.len());
        }
        assert_eq!(all, plain.len());
        assert!(longest <= SLICE * 1100, "{longest} bytes at once");
    }

    #[test]
    fn gzip_is_sent_only_to_who_asks_for_it() {
        for (asked, expected) in [
            ("gzip, deflate, br, zstd", true),
            ("br;q=1.0, GZIP;q=0.5", true),
            ("gzip;q=0, br", false),
            ("gzip; q=0.0", false),
            ("identity", false),
            ("", false),
        ] {
            let mut headers = HeaderMap::new();
            headers.insert(ACCEPT_ENCODING, HeaderValue::from_static(asked));
            assert_eq!(reads_gzip(&headers), expected, "{asked}");
        }
        assert!(!reads_gzip(&HeaderMap::new()));
    }
}

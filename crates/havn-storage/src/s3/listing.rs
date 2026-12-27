//! Listing buckets, and the objects in one.

use s3s::dto::*;
use s3s::{S3Request, S3Response, S3Result, s3_error};

use super::Service;
use crate::list::{Ask, Page};
use crate::names::hex;
use crate::object::Object;

/// The most keys one page holds, and what a client gets without asking.
const MOST_KEYS: usize = 1_000;

/// The buckets the key that asks opens.
pub fn buckets(
    service: &Service,
    req: &S3Request<ListBucketsInput>,
) -> S3Result<S3Response<ListBucketsOutput>> {
    let access = service.gate.access();
    let key = req
        .credentials
        .as_ref()
        .and_then(|credentials| access.key(&credentials.access_key))
        .ok_or_else(|| s3_error!(AccessDenied))?;
    let buckets = access
        .buckets
        .iter()
        .filter(|bucket| key.opens(&bucket.name))
        .filter_map(|bucket| {
            let created = service.store.bucket(&bucket.name).ok()?.created();
            Some(Bucket {
                name: Some(bucket.name.clone()),
                creation_date: created.map(Into::into),
                ..Default::default()
            })
        })
        .collect();
    Ok(S3Response::new(ListBucketsOutput {
        buckets: Some(buckets),
        ..Default::default()
    }))
}

pub fn objects_v2(
    service: &Service,
    input: ListObjectsV2Input,
) -> S3Result<S3Response<ListObjectsV2Output>> {
    let bucket = service.bucket(&input.bucket)?;
    let after = match &input.continuation_token {
        Some(token) => Some(unhex(token).ok_or_else(|| {
            s3_error!(
                InvalidArgument,
                "The continuation token is not one Havn gave."
            )
        })?),
        None => input.start_after.clone(),
    };
    let prefix = input.prefix.clone().unwrap_or_default();
    let max = most(input.max_keys);
    let page = bucket.list(&Ask {
        prefix: &prefix,
        delimiter: input.delimiter.as_deref(),
        after: after.as_deref(),
        max,
    });
    let count = page.objects.len() + page.prefixes.len();
    let (contents, common_prefixes, next) = parts(page);
    Ok(S3Response::new(ListObjectsV2Output {
        name: Some(input.bucket),
        prefix: Some(prefix),
        delimiter: input.delimiter,
        max_keys: input.max_keys.or(Some(MOST_KEYS as i32)),
        key_count: i32::try_from(count).ok(),
        continuation_token: input.continuation_token,
        start_after: input.start_after,
        is_truncated: Some(next.is_some()),
        next_continuation_token: next.map(|next| hex(next.as_bytes())),
        contents: Some(contents),
        common_prefixes: Some(common_prefixes),
        ..Default::default()
    }))
}

pub fn objects_v1(
    service: &Service,
    input: ListObjectsInput,
) -> S3Result<S3Response<ListObjectsOutput>> {
    let bucket = service.bucket(&input.bucket)?;
    let prefix = input.prefix.clone().unwrap_or_default();
    let page = bucket.list(&Ask {
        prefix: &prefix,
        delimiter: input.delimiter.as_deref(),
        after: input.marker.as_deref(),
        max: most(input.max_keys),
    });
    let (contents, common_prefixes, next) = parts(page);
    Ok(S3Response::new(ListObjectsOutput {
        name: Some(input.bucket),
        prefix: Some(prefix),
        delimiter: input.delimiter.clone(),
        marker: input.marker,
        max_keys: input.max_keys.or(Some(MOST_KEYS as i32)),
        is_truncated: Some(next.is_some()),
        // S3 gives the next marker only when a delimiter is used.
        next_marker: next.filter(|_| input.delimiter.is_some()),
        contents: Some(contents),
        common_prefixes: Some(common_prefixes),
        ..Default::default()
    }))
}

/// The page size a client asked for, within S3's bounds.
pub(super) fn most(asked: Option<i32>) -> usize {
    asked.map_or(MOST_KEYS, |asked| {
        usize::try_from(asked).unwrap_or(0).min(MOST_KEYS)
    })
}

fn parts(page: Page) -> (Vec<s3s::dto::Object>, Vec<CommonPrefix>, Option<String>) {
    let contents = page.objects.iter().map(shown).collect();
    let prefixes = page
        .prefixes
        .into_iter()
        .map(|prefix| CommonPrefix {
            prefix: Some(prefix),
        })
        .collect();
    (contents, prefixes, page.next)
}

fn shown(object: &Object) -> s3s::dto::Object {
    s3s::dto::Object {
        key: Some(object.key.clone()),
        size: i64::try_from(object.size).ok(),
        e_tag: Some(ETag::Strong(object.etag.clone())),
        last_modified: Some(object.modified_at().into()),
        ..Default::default()
    }
}

fn unhex(text: &str) -> Option<String> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    let bytes: Option<Vec<u8>> = (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(text.get(at..at + 2)?, 16).ok())
        .collect();
    String::from_utf8(bytes?).ok()
}

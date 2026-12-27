//! Putting, getting, copying and deleting single objects.

use std::sync::Arc;

use base64::Engine as _;
use s3s::dto::*;
use s3s::{S3Request, S3Response, S3Result, s3_error};
use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _};
use tokio_util::io::ReaderStream;

use super::said::{Kept, said};
use super::{Service, blocking, check_key, fail};
use crate::names::hex;
use crate::object::{Object, now_millis};
use crate::receive::{Room, receive};
use crate::store::{Bucket, Condition};

pub async fn put(
    service: &Service,
    S3Request { mut input, uri, .. }: S3Request<PutObjectInput>,
) -> S3Result<S3Response<PutObjectOutput>> {
    check_key(&input.key)?;
    let bucket = service.bucket(&input.bucket)?;
    let said = said!(input);
    said.check(&uri, service.is_public(&input.bucket))?;
    let kept = said.kept.checked()?;
    let body = input.body.ok_or_else(|| s3_error!(IncompleteBody))?;
    let limit = service.limit(&input.bucket);
    let receiving = bucket.receiving();
    let received = receive(body, &receiving, room(&bucket, &input.key, limit))
        .await
        .map_err(fail)?;
    if let Some(sent) = &input.content_md5
        && *sent != base64::engine::general_purpose::STANDARD.encode(received.md5)
    {
        crate::store::remove_quietly(&receiving);
        return Err(s3_error!(BadDigest));
    }
    let object = Object {
        key: input.key,
        data: String::new(),
        size: received.size,
        etag: hex(&received.md5),
        content_type: kept.content_type,
        headers: kept.headers,
        modified: now_millis(),
        metadata: kept.metadata,
    };
    let condition = Condition {
        if_match: input.if_match,
        if_none_match: input.if_none_match,
    };
    let stored = commit(&bucket, receiving, object, limit, condition).await?;
    Ok(S3Response::new(PutObjectOutput {
        e_tag: Some(ETag::Strong(stored.etag)),
        size: i64::try_from(stored.size).ok(),
        ..Default::default()
    }))
}

pub async fn get(
    service: &Service,
    input: GetObjectInput,
) -> S3Result<S3Response<GetObjectOutput>> {
    let bucket = service.bucket(&input.bucket)?;
    let (object, path) = bucket.get(&input.key).map_err(fail)?;
    let mut file = tokio::fs::File::open(&path)
        .await
        .map_err(|_| s3_error!(NoSuchKey))?;
    let (span, content_range) = match &input.range {
        None => (0..object.size, None),
        Some(range) => {
            let span = range.check(object.size)?;
            let shown = format!("bytes {}-{}/{}", span.start, span.end - 1, object.size);
            (span, Some(shown))
        }
    };
    if span.start > 0 {
        file.seek(std::io::SeekFrom::Start(span.start))
            .await
            .map_err(|error| fail(error.into()))?;
    }
    let length = span.end - span.start;
    let body = ReaderStream::new(file.take(length));
    Ok(S3Response::new(GetObjectOutput {
        body: Some(StreamingBlob::wrap(body)),
        content_length: i64::try_from(length).ok(),
        content_range,
        accept_ranges: Some("bytes".to_owned()),
        last_modified: Some(object.modified_at().into()),
        metadata: shown_metadata(&object),
        e_tag: Some(ETag::Strong(object.etag)),
        content_type: object.content_type,
        cache_control: object.headers.cache_control,
        content_disposition: object.headers.content_disposition,
        content_encoding: object.headers.content_encoding,
        content_language: object.headers.content_language,
        expires: object.headers.expires,
        ..Default::default()
    }))
}

pub fn head(service: &Service, input: HeadObjectInput) -> S3Result<S3Response<HeadObjectOutput>> {
    let bucket = service.bucket(&input.bucket)?;
    let (object, _) = bucket.get(&input.key).map_err(fail)?;
    Ok(S3Response::new(HeadObjectOutput {
        content_length: i64::try_from(object.size).ok(),
        accept_ranges: Some("bytes".to_owned()),
        last_modified: Some(object.modified_at().into()),
        metadata: shown_metadata(&object),
        e_tag: Some(ETag::Strong(object.etag)),
        content_type: object.content_type,
        cache_control: object.headers.cache_control,
        content_disposition: object.headers.content_disposition,
        content_encoding: object.headers.content_encoding,
        content_language: object.headers.content_language,
        expires: object.headers.expires,
        ..Default::default()
    }))
}

pub async fn delete(
    service: &Service,
    input: DeleteObjectInput,
) -> S3Result<S3Response<DeleteObjectOutput>> {
    let bucket = service.bucket(&input.bucket)?;
    let key = input.key;
    blocking(move || bucket.delete(&key)).await?;
    Ok(S3Response::new(DeleteObjectOutput::default()))
}

pub async fn delete_many(
    service: &Service,
    input: DeleteObjectsInput,
) -> S3Result<S3Response<DeleteObjectsOutput>> {
    let bucket = service.bucket(&input.bucket)?;
    let quiet = input.delete.quiet.unwrap_or(false);
    let keys: Vec<String> = input
        .delete
        .objects
        .into_iter()
        .map(|object| object.key)
        .collect();
    let results = blocking(move || {
        Ok(keys
            .into_iter()
            .map(|key| {
                let result = bucket.delete(&key);
                (key, result)
            })
            .collect::<Vec<_>>())
    })
    .await?;
    let mut deleted = Vec::new();
    let mut errors = Vec::new();
    for (key, result) in results {
        match result {
            Ok(()) if quiet => {}
            Ok(()) => deleted.push(DeletedObject {
                key: Some(key),
                ..Default::default()
            }),
            Err(error) => {
                let error = fail(error);
                errors.push(s3s::dto::Error {
                    code: Some(error.code().as_str().to_owned()),
                    key: Some(key),
                    message: error.message().map(str::to_owned),
                    ..Default::default()
                });
            }
        }
    }
    Ok(S3Response::new(DeleteObjectsOutput {
        deleted: Some(deleted),
        errors: Some(errors),
        ..Default::default()
    }))
}

pub async fn copy(
    service: &Service,
    S3Request { mut input, uri, .. }: S3Request<CopyObjectInput>,
) -> S3Result<S3Response<CopyObjectOutput>> {
    check_key(&input.key)?;
    let said = said!(input);
    said.check(&uri, service.is_public(&input.bucket))?;
    let CopySource::Bucket {
        bucket: from_bucket,
        key: from_key,
        ..
    } = &input.copy_source
    else {
        return Err(s3_error!(
            NotImplemented,
            "Only copies from a bucket are supported."
        ));
    };
    let source = service.bucket(from_bucket)?;
    let (original, path) = source.get(from_key).map_err(fail)?;
    let bucket = service.bucket(&input.bucket)?;
    let limit = service.limit(&input.bucket);
    if let Some(room) = room(&bucket, &input.key, limit)
        && original.size > room.free
    {
        return Err(fail(crate::store::Error::Full(room.limit)));
    }
    let replace = input
        .metadata_directive
        .as_ref()
        .is_some_and(|directive| directive.as_str() == MetadataDirective::REPLACE);
    let kept = if replace {
        said.kept.checked()?
    } else {
        Kept {
            content_type: original.content_type,
            headers: original.headers,
            metadata: original.metadata,
        }
    };
    let receiving = bucket.receiving();
    if let Err(error) = tokio::fs::copy(&path, &receiving).await {
        crate::store::remove_quietly(&receiving);
        return Err(fail(error.into()));
    }
    let object = Object {
        key: input.key,
        data: String::new(),
        size: original.size,
        etag: original.etag,
        content_type: kept.content_type,
        headers: kept.headers,
        modified: now_millis(),
        metadata: kept.metadata,
    };
    let condition = Condition {
        if_match: input.if_match,
        if_none_match: input.if_none_match,
    };
    let stored = commit(&bucket, receiving, object, limit, condition).await?;
    Ok(S3Response::new(CopyObjectOutput {
        copy_object_result: Some(CopyObjectResult {
            e_tag: Some(ETag::Strong(stored.etag.clone())),
            last_modified: Some(stored.modified_at().into()),
            ..Default::default()
        }),
        ..Default::default()
    }))
}

/// Makes what was received into `receiving` the object, off the async
/// threads.
pub async fn commit(
    bucket: &Arc<Bucket>,
    receiving: std::path::PathBuf,
    object: Object,
    limit: Option<u64>,
    condition: Condition,
) -> S3Result<Object> {
    let bucket = Arc::clone(bucket);
    blocking(move || bucket.commit(&receiving, object, limit, &condition)).await
}

/// How much more `bucket` may take for `key`, which may replace an object.
fn room(bucket: &Bucket, key: &str, limit: Option<u64>) -> Option<Room> {
    let limit = limit?;
    let shelf = bucket.shelf();
    let replaced = shelf.objects.get(key).map_or(0, |object| object.size);
    Some(Room {
        free: limit.saturating_sub(shelf.bytes - replaced),
        limit,
    })
}

fn shown_metadata(object: &Object) -> Option<Metadata> {
    (!object.metadata.is_empty()).then(|| object.metadata.clone().into_iter().collect())
}

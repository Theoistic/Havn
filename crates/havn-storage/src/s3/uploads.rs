//! Multipart uploads over S3.

use s3s::dto::*;
use s3s::{S3Request, S3Response, S3Result, s3_error};

use super::listing::most;
use super::said::said;
use super::{Service, blocking, check_key, fail};
use crate::list::rolled_up;
use crate::multipart::{self, MAX_PARTS, UnderWay, Upload};
use crate::object;
use crate::store::Condition;

pub async fn create(
    service: &Service,
    S3Request { mut input, uri, .. }: S3Request<CreateMultipartUploadInput>,
) -> S3Result<S3Response<CreateMultipartUploadOutput>> {
    check_key(&input.key)?;
    let bucket = service.bucket(&input.bucket)?;
    let said = said!(input);
    said.check(&uri, service.is_public(&input.bucket))?;
    let kept = said.kept.checked()?;
    let upload = Upload {
        key: input.key.clone(),
        content_type: kept.content_type,
        headers: kept.headers,
        metadata: kept.metadata,
    };
    let id = multipart::create(&bucket, &upload).await.map_err(fail)?;
    Ok(S3Response::new(CreateMultipartUploadOutput {
        bucket: Some(input.bucket),
        key: Some(input.key),
        upload_id: Some(id),
        ..Default::default()
    }))
}

pub async fn part(
    service: &Service,
    input: UploadPartInput,
) -> S3Result<S3Response<UploadPartOutput>> {
    let bucket = service.bucket(&input.bucket)?;
    let body = input.body.ok_or_else(|| s3_error!(IncompleteBody))?;
    let limit = service.limit(&input.bucket);
    let part = multipart::upload_part(
        &bucket,
        &input.upload_id,
        &input.key,
        input.part_number,
        body,
        limit,
    )
    .await
    .map_err(fail)?;
    Ok(S3Response::new(UploadPartOutput {
        e_tag: Some(ETag::Strong(part.etag)),
        ..Default::default()
    }))
}

pub async fn list(
    service: &Service,
    input: ListPartsInput,
) -> S3Result<S3Response<ListPartsOutput>> {
    let bucket = service.bucket(&input.bucket)?;
    let after = input.part_number_marker.unwrap_or(0);
    let most = input
        .max_parts
        .map_or(1_000, |most| usize::try_from(most).unwrap_or(0).min(1_000));
    let all = multipart::parts(&bucket, &input.upload_id, &input.key)
        .await
        .map_err(fail)?;
    let mut later = all.into_iter().filter(|part| part.number > after);
    let page: Vec<multipart::Part> = later.by_ref().take(most).collect();
    let truncated = later.next().is_some();
    let next = page.last().map(|part| part.number).filter(|_| truncated);
    let parts = page
        .into_iter()
        .map(|part| Part {
            part_number: Some(part.number),
            size: i64::try_from(part.size).ok(),
            e_tag: Some(ETag::Strong(part.etag.clone())),
            last_modified: Some(object::at(part.modified).into()),
            ..Default::default()
        })
        .collect();
    Ok(S3Response::new(ListPartsOutput {
        bucket: Some(input.bucket),
        key: Some(input.key),
        upload_id: Some(input.upload_id),
        max_parts: input.max_parts.or(Some(1_000)),
        part_number_marker: input.part_number_marker,
        next_part_number_marker: next,
        is_truncated: Some(truncated),
        parts: Some(parts),
        ..Default::default()
    }))
}

/// The uploads that are neither finished nor given up, as a client asks for
/// them that wants to give up what it left behind.
pub async fn under_way(
    service: &Service,
    input: ListMultipartUploadsInput,
) -> S3Result<S3Response<ListMultipartUploadsOutput>> {
    let bucket = service.bucket(&input.bucket)?;
    let all = blocking(move || multipart::under_way(&bucket)).await?;
    let prefix = input.prefix.unwrap_or_default();
    let most = most(input.max_uploads);
    // Of the key a page ended on there may be more uploads.
    let is_later = |upload: &UnderWay| match (&input.key_marker, &input.upload_id_marker) {
        (None, _) => true,
        (Some(key), id) => {
            upload.key > *key || upload.key == *key && id.as_ref().is_some_and(|id| upload.id > *id)
        }
    };
    let (mut uploads, mut folders) = (Vec::new(), Vec::<String>::new());
    let (mut last, mut truncated) = (None, false);
    let wanted = |upload: &UnderWay| upload.key.starts_with(&prefix) && is_later(upload);
    for upload in all.into_iter().filter(wanted) {
        let folder = rolled_up(&upload.key, &prefix, input.delimiter.as_deref());
        if folder.is_none() || folder.as_ref() != folders.last() {
            if uploads.len() + folders.len() == most {
                truncated = true;
                break;
            }
            match folder {
                Some(folder) => folders.push(folder),
                None => uploads.push(MultipartUpload {
                    key: Some(upload.key.clone()),
                    upload_id: Some(upload.id.clone()),
                    initiated: Some(upload.since.into()),
                    ..Default::default()
                }),
            }
        }
        last = Some(upload);
    }
    let last = last.filter(|_| truncated);
    let common_prefixes = folders.into_iter().map(|folder| CommonPrefix {
        prefix: Some(folder),
    });
    Ok(S3Response::new(ListMultipartUploadsOutput {
        bucket: Some(input.bucket),
        prefix: Some(prefix),
        delimiter: input.delimiter,
        max_uploads: i32::try_from(most).ok(),
        key_marker: input.key_marker,
        upload_id_marker: input.upload_id_marker,
        is_truncated: Some(truncated),
        next_key_marker: last.as_ref().map(|upload| upload.key.clone()),
        next_upload_id_marker: last.map(|upload| upload.id),
        uploads: Some(uploads),
        common_prefixes: Some(common_prefixes.collect()),
        ..Default::default()
    }))
}

pub async fn complete(
    service: &Service,
    input: CompleteMultipartUploadInput,
) -> S3Result<S3Response<CompleteMultipartUploadOutput>> {
    let bucket = service.bucket(&input.bucket)?;
    let chosen: Vec<(i32, String)> = input
        .multipart_upload
        .and_then(|upload| upload.parts)
        .unwrap_or_default()
        .into_iter()
        .map(|part| {
            let number = part
                .part_number
                .filter(|number| (1..=MAX_PARTS).contains(number));
            let etag = part.e_tag.map(ETag::into_value);
            number
                .zip(etag)
                .ok_or_else(|| s3_error!(InvalidPart, "Every part needs its number and ETag."))
        })
        .collect::<S3Result<_>>()?;
    let limit = service.limit(&input.bucket);
    let condition = Condition {
        if_match: input.if_match,
        if_none_match: input.if_none_match,
    };
    let object = multipart::complete(
        &bucket,
        &input.upload_id,
        &input.key,
        &chosen,
        service.store.min_part_size,
        limit,
        condition,
    )
    .await
    .map_err(fail)?;
    Ok(S3Response::new(CompleteMultipartUploadOutput {
        bucket: Some(input.bucket),
        key: Some(input.key),
        e_tag: Some(ETag::Strong(object.etag)),
        ..Default::default()
    }))
}

pub async fn abort(
    service: &Service,
    input: AbortMultipartUploadInput,
) -> S3Result<S3Response<AbortMultipartUploadOutput>> {
    let bucket = service.bucket(&input.bucket)?;
    multipart::abort(&bucket, &input.upload_id, &input.key)
        .await
        .map_err(fail)?;
    Ok(S3Response::new(AbortMultipartUploadOutput::default()))
}

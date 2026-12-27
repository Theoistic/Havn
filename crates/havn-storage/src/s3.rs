//! The S3 operations Havn answers, on top of [`Store`].
//!
//! `s3s` parses each request, checks its signature and asks [`Rules`]
//! whether it is allowed before it reaches these; what is left here is
//! what the operation does. Operations not listed are answered by `s3s`
//! with `NotImplemented`.
//!
//! [`Rules`]: crate::access::Rules

mod listing;
mod objects;
mod said;
mod uploads;

use std::sync::Arc;

use s3s::dto::*;
use s3s::{S3, S3Error, S3Request, S3Response, S3Result, s3_error};

use crate::access::Gate;
use crate::names::{MAX_KEY_BYTES, key_problem};
use crate::store::{Bucket, Error, Store};

/// The store as an S3 service.
pub struct Service {
    pub store: Arc<Store>,
    pub gate: Arc<Gate>,
}

impl Service {
    /// Bucket `name`, if the engine granted it and it is on disk.
    fn bucket(&self, name: &str) -> S3Result<Arc<Bucket>> {
        if self.gate.access().bucket(name).is_none() {
            return Err(s3_error!(NoSuchBucket));
        }
        self.store.bucket(name).map_err(fail)
    }

    /// The size limit of bucket `name`, in bytes.
    fn limit(&self, name: &str) -> Option<u64> {
        self.gate
            .access()
            .bucket(name)
            .and_then(|bucket| bucket.limit)
    }

    /// Whether anyone may read what is in bucket `name`.
    fn is_public(&self, name: &str) -> bool {
        self.gate
            .access()
            .bucket(name)
            .is_some_and(|bucket| bucket.public)
    }
}

/// Refuses a key S3 would not take.
fn check_key(key: &str) -> S3Result<()> {
    match key_problem(key) {
        Some(problem) if key.len() > MAX_KEY_BYTES => Err(s3_error!(KeyTooLongError, "{problem}")),
        Some(problem) => Err(s3_error!(InvalidArgument, "{problem}")),
        None => Ok(()),
    }
}

/// The S3 error for what went wrong in the store.
fn fail(error: Error) -> S3Error {
    match error {
        Error::NoSuchBucket => s3_error!(NoSuchBucket),
        Error::LeftOut => s3_error!(
            InternalError,
            "Havn could not read this bucket when it started, so it is left out. Its files were not touched. Havn's log says why and what to do."
        ),
        Error::NoSuchKey => s3_error!(NoSuchKey),
        Error::NoSuchUpload => s3_error!(NoSuchUpload),
        Error::NotEmpty => s3_error!(BucketNotEmpty),
        Error::PreconditionFailed => s3_error!(PreconditionFailed),
        Error::Full(limit) => s3_error!(
            EntityTooLarge,
            "The bucket is full: it may hold {limit} bytes. Delete something or raise its limit in Havn."
        ),
        Error::BadRequest(message) => s3_error!(InvalidArgument, "{message}"),
        Error::PartTooSmall(least) => {
            s3_error!(
                EntityTooSmall,
                "Every part but the last must hold at least {least} bytes."
            )
        }
        Error::Body(message) => s3_error!(IncompleteBody, "{message}"),
        Error::TooLarge => s3_error!(EntityTooLarge),
        Error::Io(error) => {
            tracing::error!(%error, "the object store could not read or write a file");
            s3_error!(InternalError)
        }
    }
}

/// Runs plain file work off the async threads.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, Error> + Send + 'static,
) -> S3Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| s3_error!(InternalError))?
        .map_err(fail)
}

#[async_trait::async_trait]
impl S3 for Service {
    async fn list_buckets(
        &self,
        req: S3Request<ListBucketsInput>,
    ) -> S3Result<S3Response<ListBucketsOutput>> {
        listing::buckets(self, &req)
    }

    async fn head_bucket(
        &self,
        req: S3Request<HeadBucketInput>,
    ) -> S3Result<S3Response<HeadBucketOutput>> {
        self.bucket(&req.input.bucket)?;
        Ok(S3Response::new(HeadBucketOutput::default()))
    }

    async fn get_bucket_location(
        &self,
        req: S3Request<GetBucketLocationInput>,
    ) -> S3Result<S3Response<GetBucketLocationOutput>> {
        self.bucket(&req.input.bucket)?;
        // No constraint is how S3 names us-east-1.
        Ok(S3Response::new(GetBucketLocationOutput::default()))
    }

    async fn list_objects(
        &self,
        req: S3Request<ListObjectsInput>,
    ) -> S3Result<S3Response<ListObjectsOutput>> {
        listing::objects_v1(self, req.input)
    }

    async fn list_objects_v2(
        &self,
        req: S3Request<ListObjectsV2Input>,
    ) -> S3Result<S3Response<ListObjectsV2Output>> {
        listing::objects_v2(self, req.input)
    }

    async fn put_object(
        &self,
        req: S3Request<PutObjectInput>,
    ) -> S3Result<S3Response<PutObjectOutput>> {
        objects::put(self, req).await
    }

    async fn get_object(
        &self,
        req: S3Request<GetObjectInput>,
    ) -> S3Result<S3Response<GetObjectOutput>> {
        objects::get(self, req.input).await
    }

    async fn head_object(
        &self,
        req: S3Request<HeadObjectInput>,
    ) -> S3Result<S3Response<HeadObjectOutput>> {
        objects::head(self, req.input)
    }

    async fn delete_object(
        &self,
        req: S3Request<DeleteObjectInput>,
    ) -> S3Result<S3Response<DeleteObjectOutput>> {
        objects::delete(self, req.input).await
    }

    async fn delete_objects(
        &self,
        req: S3Request<DeleteObjectsInput>,
    ) -> S3Result<S3Response<DeleteObjectsOutput>> {
        objects::delete_many(self, req.input).await
    }

    async fn copy_object(
        &self,
        req: S3Request<CopyObjectInput>,
    ) -> S3Result<S3Response<CopyObjectOutput>> {
        objects::copy(self, req).await
    }

    async fn create_multipart_upload(
        &self,
        req: S3Request<CreateMultipartUploadInput>,
    ) -> S3Result<S3Response<CreateMultipartUploadOutput>> {
        uploads::create(self, req).await
    }

    async fn upload_part(
        &self,
        req: S3Request<UploadPartInput>,
    ) -> S3Result<S3Response<UploadPartOutput>> {
        uploads::part(self, req.input).await
    }

    async fn list_parts(
        &self,
        req: S3Request<ListPartsInput>,
    ) -> S3Result<S3Response<ListPartsOutput>> {
        uploads::list(self, req.input).await
    }

    async fn list_multipart_uploads(
        &self,
        req: S3Request<ListMultipartUploadsInput>,
    ) -> S3Result<S3Response<ListMultipartUploadsOutput>> {
        uploads::under_way(self, req.input).await
    }

    async fn complete_multipart_upload(
        &self,
        req: S3Request<CompleteMultipartUploadInput>,
    ) -> S3Result<S3Response<CompleteMultipartUploadOutput>> {
        uploads::complete(self, req.input).await
    }

    async fn abort_multipart_upload(
        &self,
        req: S3Request<AbortMultipartUploadInput>,
    ) -> S3Result<S3Response<AbortMultipartUploadOutput>> {
        uploads::abort(self, req.input).await
    }
}

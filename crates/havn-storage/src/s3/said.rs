//! What a request that makes an object says beside its bytes: the headers
//! that are kept and given back with the object, and those that ask for
//! something Havn does not do. A 200 would be taken for a yes, so such a
//! request is refused, unless Havn's way comes to the same.

use std::borrow::Cow;
use std::collections::BTreeMap;

use havn_types::storage::Headers;
use hyper::Uri;
use s3s::{S3Result, s3_error};

/// The most that is kept of an upload's headers, in bytes. S3 takes no more
/// than that in all the headers of an upload.
const MOST_KEPT: usize = 8 * 1024;

/// What an upload said. [`said!`] reads it from a request.
pub struct Said {
    /// What it asks for: the header's name, and its value if it was sent.
    pub asks: Vec<(&'static str, Option<Cow<'static, str>>)>,
    pub kept: Kept,
}

/// What is kept with the object.
pub struct Kept {
    pub content_type: Option<String>,
    pub headers: Headers,
    pub metadata: BTreeMap<String, String>,
}

/// Takes [`Said`] out of the input of a request. The three operations that
/// make an object have the same fields, and no type in common.
macro_rules! said {
    ($input:expr) => {{
        let input = &mut $input;
        $crate::s3::said::Said {
            asks: said!(@asks input:
                acl "x-amz-acl",
                grant_full_control "x-amz-grant-full-control",
                grant_read "x-amz-grant-read",
                grant_read_acp "x-amz-grant-read-acp",
                grant_write_acp "x-amz-grant-write-acp",
                storage_class "x-amz-storage-class",
                server_side_encryption "x-amz-server-side-encryption",
                sse_customer_algorithm "x-amz-server-side-encryption-customer-algorithm",
                sse_customer_key "x-amz-server-side-encryption-customer-key",
                tagging "x-amz-tagging",
                object_lock_mode "x-amz-object-lock-mode",
                object_lock_legal_hold_status "x-amz-object-lock-legal-hold"
            ),
            kept: $crate::s3::said::Kept {
                content_type: input.content_type.take(),
                headers: ::havn_types::storage::Headers {
                    cache_control: input.cache_control.take(),
                    content_disposition: input.content_disposition.take(),
                    content_encoding: input.content_encoding.take(),
                    content_language: input.content_language.take(),
                    expires: input.expires.take(),
                },
                metadata: input.metadata.take().into_iter().flatten().collect(),
            },
        }
    }};
    (@asks $input:ident: $($field:ident $name:literal),*) => {
        vec![$(($name, $input.$field.take().map(Into::into))),*]
    };
}
pub(super) use said;

impl Said {
    /// Refuses what Havn does not do. A presigned address may ask for it in
    /// its query, at `uri`, where clients put what they signed. `public`:
    /// anyone may read what is in the bucket.
    pub fn check(&self, uri: &Uri, public: bool) -> S3Result<()> {
        for (name, sent) in &self.asks {
            let value = sent.as_deref().or_else(|| in_query(uri, name));
            let instead = match (*name, value.unwrap_or_default()) {
                (_, "")
                | ("x-amz-acl", "private" | "bucket-owner-read" | "bucket-owner-full-control")
                | ("x-amz-storage-class", "STANDARD")
                | ("x-amz-server-side-encryption", "AES256")
                | ("x-amz-object-lock-legal-hold", "OFF") => continue,
                ("x-amz-acl", "public-read") if public => continue,
                (name, _) if name.starts_with("x-amz-server-side-encryption") => {
                    "Havn does not encrypt objects with a key of yours: encrypt them before the upload."
                }
                (name, _) if name.starts_with("x-amz-object-lock") => {
                    "Havn cannot keep an object from being deleted."
                }
                ("x-amz-storage-class", _) => "Havn has one storage class, STANDARD.",
                ("x-amz-tagging", _) => "Havn keeps no tags of objects.",
                _ => {
                    "Objects have no access lists in Havn: to let anyone read them, make the whole bucket public there."
                }
            };
            return Err(s3_error!(
                NotImplemented,
                "{name} asks for what Havn does not do, so nothing was stored. {instead}"
            ));
        }
        Ok(())
    }
}

impl Kept {
    /// What is to be kept, unless it is more than Havn keeps.
    pub fn checked(mut self) -> S3Result<Self> {
        let headers = &mut self.headers;
        headers.content_encoding = headers.content_encoding.take().and_then(encoding_of_bytes);
        let values = [
            &self.content_type,
            &headers.cache_control,
            &headers.content_disposition,
            &headers.content_encoding,
            &headers.content_language,
            &headers.expires,
        ];
        let size: usize = values.into_iter().flatten().map(String::len).sum();
        let metadata = self.metadata.iter();
        let metadata: usize = metadata.map(|(name, value)| name.len() + value.len()).sum();
        if size + metadata > MOST_KEPT {
            return Err(s3_error!(
                MetadataTooLarge,
                "Havn keeps at most {MOST_KEPT} bytes of an object's headers and metadata."
            ));
        }
        Ok(self)
    }
}

/// The `Content-Encoding` of an object that was sent with `sent`.
/// `aws-chunked` in it is how the request was sent, and went with it.
fn encoding_of_bytes(sent: String) -> Option<String> {
    let of_bytes: Vec<&str> = sent
        .split(',')
        .map(str::trim)
        .filter(|one| !one.is_empty() && !one.eq_ignore_ascii_case("aws-chunked"))
        .collect();
    (!of_bytes.is_empty()).then(|| of_bytes.join(", "))
}

/// The value of `name` in the query of `uri`, as it is written there.
fn in_query<'a>(uri: &'a Uri, name: &str) -> Option<&'a str> {
    let mut pairs = uri
        .query()?
        .split('&')
        .filter_map(|pair| pair.split_once('='));
    let (_, value) = pairs.find(|(found, _)| found.eq_ignore_ascii_case(name))?;
    Some(value)
}

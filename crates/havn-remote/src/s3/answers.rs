//! What S3 storage answers, as far as Havn reads it.

use havn_engine::remote::from_utc_stamp;
use havn_types::Timestamp;
use serde::Deserialize;
use serde::de::DeserializeOwned;

/// One page of a list.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Page {
    pub contents: Vec<Object>,
    pub is_truncated: bool,
    /// Where the next page begins.
    pub next_continuation_token: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Object {
    pub key: String,
    pub size: u64,
    last_modified: Option<String>,
}

impl Object {
    /// Said as `2026-12-19T15:58:00.000Z`.
    pub fn modified(&self) -> Option<Timestamp> {
        let to_the_second = self.last_modified.as_ref()?.get(..19)?;
        from_utc_stamp(&format!("{}Z", to_the_second.replace(['-', ':'], "")))
    }
}

/// The answer to the start of an upload in parts.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Started {
    pub upload_id: String,
}

/// One page of the uploads in parts that were neither finished nor given up.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Unfinished {
    #[serde(rename = "Upload")]
    pub uploads: Vec<Upload>,
    pub is_truncated: bool,
    /// Where the next page begins, together.
    pub next_key_marker: String,
    pub next_upload_id_marker: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Upload {
    pub key: String,
    pub upload_id: String,
}

/// A "no".
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Refused {
    pub code: String,
    pub message: String,
    /// Where the bucket is, when that is what was wrong.
    pub region: Option<String>,
}

pub fn read<T: DeserializeOwned>(body: &[u8]) -> Option<T> {
    quick_xml::de::from_reader(body).ok()
}

impl Refused {
    /// The error in `body`, if it is one. Asked to put the parts of an
    /// upload together, S3 can answer 200 and then say that it failed.
    pub fn in_body(body: &[u8]) -> Option<Self> {
        let text = String::from_utf8_lossy(body);
        text.contains("<Error>").then(|| read(body)).flatten()
    }

    /// Why storage said no with `status`, in words for a person. `None`
    /// when it did not say anything Havn knows.
    pub fn words(&self, bucket: &str) -> Option<String> {
        Some(match self.code.as_str() {
            "NoSuchBucket" => format!("there is no bucket called {bucket} there"),
            "InvalidAccessKeyId" => "it does not know the access key".to_owned(),
            "SignatureDoesNotMatch" => {
                "it refused the signature: the secret does not belong to the access key".to_owned()
            }
            "AccessDenied" => format!("the access key may not do this in the bucket {bucket}"),
            "RequestTimeTooSkewed" => {
                "it refused the signature: this server's clock is wrong by more than 15 minutes"
                    .to_owned()
            }
            "AuthorizationHeaderMalformed"
            | "PermanentRedirect"
            | "IllegalLocationConstraintException" => match &self.region {
                Some(region) => format!("the bucket {bucket} is in the region {region}: set that"),
                None => format!("the bucket {bucket} is in another region or at another address"),
            },
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_of_a_list_is_read() {
        let page: Page = read(
            br#"<?xml version="1.0" encoding="UTF-8"?>
            <ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
              <Name>b</Name><Prefix>a/</Prefix><KeyCount>2</KeyCount><IsTruncated>true</IsTruncated>
              <Contents><Key>a/1</Key><LastModified>2026-12-19T15:58:00.000Z</LastModified><ETag>&quot;x&quot;</ETag><Size>12</Size><StorageClass>STANDARD</StorageClass></Contents>
              <Contents><Key>a/&amp;2</Key><Size>0</Size></Contents>
              <NextContinuationToken>more</NextContinuationToken>
            </ListBucketResult>"#,
        )
        .unwrap();
        assert!(page.is_truncated);
        assert_eq!(page.next_continuation_token.as_deref(), Some("more"));
        let found: Vec<_> = page.contents.iter().map(|o| (&*o.key, o.size)).collect();
        assert_eq!(found, [("a/1", 12), ("a/&2", 0)]);
        let moments: Vec<_> = page.contents.iter().map(Object::modified).collect();
        let at = Timestamp::from_millis(1_797_695_880_000);
        assert_eq!(moments, [Some(at), None]);
        assert!(
            read::<Page>(b"<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>")
                .unwrap()
                .contents
                .is_empty()
        );
    }

    #[test]
    fn a_refusal_is_said_in_words() {
        let refused = Refused::in_body(
            b"<?xml version=\"1.0\"?><Error><Code>AuthorizationHeaderMalformed</Code><Message>expecting 'eu-north-1'</Message><Region>eu-north-1</Region></Error>",
        )
        .unwrap();
        assert_eq!(
            refused.words("b").as_deref(),
            Some("the bucket b is in the region eu-north-1: set that")
        );
        assert!(Refused::in_body(b"<html>busy</html>").is_none());
        assert!(Refused::in_body(b"<CompleteMultipartUploadResult/>").is_none());
        assert_eq!(Refused::default().words("b"), None);
    }
}

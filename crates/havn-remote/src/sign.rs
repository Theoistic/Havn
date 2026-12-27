//! AWS Signature Version 4, in the request's headers: what proves to S3
//! storage, or to a service of Amazon's, that a request comes from who holds
//! the secret key, without sending it.

use hmac::{Hmac, KeyInit as _, Mac as _};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use sha2::{Digest as _, Sha256};

/// Everything but letters, digits, `-`, `.`, `_` and `~`.
const ALL_BUT_PLAIN: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// `text` as it stands in an address and in what is signed.
pub fn encoded(text: &str) -> String {
    utf8_percent_encode(text, ALL_BUT_PLAIN).to_string()
}

/// A path the same way, its slashes kept.
pub fn encoded_path(path: &str) -> String {
    let parts: Vec<String> = path.split('/').map(encoded).collect();
    parts.join("/")
}

/// A query as it is both sent and signed: in order, and encoded.
pub fn encoded_query(query: &[(&str, &str)]) -> String {
    let mut parts: Vec<String> = query
        .iter()
        .map(|(name, value)| format!("{}={}", encoded(name), encoded(value)))
        .collect();
    parts.sort();
    parts.join("&")
}

pub fn hash(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Who signs, and for where.
pub struct Signer<'a> {
    pub access_key: &'a str,
    pub secret_key: &'a str,
    pub region: &'a str,
    /// `s3`, or what else is asked.
    pub service: &'a str,
}

/// A request as far as it is signed.
pub struct Request<'a> {
    pub method: &'a str,
    pub host: &'a str,
    /// Encoded already.
    pub path: &'a str,
    /// Encoded already.
    pub query: &'a str,
    /// The [`hash`] of the body.
    pub body: &'a str,
    /// `20261219T155800Z`
    pub at: &'a str,
}

impl Signer<'_> {
    /// The value of the `Authorization` header. The request must go out
    /// with `x-amz-date` and `x-amz-content-sha256` as they are in it.
    pub fn authorization(&self, request: &Request<'_>) -> String {
        const SIGNED: &str = "host;x-amz-content-sha256;x-amz-date";
        let Request {
            method,
            host,
            path,
            query,
            body,
            at,
        } = request;
        let canonical = format!(
            "{method}\n{path}\n{query}\nhost:{host}\nx-amz-content-sha256:{body}\nx-amz-date:{at}\n\n{SIGNED}\n{body}"
        );
        let day = &at[..8];
        let scope = format!("{day}/{}/{}/aws4_request", self.region, self.service);
        let to_sign = format!(
            "AWS4-HMAC-SHA256\n{at}\n{scope}\n{}",
            hash(canonical.as_bytes())
        );
        let first = format!("AWS4{}", self.secret_key).into_bytes();
        let key = [day, self.region, self.service, "aws4_request"]
            .iter()
            .fold(first, |key, part| mac(&key, part));
        format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={SIGNED}, Signature={}",
            self.access_key,
            hex(&mac(&key, &to_sign))
        )
    }
}

fn mac(key: &[u8], message: &str) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC takes a key of any length");
    mac.update(message.as_bytes());
    mac.finalize().into_bytes().to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The example "GET Bucket (List Objects)" of Amazon's own description
    /// of the signature.
    #[test]
    fn a_request_is_signed_as_in_the_example_of_the_specification() {
        let signer = Signer {
            access_key: "AKIAIOSFODNN7EXAMPLE",
            secret_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            region: "us-east-1",
            service: "s3",
        };
        let authorization = signer.authorization(&Request {
            method: "GET",
            host: "examplebucket.s3.amazonaws.com",
            path: "/",
            query: &encoded_query(&[("prefix", "J"), ("max-keys", "2")]),
            body: &hash(b""),
            at: "20130524T000000Z",
        });
        assert!(
            authorization.ends_with(
                "Signature=34b48302e7b5fa45bde8084f4b7868a86f0a534bc59db6670ed5711ef69dc6f7"
            ),
            "{authorization}"
        );
    }

    #[test]
    fn names_are_encoded_but_for_their_slashes() {
        assert_eq!(encoded_path("a b/c+d/é"), "a%20b/c%2Bd/%C3%A9");
        assert_eq!(
            encoded_query(&[("prefix", "a/b"), ("delimiter", "/")]),
            "delimiter=%2F&prefix=a%2Fb"
        );
    }
}

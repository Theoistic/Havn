//! Which names Havn accepts, and where on disk each thing lives.
//!
//! Nothing a client sends becomes part of a path as it was sent. A bucket
//! name is checked against S3's rules (less the dots) before it is used,
//! and then only behind a prefix, so even a name Windows reserves (`con`,
//! `nul`) is an ordinary folder. An object key is never a path at all: its
//! files are named by the SHA-256 of the key, so `../../x`, an absolute
//! path, a NUL or a key of a thousand bytes all land in the same two
//! levels below the bucket's folder.

use s3s::crypto::{Checksum as _, Sha256};

/// The longest key S3 accepts, in bytes.
pub const MAX_KEY_BYTES: usize = 1024;

/// Whether `name` may be a bucket's name: 3 to 63 lower-case letters,
/// digits and dashes, not starting or ending with a dash.
pub fn bucket_name_is_valid(name: &str) -> bool {
    (3..=63).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && !name.starts_with('-')
        && !name.ends_with('-')
}

/// Why `key` cannot be an object's key, if it cannot.
pub fn key_problem(key: &str) -> Option<&'static str> {
    if key.is_empty() {
        Some("An object needs a key.")
    } else if key.len() > MAX_KEY_BYTES {
        Some("A key is at most 1024 bytes.")
    } else if key.contains('\0') {
        Some("A key cannot hold a NUL character.")
    } else {
        None
    }
}

/// The name of the folder of bucket `name`, which must be valid.
pub fn bucket_folder(name: &str) -> String {
    format!("bucket-{name}")
}

/// What the files of `key` are named after: the SHA-256 of the key, in
/// hex. The first two digits name the folder they are in, so that no
/// folder grows past a few thousand entries per million objects.
pub fn key_hash(key: &str) -> String {
    hex(Sha256::checksum(key.as_bytes()).as_ref())
}

/// Whether `id` is the id of a multipart upload as Havn makes them: 32
/// lower-case hexadecimal digits.
pub fn upload_id_is_valid(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bucket_names_follow_s3_less_the_dots() {
        for good in [
            "abc",
            "invoice-pdfs",
            "a1-b2",
            &"x".repeat(63),
            "con",
            "nul",
        ] {
            assert!(bucket_name_is_valid(good), "{good}");
        }
        for bad in [
            "ab",
            "Abc",
            "a.b",
            "-ab",
            "ab-",
            "a b",
            "../x",
            "a/b",
            "",
            &"x".repeat(64),
        ] {
            assert!(!bucket_name_is_valid(bad), "{bad}");
        }
        assert_eq!(bucket_folder("con"), "bucket-con");
    }

    #[test]
    fn keys_that_look_like_paths_are_only_hashed() {
        for key in [
            "../../x",
            "/etc/passwd",
            "C:\\Windows",
            "a/./b",
            "ü/日本.txt",
        ] {
            assert_eq!(key_problem(key), None);
            let hash = key_hash(key);
            assert_eq!(hash.len(), 64);
            assert!(hash.bytes().all(|byte| byte.is_ascii_hexdigit()));
        }
        assert_ne!(key_hash("a"), key_hash("a/"));
        assert!(key_problem("").is_some());
        assert!(key_problem("a\0b").is_some());
        assert!(key_problem(&"k".repeat(1025)).is_some());
        assert_eq!(key_problem(&"k".repeat(1024)), None);
    }

    #[test]
    fn only_upload_ids_havn_makes_are_taken() {
        assert!(upload_id_is_valid(&"a1".repeat(16)));
        for bad in [
            "",
            "../x",
            &"A1".repeat(16),
            &"a".repeat(31),
            &"g".repeat(32),
        ] {
            assert!(!upload_id_is_valid(bad), "{bad}");
        }
    }
}

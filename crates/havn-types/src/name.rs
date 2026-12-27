//! Validated, user-chosen names.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Longest accepted name. An app name and a process name joined by a hyphen
/// must still fit in a 63-character DNS label.
const MAX_LEN: usize = 30;

/// Returned when a string is not a valid name.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("invalid name `{value}`: {reason}")]
pub struct InvalidName {
    value: String,
    reason: &'static str,
}

fn validate(value: &str) -> Result<(), InvalidName> {
    let reason = if value.is_empty() {
        "must not be empty"
    } else if value.len() > MAX_LEN {
        "must be at most 30 characters"
    } else if !value.starts_with(|c: char| c.is_ascii_lowercase()) {
        "must start with a lowercase letter"
    } else if value.ends_with('-') {
        "must not end with a hyphen"
    } else if !value
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    {
        "may only contain lowercase letters, digits and hyphens"
    } else {
        return Ok(());
    };
    Err(InvalidName {
        value: value.to_owned(),
        reason,
    })
}

macro_rules! slug_name {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);

        impl $name {
            /// Accepts lowercase letters, digits and hyphens; must start with a letter.
            pub fn parse(value: &str) -> Result<Self, InvalidName> {
                validate(value)?;
                Ok(Self(value.to_owned()))
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl TryFrom<String> for $name {
            type Error = InvalidName;

            fn try_from(value: String) -> Result<Self, Self::Error> {
                validate(&value)?;
                Ok(Self(value))
            }
        }

        impl From<$name> for String {
            fn from(name: $name) -> String {
                name.0
            }
        }
    };
}

slug_name! {
    /// The name of an app, unique within a Havn installation.
    AppName
}

slug_name! {
    /// The name of a process inside an app, such as `web` or `worker`.
    ProcessName
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_dns_friendly_names() {
        for name in ["web", "booking-api", "app2"] {
            assert!(AppName::parse(name).is_ok(), "{name} should be valid");
        }
    }

    #[test]
    fn rejects_names_that_would_break_dns_or_labels() {
        for name in ["", "Web", "2app", "app-", "my_app", "a b", &"a".repeat(31)] {
            assert!(AppName::parse(name).is_err(), "{name:?} should be invalid");
        }
    }

    #[test]
    fn deserialising_validates() {
        assert!(serde_json::from_str::<AppName>("\"ok-name\"").is_ok());
        assert!(serde_json::from_str::<AppName>("\"Not OK\"").is_err());
    }
}

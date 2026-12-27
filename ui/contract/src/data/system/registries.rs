//! The image registries Havn pulls from.

use havn_types::Timestamp;
use serde::{Deserialize, Serialize};

use super::Data;
use crate::data::apps::App;
use crate::data::{Outcome, Receipt, Refusal, Why};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Registry {
    /// `ghcr.io/acme`: host, optional port, optional path. No scheme.
    pub address: String,
    /// Empty when images are pulled without an account.
    pub user: String,
    /// Havn's own registry, where built images go. Cannot be removed.
    pub built_in: bool,
    pub unreachable_since: Option<Timestamp>,
    /// What went wrong the last time Havn tried it, while it is unreachable:
    /// `it did not answer`, `it refused the user and token`.
    #[serde(default)]
    pub trouble: Option<String>,
    /// When the token ends, as the person said when adding or rotating it.
    /// Havn never guesses one.
    pub token_expires: Option<Timestamp>,
    /// Pulls used and allowed in the current window, without an account.
    pub pull_limit: Option<(u32, u32)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RegistryState {
    Good,
    /// No account: pulls are limited.
    Anonymous,
    /// The token ends in this many days.
    ExpiresSoon(u64),
    Expired,
    Unreachable,
}

impl Registry {
    /// A token with this many days left is worth a warning.
    pub const WARN_DAYS: u64 = 14;

    pub fn state(&self, now: Timestamp) -> RegistryState {
        if self.unreachable_since.is_some() {
            return RegistryState::Unreachable;
        }
        match self.token_expires {
            Some(expires) if expires <= now => RegistryState::Expired,
            Some(expires) => match expires.duration_since(now).as_secs() / 86_400 {
                days if days <= Self::WARN_DAYS => RegistryState::ExpiresSoon(days),
                _ => RegistryState::Good,
            },
            None if self.user.is_empty() && !self.built_in => RegistryState::Anonymous,
            None => RegistryState::Good,
        }
    }

    /// Whether `image` comes from this registry.
    pub fn holds(&self, image: &str) -> bool {
        full_name(image)
            .strip_prefix(&self.address)
            .is_some_and(|rest| rest.starts_with('/'))
    }

    /// The names of those of `apps` whose live release came from it.
    pub fn used_by<'a>(&self, apps: &'a [App]) -> Vec<&'a str> {
        apps.iter()
            .filter(|app| {
                app.live_release()
                    .is_some_and(|release| self.holds(&release.image))
            })
            .map(|app| app.name.as_str())
            .collect()
    }
}

/// The image's name with its registry spelt out, as registries are listed:
/// `nginx:1` is `docker.io/library/nginx:1`, `acme/shop` is
/// `docker.io/acme/shop`.
fn full_name(image: &str) -> String {
    match image.split_once('/') {
        Some((first, _)) if first.contains(['.', ':']) || first == "localhost" => image.to_owned(),
        Some(_) => format!("docker.io/{image}"),
        None => format!("docker.io/library/{image}"),
    }
}

/// Which field of the registry form a problem belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RegistryField {
    Address,
    User,
    Token,
}

/// What is wrong with a registry someone wants to add, if anything.
pub fn registry_problem(
    address: &str,
    user: &str,
    token: &str,
    existing: &[Registry],
) -> Option<(RegistryField, String)> {
    let problem = |text: &str| Some((RegistryField::Address, text.to_owned()));
    if address.is_empty() {
        return problem("Give the address, such as ghcr.io/acme.");
    }
    if address.contains("://") {
        return problem("Leave out https://. Give only the host and path, such as ghcr.io/acme.");
    }
    if address.len() > 200 {
        return problem("That is longer than any registry address: 200 characters at most.");
    }
    let host = address.split('/').next().unwrap_or_default();
    let name = host.split(':').next().unwrap_or_default();
    let port_ok = host
        .split_once(':')
        .is_none_or(|(_, port)| port.parse::<u16>().is_ok_and(|port| port > 0));
    let allowed = |c: char| {
        c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '-' | '_' | '/' | ':')
    };
    if !address.chars().all(allowed) {
        return problem(
            "Only lower-case letters, digits and . - _ / : can be part of a registry address.",
        );
    }
    if !port_ok
        || name.is_empty()
        || !(name.contains('.') || name == "localhost")
        || name.starts_with('.')
        || name.ends_with('.')
    {
        return problem(
            "That is not a host name. An address starts with one, such as ghcr.io or registry.example.com:5000.",
        );
    }
    if address.ends_with('/') || address.contains("//") {
        return problem("The path has an empty part. Write it as ghcr.io/acme.");
    }
    if existing.iter().any(|registry| registry.address == address) {
        return problem("That registry is already in the list. Use Rotate to give it a new token.");
    }
    match (user.is_empty(), token.is_empty()) {
        (false, true) => Some((
            RegistryField::Token,
            "A user needs a token. Leave both empty to pull without an account.".to_owned(),
        )),
        (true, false) => Some((
            RegistryField::User,
            "A token needs a user. Leave both empty to pull without an account.".to_owned(),
        )),
        _ => None,
    }
}

impl Data {
    pub fn registry(&self, address: &str) -> Option<&Registry> {
        self.registries
            .iter()
            .find(|registry| registry.address == address)
    }

    pub fn registry_mut(&mut self, address: &str) -> Option<&mut Registry> {
        self.registries
            .iter_mut()
            .find(|registry| registry.address == address)
    }

    /// Refuses to add a registry that is listed or cannot be one.
    pub fn check_new_registry(
        &self,
        address: &str,
        user: &str,
        token: &str,
    ) -> Result<(), Refusal> {
        if self.registry(address).is_some() {
            return Refusal::err(
                Why::Conflict,
                format!("{address} is already in the list. Use Rotate to give it a new token."),
            );
        }
        match registry_problem(address, user, token, &self.registries) {
            Some((_, problem)) => Refusal::err(Why::Invalid, problem),
            None => Ok(()),
        }
    }

    /// Refuses to replace the token of a registry that has none, or by an
    /// empty one.
    pub fn check_new_token(&self, address: &str, token: &str) -> Result<(), Refusal> {
        let Some(registry) = self.registry(address) else {
            return Refusal::err(
                Why::Missing,
                format!("{address} is no longer in the list. Someone may have removed it."),
            );
        };
        if registry.built_in {
            return Refusal::err(Why::Refused, "Havn's own registry has no token to replace.");
        }
        if registry.user.is_empty() {
            return Refusal::err(
                Why::Refused,
                format!("{address} is used without an account, so there is no token to replace."),
            );
        }
        if token.trim().is_empty() {
            return Refusal::err(Why::Invalid, "Give the new token.");
        }
        Ok(())
    }

    /// Takes a registry off the list, and says which of `apps` feel it.
    pub fn remove_registry(&mut self, address: &str, apps: &[App]) -> Outcome {
        let Some(registry) = self.registry(address) else {
            return Refusal::err(
                Why::Missing,
                format!("{address} is no longer in the list. Someone may have removed it already."),
            );
        };
        if registry.built_in {
            return Refusal::err(
                Why::Refused,
                "Havn's own registry holds every image Havn builds. It cannot be removed.",
            );
        }
        let apps = registry.used_by(apps);
        self.registries
            .retain(|registry| registry.address != address);
        Ok(Receipt::note(if apps.is_empty() {
            format!("Removed {address}. Containers that run were not touched.")
        } else {
            format!(
                "Removed {address}. {} keeps running, but cannot be started on another server, scaled up or rolled back until the registry is added again.",
                apps.join(", ")
            )
        }))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::clock;

    #[test]
    fn docker_hub_names_are_spelt_out() {
        assert_eq!(full_name("nginx:1.27"), "docker.io/library/nginx:1.27");
        assert_eq!(full_name("acme/shop:2"), "docker.io/acme/shop:2");
        assert_eq!(full_name("ghcr.io/acme/shop:2"), "ghcr.io/acme/shop:2");
        assert_eq!(full_name("localhost:5000/shop"), "localhost:5000/shop");
        assert_eq!(full_name("localhost/shop"), "localhost/shop");
    }

    #[test]
    fn registry_addresses_are_checked_part_by_part() {
        let existing = [Registry {
            address: "ghcr.io/acme".to_owned(),
            user: "acme-bot".to_owned(),
            built_in: false,
            unreachable_since: None,
            trouble: None,
            token_expires: None,
            pull_limit: None,
        }];
        let ok = |address: &str| registry_problem(address, "", "", &existing).is_none();
        assert!(ok("docker.io"));
        assert!(ok("registry.example.com:5000/acme/apps"));
        assert!(ok("localhost:5000"));
        for bad in [
            "",
            "https://ghcr.io",
            "GHCR.io",
            "ghcr",
            "ghcr.io/",
            "ghcr.io//acme",
            "a b.io",
            "ghcr.io:port",
            "ghcr.io:0",
            ".io",
            "ghcr.io/acme",
        ] {
            assert!(!ok(bad), "{bad} should be refused");
        }
        assert_eq!(
            registry_problem("quay.io", "bot", "", &existing).map(|p| p.0),
            Some(RegistryField::Token)
        );
        assert_eq!(
            registry_problem("quay.io", "", "secret", &existing).map(|p| p.0),
            Some(RegistryField::User)
        );
        assert!(registry_problem("quay.io", "bot", "secret", &existing).is_none());
        assert!(existing[0].holds("ghcr.io/acme/intranet:8"));
        assert!(
            !existing[0].holds("ghcr.io/acme-other/intranet:8"),
            "a longer name is another registry"
        );
        let docker_hub = Registry {
            address: "docker.io".to_owned(),
            ..existing[0].clone()
        };
        assert!(docker_hub.holds("nginx:1.27"), "its address goes unsaid");
    }

    #[test]
    fn a_token_warns_before_it_ends_and_says_when_it_has() {
        let now = clock::utc(2026, 12, 19, 15, 58, 0);
        let mut registry = Registry {
            address: "ghcr.io/acme".to_owned(),
            user: "acme-bot".to_owned(),
            built_in: false,
            unreachable_since: None,
            trouble: None,
            token_expires: Some(now.plus(Duration::from_secs(12 * 86_400))),
            pull_limit: None,
        };
        assert_eq!(registry.state(now), RegistryState::ExpiresSoon(12));
        registry.token_expires = Some(now.plus(Duration::from_secs(60 * 86_400)));
        assert_eq!(registry.state(now), RegistryState::Good);
        registry.token_expires = Some(now);
        assert_eq!(registry.state(now), RegistryState::Expired);
        registry.unreachable_since = Some(now);
        assert_eq!(
            registry.state(now),
            RegistryState::Unreachable,
            "not reaching it matters more than its token"
        );
        registry.unreachable_since = None;
        registry.token_expires = None;
        registry.user.clear();
        assert_eq!(registry.state(now), RegistryState::Anonymous);
    }
}

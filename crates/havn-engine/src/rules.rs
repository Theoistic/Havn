//! The rules every deploy must pass, checked when it is asked for, before
//! anything is pulled or started (the page under Rules switches them).
//!
//! - Images only from the listed registries: an image from anywhere else
//!   is refused. An image Havn builds from an app's repository comes from
//!   no registry and passes.
//! - No privileged containers: Havn never gives a container host
//!   privileges or the engine's socket, and has no way to be asked to (an
//!   app's volumes are named volumes, never paths on the host). The rule is
//!   kept by construction; the deploy log says it was checked.
//! - Production deploys need a second admin: every app counts as
//!   production, since there are no environments. The deploy waits after
//!   the build until someone else approves it; agents never can. Rollbacks,
//!   and restarts that take a new database address or key to an app, do not
//!   wait: they run a release that was let through before.
//! - Freeze windows: a deploy while one applies is refused with the time it
//!   ends, unless a person in the web UI chooses "Deploy anyway", which is
//!   written to the audit log. A release of settings alone has no such
//!   choice and waits for the end. Rollbacks and those restarts are never
//!   frozen.
//! - A secret in the image, critical image findings: these are not known
//!   when a deploy is asked for. The image is scanned in a step of its own
//!   (`scan.rs`), and only [`person_decides`] is asked here.

use havn_ui_contract::data::audit::Via;
use havn_ui_contract::data::system::{Registry, Rule};
use havn_ui_contract::data::{Refusal, Why};

use crate::world::World;

/// What a deploy that passed the rules carries with it.
#[derive(Debug, Default)]
pub struct Passed {
    /// It waits for a second admin before anything goes live.
    pub approval: bool,
    /// What was checked, for the deploy's log.
    pub lines: Vec<String>,
    /// It goes ahead during a freeze because the person chose to: what the
    /// audit log should say about that.
    pub overrode: Option<String>,
}

/// The listed registry `image` comes from: the one with the longest address
/// that holds it, so `ghcr.io/acme` wins over `ghcr.io`.
pub fn registry_of<'a>(registries: &'a [Registry], image: &str) -> Option<&'a Registry> {
    registries
        .iter()
        .filter(|registry| registry.holds(image))
        .max_by_key(|registry| registry.address.len())
}

/// What a deploy takes to an app, as far as the rules care.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Release {
    /// New code or a new image.
    New,
    /// The live image, with variables or limits someone changed.
    Settings,
    /// What was let through before: an earlier release, or the live one with
    /// a new database address or key.
    Again,
}

/// Checks a deploy of `image` against the rules that are on. `None` is an
/// image Havn is about to build.
pub fn check(
    world: &World,
    image: Option<&str>,
    release: Release,
    anyway: bool,
) -> Result<Passed, Refusal> {
    let system = &world.data.system;
    let mut passed = Passed::default();

    if system.rule_on(Rule::AllowedRegistries) {
        passed.lines.push(registry_checked(world, image)?);
    }
    if system.rule_on(Rule::NoPrivileged) {
        passed.lines.push(
            "Rule checked: the new containers get no host privileges and not the engine's socket."
                .to_owned(),
        );
    }
    if release != Release::Again {
        freeze(world, release, anyway, &mut passed)?;
        passed.approval = system.rule_on(Rule::SecondAdmin);
    }
    Ok(passed)
}

const ONLY_A_PERSON: &str = "Only a person in the web UI can deploy anyway.";

/// Refuses to deploy what a rule stopped unless whoever asks is a person in
/// the web UI.
pub fn person_decides(world: &World) -> Result<(), Refusal> {
    if world.actor.via == Via::WebUi {
        Ok(())
    } else {
        Err(Refusal::new(Why::Refused, ONLY_A_PERSON))
    }
}

/// What the deploy log says of the registry `image` comes from, or the
/// refusal of an image from a registry that is not listed.
fn registry_checked(world: &World, image: Option<&str>) -> Result<String, Refusal> {
    let system = &world.data.system;
    let Some(image) = image.filter(|image| !crate::builds::is_built(image)) else {
        return Ok("Rule checked: the image is built here, from the app's repository.".to_owned());
    };
    if let Some(registry) = registry_of(&system.registries, image) {
        return Ok(format!(
            "Rule checked: the image comes from {}, which is listed.",
            registry.address
        ));
    }
    let listed: Vec<&str> = system
        .registries
        .iter()
        .map(|registry| registry.address.as_str())
        .collect();
    Err(Refusal::new(
        Why::Refused,
        format!(
            "{image} is not from a registry listed under Rules, and \"{}\" is on. {}",
            Rule::AllowedRegistries.label(),
            if listed.is_empty() {
                "No registry is listed yet: add the image's registry there first.".to_owned()
            } else {
                format!(
                    "Add its registry there first, or deploy an image from {}.",
                    listed.join(", ")
                )
            }
        ),
    ))
}

fn freeze(
    world: &World,
    release: Release,
    anyway: bool,
    passed: &mut Passed,
) -> Result<(), Refusal> {
    let system = &world.data.system;
    let now = world.now();
    let Some(window) = system.frozen(now) else {
        return Ok(());
    };
    let clock = system.installation.clock();
    let until = system.frozen_until(now).map_or_else(
        || "further notice".to_owned(),
        |until| {
            format!(
                "{} {}",
                clock.stamp(until),
                system.installation.zone.label()
            )
        },
    );
    let frozen = format!("Deploys are frozen until {until}: {}.", window.name);
    let via = world.actor.via;
    if via == Via::Agent {
        return Err(Refusal::new(
            Why::Refused,
            format!("{frozen} Agents cannot deploy during a freeze."),
        ));
    }
    if !anyway {
        let choice = if release == Release::Settings {
            ""
        } else {
            " A person can deploy anyway from the web UI, which is written to the audit log."
        };
        return Err(Refusal::new(
            Why::Refused,
            format!("{frozen} Rolling back, scaling and restarting still work.{choice}"),
        ));
    }
    if via != Via::WebUi {
        return Err(Refusal::new(
            Why::Refused,
            format!("{frozen} {ONLY_A_PERSON}"),
        ));
    }
    passed.lines.push(format!(
        "{} deployed anyway during the freeze window {}.",
        world.actor.name, window.name
    ));
    passed.overrode = Some(format!(
        "{} chose to deploy anyway during the freeze window {}, which applies until {until}.",
        world.actor.name, window.name
    ));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_most_specific_registry_holds_an_image() {
        let registry = |address: &str| Registry {
            address: address.to_owned(),
            user: String::new(),
            built_in: false,
            unreachable_since: None,
            trouble: None,
            token_expires: None,
            pull_limit: None,
        };
        let listed = [
            registry("ghcr.io"),
            registry("ghcr.io/acme"),
            registry("docker.io"),
        ];
        let of = |image| registry_of(&listed, image).map(|r| r.address.as_str());
        assert_eq!(of("ghcr.io/acme/shop:1"), Some("ghcr.io/acme"));
        assert_eq!(of("ghcr.io/other/shop:1"), Some("ghcr.io"));
        assert_eq!(of("nginx"), Some("docker.io"));
        assert_eq!(of("quay.io/acme/shop"), None);
    }
}

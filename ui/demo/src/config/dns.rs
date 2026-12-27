//! The credential of a DNS provider, which proves wildcards: tried, and
//! accepted or rejected a moment later.

use havn_ui_core::data::config::DnsCredential;
use havn_ui_core::data::{Outcome, audit};

use super::known;
use crate::World;

/// Seconds the provider takes to say whether a credential is good.
const TRY_SECS: i64 = 2;

pub fn set(world: &mut World, owner: &str, provider: &str, token: &str) -> Outcome {
    known(world, owner)?;
    let now = world.now();
    let data = &mut *world.data;
    let (place, proxy) = (&data.system.installation, data.capabilities.proxy);
    data.config
        .check_new_dns(owner, provider, token, place, proxy)?;
    let receipt = data.config.dns_set(owner, provider, proxy, now);
    world.config.trying.insert(owner.to_owned(), now);
    Ok(receipt)
}

pub fn remove(world: &mut World, owner: &str) -> Outcome {
    known(world, owner)?;
    let now = world.now();
    let receipt = world.data.config.dns_removed(owner, now)?;
    world.config.trying.remove(owner);
    Ok(receipt)
}

/// Takes in what the providers said.
pub fn tick(world: &mut World) {
    let now = world.now();
    let answered: Vec<String> = world
        .config
        .trying
        .iter()
        .filter(|(_, since)| world.since(**since) >= TRY_SECS)
        .map(|(owner, _)| owner.clone())
        .collect();
    for owner in answered {
        world.config.trying.remove(&owner);
        let Some(provider) = world.data.config.dns_of(&owner).last().provider() else {
            continue;
        };
        let provider = provider.to_owned();
        let rejected = std::mem::take(&mut world.config.dns_rejects).then(|| {
            "it answered 403: the token is not valid, or it may not edit DNS records".to_owned()
        });
        let target = format!("{owner}: {provider}");
        let (dns, result) = match rejected {
            Some(reason) => (
                DnsCredential::Rejected {
                    provider,
                    reason: reason.clone(),
                },
                audit::Result::Failed(reason),
            ),
            None => (DnsCredential::accepted(provider), audit::Result::Succeeded),
        };
        world.data.config.dns_tried(&owner, dns, now);
        world.audit_as(
            "Havn",
            audit::Via::Havn,
            "try_dns_credential",
            &target,
            result,
            "",
        );
    }
}

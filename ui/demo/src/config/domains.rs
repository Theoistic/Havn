//! Domains and redirects.

use havn_ui_core::data::config::{Domain, DomainState, Redirect, clean_host, default_address};
use havn_ui_core::data::{Outcome, Receipt, Refusal, Why};

use super::entry;
use crate::World;

pub fn add(world: &mut World, app: &str, typed: &str) -> Outcome {
    world.app(app)?;
    let host = clean_host(typed);
    let suffix = &world.data.system.installation.suffix;
    world.data.config.check_new_domain(app, &host, suffix)?;
    let now = world.now();
    let config = entry(world, app);
    let state = if host.starts_with("*.") {
        config.dns.wildcard_state(now)
    } else {
        DomainState::CheckingDns { since: now }
    };
    config.domains.push(Domain::new(host, now, state));
    Ok(Receipt::silent())
}

pub fn remove(world: &mut World, app: &str, host: &str) -> Outcome {
    world.app(app)?;
    let config = entry(world, app);
    config.known_domain(host)?;
    config.domains.retain(|domain| domain.host != host);
    config
        .redirects
        .retain(|redirect| redirect.from != host && redirect.to != host);
    Ok(Receipt::note(format!(
        "{host} removed from {app}. Its visitors get an error from now on."
    )))
}

pub fn set_to_https(world: &mut World, app: &str, host: &str, on: bool) -> Outcome {
    world.app(app)?;
    let domain = world.data.config.known_domain_mut(app, host)?;
    if domain.to_https == on {
        return Ok(Receipt::note("Nothing changed."));
    }
    domain.to_https = on;
    Ok(Receipt::note(if on {
        format!(
            "Plain http visitors of {host} are sent on to https from now on, while it has a certificate."
        )
    } else {
        format!("{host} answers plain http as well as https from now on.")
    }))
}

pub fn add_redirect(world: &mut World, app: &str, from: &str, to: &str) -> Outcome {
    world.app(app)?;
    let fallback = default_address(app, &world.data.system.installation.suffix);
    let config = entry(world, app);
    config.check_redirect(from, to, &fallback)?;
    config.redirects.push(Redirect {
        from: from.to_owned(),
        to: to.to_owned(),
    });
    Ok(Receipt::note(format!(
        "Visitors of {from} are now sent to {to}."
    )))
}

pub fn remove_redirect(world: &mut World, app: &str, from: &str) -> Outcome {
    world.app(app)?;
    let config = entry(world, app);
    if config.redirect_from(from).is_none() {
        return Err(Refusal::new(
            Why::Missing,
            format!("{from} does not redirect anywhere (any more)."),
        ));
    }
    config.redirects.retain(|redirect| redirect.from != from);
    Ok(Receipt::note(format!(
        "{from} serves the app itself again."
    )))
}

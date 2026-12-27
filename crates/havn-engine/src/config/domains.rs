//! Domains and redirects: stored and checked here, served by the reverse
//! proxy, whose routing table is built from [`World::routes`]
//! (`routes.rs`). Where a name points and its certificate are
//! [`super::certs`]'s.

use std::collections::BTreeMap;

use havn_ui_contract::data::config::{
    Cert, Domain, DomainState, Redirect, clean_host, default_address, gets_https,
};
use havn_ui_contract::data::{Outcome, Receipt, Refusal, Why};

use super::{certs, entry};
use crate::world::World;

/// Where a request for a host name goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Route {
    /// The app that answers it.
    pub app: String,
    /// Set when its visitors are sent on to this host instead.
    pub redirect_to: Option<String>,
    /// Plain HTTP visitors are sent on to HTTPS, while it has a
    /// certificate.
    pub to_https: bool,
}

impl World {
    /// Every host name an app answers to, with where it goes: each app's
    /// default address and its domains. A wildcard domain is listed as it
    /// was added (`*.example.com`) and covers one label in its place; an
    /// exact name wins over a wildcard. For the reverse proxy.
    pub fn routes(&self) -> BTreeMap<String, Route> {
        let mut routes = BTreeMap::new();
        let suffix = &self.data.system.installation.suffix;
        for app in &self.data.apps {
            let config = self.data.config.of(&app.name);
            let address = config.and_then(|config| config.address.as_ref());
            routes.insert(
                default_address(&app.name, suffix),
                Route {
                    app: app.name.clone(),
                    redirect_to: None,
                    to_https: address.is_some_and(|address| address.to_https),
                },
            );
        }
        for config in &self.data.config.apps {
            if self.data.app(&config.app).is_none() {
                continue;
            }
            for domain in &config.domains {
                routes.insert(
                    domain.host.clone(),
                    Route {
                        app: config.app.clone(),
                        // A state file from before wildcards were
                        // refused as targets may still have one.
                        redirect_to: config
                            .redirect_from(&domain.host)
                            .map(|redirect| redirect.to.clone())
                            .filter(|to| !to.starts_with("*.")),
                        to_https: domain.to_https,
                    },
                );
            }
        }
        routes
    }
}

impl World {
    /// Where visitors reach `app`: a domain of its own that is known to
    /// point here if it has one, over https where there is a certificate.
    /// `None` while no proxy leads anyone there.
    pub fn address_of_app(&self, app: &str) -> Option<String> {
        if !self.setting.proxy {
            return None;
        }
        let config = self.data.config.of(app);
        let domains = config.map_or(&[][..], |config| &config.domains);
        let public = self.data.system.installation.address_is_public();
        let own = domains.iter().filter(|domain| {
            let points_here = match domain.state {
                DomainState::Serving => true,
                // Without a public address nobody looked where it points.
                DomainState::Issuing { .. } => public,
                _ => false,
            };
            points_here
                && !domain.is_wildcard()
                && config.is_some_and(|config| config.redirect_from(&domain.host).is_none())
        });
        let ports = self.setting.proxy_ports;
        Some(match own.max_by_key(|domain| domain.cert != Cert::None) {
            Some(domain) if domain.cert != Cert::None => {
                address("https", &domain.host, ports.https, 443)
            }
            Some(domain) => address("http", &domain.host, ports.http, 80),
            None => {
                let suffix = &self.data.system.installation.suffix;
                let host = default_address(app, suffix);
                let config = &self.data.config;
                match config.default_certificate(app, suffix, self.now()) {
                    Some(_) => address("https", &host, ports.https, 443),
                    None => address("http", &host, ports.http, 80),
                }
            }
        })
    }
}

impl World {
    /// Where visitors will reach `app`, which is only being made: what
    /// [`World::address_of_app`] says once its certificate is there.
    pub fn address_to_be(&self, app: &str) -> String {
        let place = &self.data.system.installation;
        let host = default_address(app, &place.suffix);
        let ports = self.setting.proxy_ports;
        if gets_https(place, self.setting.proxy) {
            address("https", &host, ports.https, 443)
        } else {
            address("http", &host, ports.http, 80)
        }
    }
}

/// An address to open `host` at, on `port`. A browser tries `usual` when it
/// names none.
fn address(scheme: &str, host: &str, port: u16, usual: u16) -> String {
    if port == usual {
        format!("{scheme}://{host}")
    } else {
        format!("{scheme}://{host}:{port}")
    }
}

pub fn add(world: &mut World, app: &str, typed: &str) -> Outcome {
    world.app(app)?;
    let host = clean_host(typed);
    let suffix = &world.data.system.installation.suffix;
    world.data.config.check_new_domain(app, &host, suffix)?;
    let now = world.now();
    let state = if host.starts_with("*.") {
        world.data.config.dns_of(app).wildcard_state(now)
    } else {
        certs::first_state(world)
    };
    let note = format!(
        "Added {host} to {app}. {}",
        certs::after_adding(world, app, &host)
    );
    let domain = Domain::new(host, now, state);
    entry(world, app).domains.push(domain);
    Ok(Receipt::note(note))
}

pub fn remove(world: &mut World, app: &str, host: &str) -> Outcome {
    world.app(app)?;
    let config = entry(world, app);
    config.known_domain(host)?;
    config.domains.retain(|domain| domain.host != host);
    config
        .redirects
        .retain(|redirect| redirect.from != host && redirect.to != host);
    certs::forget(world, host);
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

#[cfg(test)]
mod tests {
    use havn_types::Timestamp;
    use havn_ui_contract::data::apps::App;

    use super::*;

    fn app(name: &str) -> App {
        App {
            name: name.to_owned(),
            created: Timestamp::from_millis(0),
            processes: Vec::new(),
            releases: Vec::new(),
            live: None,
            stopped: false,
            maintenance: false,
            preview_of: None,
            windows: false,
        }
    }

    #[test]
    fn the_proxy_is_told_every_name_and_where_it_goes() {
        let mut world = World::new(Timestamp::from_millis(0));
        world.data.system.installation.suffix = "apps.example.com".to_owned();
        world.data.apps = vec![app("shop"), app("blog")];
        add(&mut world, "shop", "Shop.Example.com").unwrap();
        add(&mut world, "shop", "www.shop.example.com").unwrap();
        add(&mut world, "blog", "*.blog.example.com").unwrap();
        add_redirect(
            &mut world,
            "shop",
            "www.shop.example.com",
            "shop.example.com",
        )
        .unwrap();
        let routes = world.routes();
        let to = |host: &str| routes.get(host).cloned();
        let serve = |app: &str, to_https: bool| {
            Some(Route {
                app: app.to_owned(),
                redirect_to: None,
                to_https,
            })
        };
        assert_eq!(to("shop.apps.example.com"), serve("shop", false));
        assert_eq!(to("shop.example.com"), serve("shop", true));
        assert_eq!(to("*.blog.example.com"), serve("blog", true));
        assert_eq!(
            to("www.shop.example.com"),
            Some(Route {
                app: "shop".to_owned(),
                redirect_to: Some("shop.example.com".to_owned()),
                to_https: true,
            })
        );
        assert_eq!(routes.len(), 5);

        world.data.apps.retain(|known| known.name != "shop");
        assert!(world.routes().values().all(|route| route.app == "blog"));
    }

    #[test]
    fn a_wildcard_is_no_address_to_redirect_to() {
        let mut world = World::new(Timestamp::from_millis(0));
        world.data.apps = vec![app("shop")];
        add(&mut world, "shop", "shop.example.com").unwrap();
        add(&mut world, "shop", "*.example.com").unwrap();
        let refusal =
            add_redirect(&mut world, "shop", "shop.example.com", "*.example.com").unwrap_err();
        assert_eq!(
            (refusal.why, refusal.message.as_str()),
            (
                Why::Invalid,
                "*.example.com is a wildcard, not one address visitors can be sent to."
            )
        );

        // One kept from before that was refused: the name serves the app.
        entry(&mut world, "shop").redirects.push(Redirect {
            from: "shop.example.com".to_owned(),
            to: "*.example.com".to_owned(),
        });
        assert_eq!(world.routes()["shop.example.com"].redirect_to, None);
    }
}

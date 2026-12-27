//! The addresses Havn gives out: every app's default one, for the app's
//! page, and Havn's own with the wildcard over the default ones, for the
//! page about Havn.

use super::{
    Asking, State, certificate, credential, getting_new, new_certificate_button, renewed_until,
    routing_status, standing,
};
use crate::data::apps::App;
use crate::data::config::{
    AppConfig, DomainState, HAVN, default_address, default_wildcard, no_default_certificate,
};
use crate::kit::{Card, Cell, Chip, Dialog, Empty, Notice, Row, Table, Text, Tone, text};
use crate::ui::View;

/// The row of `app`'s default address, and what to say when something is
/// not right with it.
pub(super) fn default_row(app: &App, config: &AppConfig, v: &View) -> (Row, Option<Notice>) {
    let installation = &v.data.system.installation;
    let host = default_address(&app.name, &installation.suffix);
    let always = || Cell::from(Text::new().muted("always there"));
    let row = |chip: Chip, certificate: Cell, last: Cell| {
        Row::new("default")
            .cell(Text::new().mono(host.clone()))
            .cell(chip)
            .cell(certificate)
            .cell(last)
    };
    let taken_by = v.data.config.owner_of(&host);
    if let Some(owner) = taken_by.filter(|owner| *owner != app.name) {
        let chip = Chip::new(Tone::Warn, format!("Belongs to {owner}"));
        let why = if owner == HAVN {
            "Havn itself answers at this address".to_owned()
        } else {
            format!("{owner} has it among its domains, and answers there")
        };
        return (row(chip, Text::new().muted(why).into(), always()), None);
    }
    let served = v
        .data
        .config
        .default_certificate(&app.name, &installation.suffix, v.now());
    // Its own certificate, wanted or in hand, unless the wildcard's is
    // what visitors get.
    let own = config
        .address
        .as_ref()
        .filter(|address| address.state != DomainState::Covered)
        .filter(|address| served.is_none_or(|served| served.host == address.host))
        .filter(|_| no_default_certificate(installation, v.data.capabilities.proxy).is_none());
    let (chip, notice) = match own {
        Some(address) => standing(address, &app.name, config, v),
        None => (routing_status(app, v), None),
    };
    let lines = match (served, own) {
        (Some(wildcard), _) if wildcard.is_wildcard() => {
            let mut lines = vec![Text::new().and("Covered by ").mono(wildcard.host.clone())];
            lines.extend(
                wildcard
                    .cert
                    .expires()
                    .map(|expires| Text::new().muted(renewed_until(expires, v))),
            );
            Cell::Lines(lines)
        }
        (Some(address), _) => certificate(address, v),
        (None, _) => {
            let why = why_plain(config, &host, v);
            let lines = std::iter::once("none: plain http".to_owned()).chain(why);
            Cell::Lines(lines.map(|line| Text::new().muted(line)).collect())
        }
    };
    let last = own
        .and_then(|address| new_certificate_button(address, &app.name, v))
        .map_or_else(always, Cell::from);
    (row(chip, lines, last), notice)
}

/// Why `host`, the default address of the app that `config` is of, is
/// served over plain http, where its own state does not say it already.
fn why_plain(config: &AppConfig, host: &str, v: &View) -> Vec<String> {
    let all = &v.data.config;
    let installation = &v.data.system.installation;
    if config.domain(host).is_some() {
        return vec!["it is one of this app's domains too: see its row".to_owned()];
    }
    if let Some(why) = no_default_certificate(installation, v.data.capabilities.proxy) {
        return vec![why];
    }
    if config.address.is_some() {
        return Vec::new();
    }
    let mut lines = Vec::new();
    if let Some(wildcard) = all.default_wildcard(&installation.suffix) {
        let name = &wildcard.host;
        let Some(why) = all.held_up(wildcard) else {
            return vec![format!("the certificate for {name} is on its way")];
        };
        lines.push(format!(
            "Havn has none for {name} either: {why}. The page Havn itself under Admin shows how it stands"
        ));
    }
    if !installation.address_is_public() {
        lines.push(
            "public_address in havn.toml is not set, so it can get none of its own".to_owned(),
        );
    }
    lines
}

/// Havn's own addresses that its proxy serves, and the credential for the
/// wildcard over every app's default address.
pub(in crate::screens) fn own_addresses(state: &State, v: &View) -> Card {
    let installation = &v.data.system.installation;
    let config = AppConfig::new(HAVN);
    let mut notices = Vec::new();
    let mut rows = Vec::new();
    for domain in &v.data.config.own {
        let (chip, notice) = standing(domain, HAVN, &config, v);
        notices.extend(notice);
        let row = Row::new(domain.host.clone())
            .cell(Text::new().mono(domain.host.clone()))
            .cell(chip)
            .cell(certificate(domain, v));
        rows.push(match new_certificate_button(domain, HAVN, v) {
            Some(button) => row.cell(button),
            None => row.cell(Text::new()),
        });
    }
    let card = Card::new("Havn's own addresses")
        .aside(Text::new().muted("served over https"))
        .with(
            Table::new(["Name", "State", "Certificate", ""])
                .rows(rows)
                .empty(Empty::new(
                    "None is served over https",
                    text("The addresses in havn.toml are not https ones that Havn's proxy serves."),
                )),
        )
        .with_all(notices.into_iter().map(crate::kit::Block::Note));
    let proxy = v.data.capabilities.proxy;
    let why = Text::new()
        .and("With a credential for the DNS provider of ")
        .mono(installation.suffix.clone())
        .and(", one certificate for ")
        .mono(default_wildcard(&installation.suffix))
        .and(" covers the default address of every app. ")
        .and(match v.data.config.no_default_wildcard(installation, proxy) {
            Some(why) => format!("Not here: {why}."),
            None if installation.address_is_public() => {
                "Without one, each app gets a certificate of its own once its default address points here.".to_owned()
            }
            None => "Without one, they are served over plain http: public_address in havn.toml is not set, so Havn cannot tell whether they point here.".to_owned(),
        });
    credential::add_to(
        card.with(why),
        HAVN,
        v.data.config.useless_dns(installation, proxy),
        state,
        v,
    )
}

/// What the page about Havn asks before the credential goes, or before a
/// certificate is replaced.
pub(in crate::screens) fn own_dialog(state: &State, v: &View) -> Option<Dialog> {
    match state.asking.as_ref()? {
        (owner, Asking::Renew(host)) if owner == HAVN => Some(getting_new(host)),
        _ => credential::dialog(state, HAVN, v),
    }
}

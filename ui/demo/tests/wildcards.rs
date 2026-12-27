//! The credential for a DNS provider and what it proves, driven the way a
//! person would: an app's wildcard domains, and the one certificate that
//! covers the default address of every app.

use havn_ui_core::Route;
use havn_ui_core::data::config::{Cert, DnsCredential, DomainState, HAVN};
use havn_ui_core::kit::Part;
use havn_ui_core::route::{AdminTab, AppTab};
use havn_ui_demo::{Harness, Scenario, World};

const SYSTEM: Route = Route::Admin(AdminTab::System);
const WILDCARD: &str = "*.apps.example.com";

fn domains(app: &str) -> Route {
    Route::App(app.into(), AppTab::Domains)
}

fn sound(h: &Harness) {
    let problems = h.problems();
    assert!(problems.is_empty(), "{problems:?}");
}

fn credential<'a>(h: &'a Harness, owner: &str) -> &'a DnsCredential {
    h.world.data.config.dns_of(owner)
}

fn set(h: &mut Harness, press: &str, provider: &str, field: &str, token: &str) {
    h.press(press)
        .type_into("DNS provider", provider)
        .type_into(field, token)
        .press("Save credential")
        .wait(3);
}

#[test]
fn one_certificate_covers_the_default_address_of_every_app() {
    let mut h = Harness::at(domains("shop"));
    let text = h.text();
    assert!(
        text.contains("shop.apps.example.com") && text.contains("Covered by *.apps.example.com"),
        "{text}"
    );
    sound(&h);

    h.open(SYSTEM);
    assert!(h.sees(WILDCARD), "{}", h.text());
    assert!(h.sees("Cloudflare: accepted"), "{}", h.text());
    sound(&h);

    // A new app is served over https from its first moment.
    h.open(Route::Apps)
        .press("New app")
        .type_into("Name", "newcomer")
        .press("Create app")
        .wait(2)
        .open(domains("newcomer"));
    assert!(h.sees("Covered by *.apps.example.com"), "{}", h.text());
    sound(&h);
}

#[test]
fn without_the_credential_each_app_gets_a_certificate_of_its_own() {
    let mut h = Harness::at(SYSTEM);
    h.press("Remove the credential");
    let text = h.text();
    assert!(text.contains("Remove the Cloudflare credential?"), "{text}");
    assert!(
        text.contains("every app gets a certificate of its own"),
        "{text}"
    );
    sound(&h);
    h.press_in_dialog("Remove credential").wait(1);
    assert!(
        h.sees("The Cloudflare credential is forgotten."),
        "{}",
        h.text()
    );
    assert_eq!(*credential(&h, HAVN), DnsCredential::None);
    assert!(h.sees("None set"), "{}", h.text());
    sound(&h);

    h.wait(60).open(domains("shop"));
    let config = &h.world.data.config;
    assert!(config.default_wildcard("apps.example.com").is_none());
    let address = config.of("shop").unwrap().address.clone().unwrap();
    assert!(matches!(address.cert, Cert::LetsEncrypt { .. }));
    assert_eq!(address.state, DomainState::Serving);
    assert!(h.sees("Let's Encrypt, renewed by Havn"), "{}", h.text());
    sound(&h);

    // And back: the wildcard takes over once it is there.
    h.open(SYSTEM);
    set(
        &mut h,
        "Set the credential",
        "Route 53",
        "Access key",
        "AKIAIOSFODNN7EXAMPLE:se/cr+et",
    );
    h.wait(10).open(domains("shop"));
    assert!(h.sees("Covered by *.apps.example.com"), "{}", h.text());
    sound(&h);
}

#[test]
fn an_access_key_has_two_parts_and_the_form_says_so() {
    let mut h = Harness::at(SYSTEM);
    h.press("Replace the credential")
        .type_into("DNS provider", "Route 53");
    let mut help = None;
    h.frame().walk(&mut |part| {
        if let Part::Field(field) = part
            && field.label == "Access key"
        {
            help.clone_from(&field.help);
        }
    });
    let help = help.expect("the field says what to type");
    assert!(
        help.starts_with("An access key id and its secret with a colon between them"),
        "{help}"
    );
    h.type_into("Access key", "AKIAIOSFODNN7EXAMPLE");
    assert!(
        h.sees("type the access key id and its secret with a colon between them"),
        "{}",
        h.text()
    );
    assert!(!h.button("Save credential").unwrap().is_enabled());
    sound(&h);
}

#[test]
fn a_rejected_credential_leaves_the_one_before_it_in_use() {
    let mut h = Harness::at(SYSTEM);
    h.happen(Scenario::Named(
        "The DNS provider rejects the next credential",
    ));
    set(
        &mut h,
        "Replace the credential",
        "Cloudflare",
        "API token",
        "tok_bad",
    );
    let text = h.text();
    assert!(
        text.contains("Cloudflare: accepted")
            && text.contains("Cloudflare: rejected.")
            && text.contains("The one above stays in use."),
        "{text}"
    );
    assert!(credential(&h, HAVN).is_accepted());
    sound(&h);
    h.open(domains("shop"));
    assert!(h.sees("Covered by *.apps.example.com"), "{}", h.text());
    sound(&h);
}

#[test]
fn removing_an_apps_credential_says_what_is_not_renewed_any_more() {
    let mut h = Harness::at(domains("docs"));
    set(&mut h, "Set the credential", "Gandi", "API token", "tok_1");
    h.press("Add a domain")
        .type_into("Domain", "*.handbook.example.com")
        .press("Add domain")
        .wait(8);
    h.press("Remove the credential");
    assert!(
        h.sees("Stay in use and are not renewed: *.handbook.example.com until"),
        "{}",
        h.text()
    );
    sound(&h);
    h.press_in_dialog("Remove credential").wait(1);
    assert_eq!(*credential(&h, "docs"), DnsCredential::None);
    let config = h.world.data.config.of("docs").unwrap();
    let wildcard = config.domain("*.handbook.example.com").unwrap();
    assert!(matches!(wildcard.cert, Cert::LetsEncrypt { .. }));
    assert_eq!(wildcard.state, DomainState::Serving);
    sound(&h);
}

#[test]
fn a_takeover_waits_for_the_next_credential() {
    const PEM: &str = "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----";
    const KEY: &str = "-----BEGIN PRIVATE KEY-----\nMIIE\n-----END PRIVATE KEY-----";
    const HANDBOOK: &str = "*.handbook.example.com";
    let mut h = Harness::at(domains("docs"));
    set(&mut h, "Set the credential", "Gandi", "API token", "tok_1");
    h.press("Add a domain")
        .type_into("Domain", HANDBOOK)
        .press("Add domain")
        .wait(8);
    h.press("Upload a certificate")
        .type_into("For the domain", HANDBOOK)
        .type_into("Certificate", PEM)
        .type_into("Private key", KEY)
        .press("Store certificate")
        .wait(1);
    h.press("Let Let's Encrypt take over *.handbook.example.com")
        .press_in_dialog("Use Let's Encrypt")
        .wait(1);
    h.press("Remove the credential");
    assert!(
        h.sees("only once another credential is set: *.handbook.example.com."),
        "{}",
        h.text()
    );
    sound(&h);
    h.press_in_dialog("Remove credential").wait(8);
    assert!(h.sees("Takeover waiting"), "{}", h.text());
    sound(&h);
    set(&mut h, "Set the credential", "Gandi", "API token", "tok_2");
    h.wait(6);
    let config = h.world.data.config.of("docs").unwrap();
    let wildcard = config.domain(HANDBOOK).unwrap();
    assert!(matches!(wildcard.cert, Cert::LetsEncrypt { .. }));
    assert!(!wildcard.switching);
    sound(&h);
}

#[test]
fn a_new_installation_says_why_its_default_addresses_have_no_certificate() {
    let mut h = Harness::with(World::first_run(), Route::Apps);
    h.press("New app")
        .type_into("Name", "first")
        .press("Create app")
        .wait(1)
        .open(domains("first"));
    sound(&h);
    h.open(SYSTEM);
    assert!(h.sees("Havn's own addresses"), "{}", h.text());
    sound(&h);
}

#[test]
fn pressing_everything_about_the_default_addresses() {
    let mut open = Harness::at(SYSTEM);
    open.press("Replace the credential")
        .type_into("API token", "tok_1");
    let mut removed = Harness::at(SYSTEM);
    removed
        .press("Remove the credential")
        .press_in_dialog("Remove credential")
        .wait(60)
        .open(domains("shop"));
    for (name, h, command) in [
        ("open", &open, Some("set_dns_credential")),
        ("removed", &removed, None),
    ] {
        let report = h.explore(80, 2);
        assert!(report.problems.is_empty(), "{name}: {}", report.list());
        if let Some(command) = command {
            assert!(report.commands.contains(command), "{name}: {command}");
        }
    }
}

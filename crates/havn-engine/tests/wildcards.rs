//! Wildcard certificates and https for the apps' default addresses,
//! against the real engine: the credentials of DNS providers, the records
//! put with them, and the certificates they prove. The provider, the DNS
//! and the certificate authority answer as told.

#![allow(clippy::unwrap_used)]

mod support;

use std::sync::Arc;

use havn_engine::Config;
use havn_engine::tls::DnsError;
use havn_ui_contract::data::config::{Cert, Cmd, DnsCredential, Domain, DomainState, HAVN};
use havn_ui_contract::data::{Command, Outcome, Refusal, Why, apps, audit, system};
use havn_ui_core::Route;
use havn_ui_core::route::{AdminTab, AppTab};
use havn_ui_demo::Harness;
use support::tls::{Answer, FakeAuthority, FakeDns, certificate};
use support::{Sim, admin, fresh_dir};

const PUBLIC: &str = "203.0.113.10";
const SUFFIX: &str = "apps.example.com";
const WILDCARD: &str = "*.shop.example.com";
const EVERY_APP: &str = "*.apps.example.com";
/// Begins with "good", which is all the fake provider asks.
const TOKEN: &str = "good-token-8c1f0e";

struct World {
    h: Harness<Sim>,
    authority: Arc<FakeAuthority>,
    dns: Arc<FakeDns>,
}

/// An installation with the proxy, a public address and a domain for its
/// apps, without any.
fn world(test: &str) -> World {
    world_under(test, SUFFIX)
}

fn world_under(test: &str, suffix: &str) -> World {
    world_with(test, |config| {
        config.installation.suffix = suffix.to_owned()
    })
}

fn world_with(test: &str, edit: impl FnOnce(&mut Config)) -> World {
    let authority = FakeAuthority::new();
    let dns = Arc::new(FakeDns::default());
    let tls = support::tls::tls(&authority, &dns);
    let sim = Sim::start_with(&fresh_dir(test), |config| {
        config.proxy = true;
        config.installation.address = PUBLIC.to_owned();
        config.installation.suffix = SUFFIX.to_owned();
        config.tls = tls;
        edit(config);
    });
    let h = sim.harness(Route::Apps);
    World { h, authority, dns }
}

/// shop with a wildcard domain, whose default address gets no certificate:
/// it does not point here.
fn shop_with_a_wildcard(test: &str) -> World {
    let mut world = world(test);
    world.create("shop");
    world.go(Cmd::AddDomain {
        app: "shop".into(),
        host: WILDCARD.into(),
    });
    world
}

impl World {
    fn create(&mut self, app: &str) {
        let create = apps::Cmd::Create { name: app.into() };
        self.run(Command::Apps(create)).unwrap();
        self.h.wait(1);
    }

    fn delete(&mut self, app: &str) {
        let delete = apps::Cmd::Delete { app: app.into() };
        self.run(Command::Apps(delete)).unwrap();
        self.h.wait(5);
    }

    fn run(&self, command: Command) -> Outcome {
        self.h.world.engine.execute(&admin(), command)
    }

    /// Does it, and hands back what it said.
    fn go(&self, command: Cmd) -> String {
        self.run(Command::Config(command))
            .unwrap()
            .note
            .unwrap_or_default()
    }

    /// Uploads a certificate for the wildcard of shop.
    fn upload(&self) {
        let pem = certificate(&[WILDCARD], "Example Trust CA", (2027, 6, 1));
        self.go(Cmd::UploadCertificate {
            app: "shop".into(),
            host: WILDCARD.into(),
            certificate: pem.chain,
            key: pem.key,
        });
        assert_eq!(self.served(), [WILDCARD]);
    }

    /// The text of the page at `route`, which has to be sound.
    fn page(&mut self, route: Route) -> String {
        self.h.open(route).wait(1);
        self.sound();
        self.h.text()
    }

    fn domains_of(&mut self, app: &str) -> String {
        self.page(Route::App(app.into(), AppTab::Domains))
    }

    fn refused(&self, command: Cmd) -> Refusal {
        self.run(Command::Config(command)).expect_err("a refusal")
    }

    fn set(&self, owner: &str, token: &str) -> String {
        self.go(Cmd::SetDnsCredential {
            app: owner.into(),
            provider: "deSEC".into(),
            token: token.into(),
        })
    }

    fn remove(&self, owner: &str) -> String {
        self.go(Cmd::RemoveDnsCredential { app: owner.into() })
    }

    fn credential(&self, owner: &str) -> DnsCredential {
        self.h.world.data().config.dns_of(owner).clone()
    }

    fn domain(&self, host: &str) -> Domain {
        let data = self.h.world.data();
        let mut domains = data.config.domains();
        domains
            .find(|domain| domain.host == host)
            .cloned()
            .unwrap_or_else(|| panic!("no {host}"))
    }

    fn has(&self, host: &str) -> bool {
        let data = self.h.world.data();
        data.config.domains().any(|domain| domain.host == host)
    }

    /// The hosts the proxy is handed certificates for.
    fn served(&self) -> Vec<String> {
        let certificates = self.h.world.engine.certificates();
        let certificates = certificates.borrow();
        certificates.iter().map(|cert| cert.host.clone()).collect()
    }

    fn state_file(&self) -> String {
        self.h.world.engine.save().unwrap();
        std::fs::read_to_string(self.h.world.dir.join("state.json")).unwrap()
    }

    /// What is on disk about credentials and their records.
    fn kept(&self) -> serde_json::Value {
        let state: serde_json::Value = serde_json::from_str(&self.state_file()).unwrap();
        state["world"]["config"]["dns"].clone()
    }

    /// How many credentials are on disk, sealed.
    fn kept_credentials(&self) -> usize {
        self.kept()["credentials"].as_object().unwrap().len()
    }

    /// How many records are still to be taken away.
    fn kept_records(&self) -> usize {
        self.kept()["records"].as_array().unwrap().len()
    }

    /// What the audit log says about `action`, newest first.
    fn audited(&self, action: &str) -> Vec<audit::Result> {
        let data = self.h.world.data();
        let entries = data.audit.iter().filter(|entry| entry.action == action);
        entries.map(|entry| entry.result.clone()).collect()
    }

    /// The same with `h` in front of an engine that `restart` started.
    fn after(self, restart: impl FnOnce(Sim) -> Sim) -> Self {
        let h = restart(self.h.world).harness(Route::Apps);
        Self { h, ..self }
    }

    fn restarted(self) -> Self {
        self.after(|sim| sim.restart(true))
    }

    fn sound(&self) {
        let problems: Vec<String> = self.h.problems().iter().map(ToString::to_string).collect();
        assert!(problems.is_empty(), "{}", problems.join("\n"));
    }
}

// ---- credentials ----

#[test]
fn a_wildcard_is_proven_through_its_dns_provider_and_renewed_like_any_other() {
    let mut world = shop_with_a_wildcard("dns-proven");
    let page = Route::App("shop".into(), AppTab::Domains);
    world.h.open(page).wait(90);
    assert_eq!(
        world.domain(WILDCARD).state,
        DomainState::NeedsCredential,
        "it waits for a credential"
    );
    assert!(world.authority.asked().is_empty());

    // One the provider does not take changes nothing but the page.
    let note = world.set("shop", "wrong-token");
    assert_eq!(
        note,
        "Trying the credential with deSEC. This page says in a moment whether it was accepted."
    );
    world.h.wait(2);
    assert_eq!(
        world.credential("shop"),
        DnsCredential::Rejected {
            provider: "deSEC".into(),
            reason: "the token is not valid".into(),
        }
    );
    assert_eq!(
        world.domain(WILDCARD).state,
        DomainState::CredentialRejected
    );
    assert!(world.h.sees("the token is not valid"), "{}", world.h.text());
    assert_eq!(world.kept_credentials(), 0, "of no use to anyone");
    world.sound();

    world.set("shop", &format!("  {TOKEN}\n"));
    world.h.wait(4);
    assert_eq!(world.credential("shop"), DnsCredential::accepted("deSEC"));
    assert_eq!(world.authority.asked(), [WILDCARD]);
    assert_eq!(world.served(), [WILDCARD]);
    assert!(matches!(
        world.domain(WILDCARD).cert,
        Cert::LetsEncrypt { failing: None, .. }
    ));
    let put = world.dns.put.lock().unwrap().clone();
    assert_eq!(put.len(), 1);
    assert_eq!(put[0].name, "_acme-challenge.shop.example.com");
    assert!(world.dns.standing().is_empty(), "taken away again");
    world.sound();

    let data = world.h.world.data();
    for secret in [TOKEN, "wrong-token"] {
        assert!(!world.state_file().contains(secret), "locked on disk");
        assert!(!format!("{data:?}").contains(secret), "never in a snapshot");
    }
    assert_eq!(
        world.audited("try_dns_credential"),
        [
            audit::Result::Succeeded,
            audit::Result::Failed("the token is not valid".into())
        ]
    );

    // Kept across a restart and a new key, and renewed with 30 days left.
    world.run(Command::System(system::Cmd::ChangeKey)).unwrap();
    let mut world = world.restarted();
    world.h.world.jump(58 * 86_400);
    world.h.wait(2);
    assert_eq!(world.authority.asked().len(), 1, "not yet due");
    world.authority.answers(Answer::Issue((2027, 5, 18)));
    world.h.world.jump(3 * 86_400);
    world.h.wait(2);
    assert_eq!(world.authority.asked(), [WILDCARD, WILDCARD]);
    assert!(world.dns.standing().is_empty());
    world.sound();
}

#[test]
fn a_provider_that_does_not_answer_is_asked_again_later() {
    let mut world = shop_with_a_wildcard("dns-down");
    let down = DnsError::Failed("it did not answer within 15 seconds".into());
    *world.dns.trouble.lock().unwrap() = Some(down);
    world.set("shop", TOKEN);
    world.h.wait(3);
    let DnsCredential::Checking {
        failing: Some(first),
        ..
    } = world.credential("shop")
    else {
        panic!("{:?}", world.credential("shop"));
    };
    assert_eq!(first.reason, "it did not answer within 15 seconds");
    assert_eq!(world.domain(WILDCARD).state, DomainState::NeedsCredential);
    world
        .h
        .open(Route::App("shop".into(), AppTab::Domains))
        .wait(1);
    assert!(
        world.h.sees("it did not answer within 15 seconds"),
        "{}",
        world.h.text()
    );
    world.sound();

    // Ten minutes later, then twenty; since when is not forgotten.
    world.h.wait(610);
    let DnsCredential::Checking {
        failing: Some(second),
        ..
    } = world.credential("shop")
    else {
        panic!("{:?}", world.credential("shop"));
    };
    assert_eq!(second.since, first.since);
    assert!(second.next_try > first.next_try);
    *world.dns.trouble.lock().unwrap() = None;
    world.h.wait(600);
    assert!(!world.credential("shop").is_accepted(), "not in a loop");
    world.h.wait(700);
    assert!(world.credential("shop").is_accepted());
    assert_eq!(world.served(), [WILDCARD]);

    // A restart asks at once.
    *world.dns.trouble.lock().unwrap() = Some(DnsError::Failed("it is down".into()));
    world.set("shop", "good-next-token");
    world.h.wait(2);
    assert!(!world.credential("shop").last().is_accepted());
    *world.dns.trouble.lock().unwrap() = None;
    let mut world = world.restarted();
    world.h.wait(2);
    assert_eq!(world.credential("shop"), DnsCredential::accepted("deSEC"));
}

#[test]
fn a_credential_in_use_stays_until_the_next_one_is_accepted() {
    let mut world = shop_with_a_wildcard("dns-next");
    world.set("shop", TOKEN);
    world.h.wait(4);
    let note = world.set("shop", "wrong-token");
    assert!(
        note.ends_with("Until it is, the one before it stays in use."),
        "{note}"
    );
    let text = world.domains_of("shop");
    assert!(text.contains("deSEC: accepted"), "{text}");
    world.h.wait(2);
    let known = world.credential("shop");
    assert!(known.is_accepted());
    assert_eq!(
        known.last(),
        &DnsCredential::Rejected {
            provider: "deSEC".into(),
            reason: "the token is not valid".into(),
        }
    );
    assert!(world.kept()["untried"].as_object().unwrap().is_empty());
    let text = world.domains_of("shop");
    assert!(
        text.contains("deSEC: accepted") && text.contains("deSEC: rejected."),
        "{text}"
    );

    // It still proves, also after a new key and a restart half-way through
    // the next one.
    *world.dns.trouble.lock().unwrap() = Some(DnsError::Failed("it is down".into()));
    world.set("shop", "good-next-token");
    world.h.wait(2);
    world.run(Command::System(system::Cmd::ChangeKey)).unwrap();
    *world.dns.trouble.lock().unwrap() = None;
    let mut world = world.restarted();
    world.authority.answers(Answer::Issue((2027, 5, 18)));
    world.h.world.jump(62 * 86_400);
    world.h.wait(3);
    assert_eq!(world.authority.asked(), [WILDCARD, WILDCARD]);
    assert_eq!(world.credential("shop"), DnsCredential::accepted("deSEC"));
    assert_eq!(world.kept_credentials(), 1);
    for secret in [TOKEN, "wrong-token", "good-next-token"] {
        assert!(!world.state_file().contains(secret), "locked on disk");
    }
}

#[test]
fn a_credential_that_is_taken_back_at_the_provider_is_found_out() {
    let mut world = shop_with_a_wildcard("dns-revoked");
    world.set("shop", TOKEN);
    world.h.wait(4);
    let revoked = DnsError::Rejected("the token is not valid".into());
    *world.dns.trouble.lock().unwrap() = Some(revoked);
    world.h.world.jump(62 * 86_400);
    world.h.wait(3);
    assert_eq!(world.authority.asked().len(), 2, "it was due");
    assert_eq!(
        world.credential("shop"),
        DnsCredential::Rejected {
            provider: "deSEC".into(),
            reason: "the token is not valid".into(),
        }
    );
    assert_eq!(world.kept_credentials(), 0);
    assert_eq!(world.kept_records(), 0, "none was put");
    assert!(world.audited("take_away_dns_record").is_empty());
    let text = world.domains_of("shop");
    assert!(
        text.contains("deSEC: rejected.") && text.contains("Not renewed"),
        "{text}"
    );
    assert_eq!(world.served(), [WILDCARD], "until it ends");
    let renew = Cmd::Renew {
        app: "shop".into(),
        host: WILDCARD.into(),
    };
    assert_eq!(
        world.refused(renew).message,
        "*.shop.example.com cannot be renewed: deSEC rejected the DNS credential."
    );
}

#[test]
fn a_credential_that_may_only_read_stays_accepted_and_the_page_says_what_fails() {
    let mut world = shop_with_a_wildcard("dns-reads");
    let refused = DnsError::Rejected("it answered 403: read only".into());
    *world.dns.refuses.lock().unwrap() = Some(refused);
    world.set("shop", TOKEN);
    world.h.wait(500);
    assert_eq!(world.credential("shop"), DnsCredential::accepted("deSEC"));
    assert_eq!(world.authority.asked().len(), 1, "never in a loop");
    assert_eq!(world.kept_records(), 0);
    let text = world.domains_of("shop");
    assert!(
        text.contains("deSEC did not take the DNS record: it answered 403: read only"),
        "{text}"
    );
}

#[test]
fn a_takeover_from_an_uploaded_certificate_outlives_its_credential() {
    let mut world = shop_with_a_wildcard("dns-takeover");
    world.upload();
    world.set("shop", TOKEN);
    world.h.wait(3);
    let refused = DnsError::Rejected("it may not edit the zone".into());
    *world.dns.refuses.lock().unwrap() = Some(refused);
    world.go(Cmd::UseLetsEncrypt {
        app: "shop".into(),
        host: WILDCARD.into(),
    });
    world.h.wait(3);
    assert!(world.domain(WILDCARD).switch_failing.is_some());
    let text = world.domains_of("shop");
    assert!(text.contains("it may not edit the zone"), "{text}");

    // Without a credential it waits, and says so.
    world.remove("shop");
    world.h.wait(2);
    assert!(world.domain(WILDCARD).switching);
    let text = world.domains_of("shop");
    assert!(
        text.contains("Takeover waiting")
            && text.contains(
                "Let's Encrypt was asked to take over and cannot: there is no DNS credential to prove it with"
            ),
        "{text}"
    );
    assert_eq!(world.served(), [WILDCARD]);

    // The next one that works brings it about, whichever comes in between.
    world.set("shop", TOKEN);
    world.h.wait(2);
    *world.dns.refuses.lock().unwrap() = None;
    world.set("shop", "good-other-token");
    assert!(world.domain(WILDCARD).switching);
    world.h.wait(4);
    let domain = world.domain(WILDCARD);
    assert!(matches!(domain.cert, Cert::LetsEncrypt { .. }));
    assert!(!domain.switching);
    world.sound();
}

#[test]
fn a_credential_can_be_removed_and_its_wildcard_is_served_until_it_ends() {
    let mut world = shop_with_a_wildcard("dns-removed");
    let missing = world.refused(Cmd::RemoveDnsCredential { app: "shop".into() });
    assert_eq!(missing.why, Why::Missing);
    world.set("shop", TOKEN);
    world.h.wait(4);
    assert_eq!(world.served(), [WILDCARD]);

    let note = world.remove("shop");
    assert_eq!(
        note,
        "The deSEC credential is forgotten. Delete it at deSEC too if nothing else uses it."
    );
    assert_eq!(world.credential("shop"), DnsCredential::None);
    assert_eq!(world.kept_credentials(), 0, "deleted, not only hidden");
    assert_eq!(world.served(), [WILDCARD], "its certificate stays in use");
    let renew = world.refused(Cmd::Renew {
        app: "shop".into(),
        host: WILDCARD.into(),
    });
    assert_eq!(
        renew.message,
        "*.shop.example.com cannot be renewed: there is no DNS credential to prove it with."
    );
    // Due for renewal, and nothing to renew it with: the page says so.
    world.h.world.jump(62 * 86_400);
    world
        .h
        .open(Route::App("shop".into(), AppTab::Domains))
        .wait(120);
    assert_eq!(world.authority.asked().len(), 1);
    assert!(world.h.sees("Not renewed"), "{}", world.h.text());
    world.sound();

    // It goes with its app too.
    world.set("shop", TOKEN);
    world.h.wait(4);
    assert_eq!(world.kept_credentials(), 1);
    world.delete("shop");
    assert_eq!(world.kept_credentials(), 0);
    assert!(world.served().is_empty());
}

#[test]
fn what_cannot_work_is_refused_before_anything_is_kept() {
    let world = shop_with_a_wildcard("dns-refused");
    let set = |app: &str, provider: &str, token: &str| {
        world.refused(Cmd::SetDnsCredential {
            app: app.into(),
            provider: provider.into(),
            token: token.into(),
        })
    };
    assert_eq!(set("nothing", "deSEC", TOKEN).why, Why::Missing);
    assert_eq!(set("shop", "Elsewhere", TOKEN).why, Why::Invalid);
    assert_eq!(set("shop", "deSEC", "  ").why, Why::Invalid);
    assert_eq!(
        set(
            "shop",
            "Route 53",
            "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY:AKIAIOSFODNN7EXAMPLE"
        )
        .message,
        "For Route 53, type the access key id and its secret with a colon between them, the id first: it is 16 to 128 capital letters and digits."
    );
    assert_eq!(world.credential("shop"), DnsCredential::None);

    // An uploaded certificate is served without any of this, and Let's
    // Encrypt takes over only once it can.
    world.upload();
    let take_over = Cmd::UseLetsEncrypt {
        app: "shop".into(),
        host: WILDCARD.into(),
    };
    assert_eq!(
        world.refused(take_over.clone()).message,
        "*.shop.example.com is a wildcard: Let's Encrypt can only issue for it once a DNS credential is set. The uploaded certificate stays in use."
    );
    let mut world = world;
    world.set("shop", TOKEN);
    world.h.wait(3);
    assert!(world.authority.asked().is_empty(), "nobody asked it to");
    world.go(take_over);
    world.h.wait(3);
    assert_eq!(world.authority.asked(), [WILDCARD]);
    assert!(matches!(
        world.domain(WILDCARD).cert,
        Cert::LetsEncrypt { .. }
    ));
}

// ---- records ----

#[test]
fn a_record_that_does_not_appear_is_taken_away_and_the_page_says_why() {
    let mut world = shop_with_a_wildcard("dns-hidden");
    let reason = "the DNS record _acme-challenge.shop.example.com did not appear at ns1.example.com within 10 minutes";
    *world.dns.hides.lock().unwrap() = Some(reason.into());
    world.set("shop", TOKEN);
    world.h.wait(4);
    assert_eq!(world.authority.asked(), [WILDCARD]);
    let DomainState::Issuing {
        failing: Some(failing),
        ..
    } = world.domain(WILDCARD).state
    else {
        panic!("{:?}", world.domain(WILDCARD).state);
    };
    assert_eq!(failing.reason, reason);
    assert!(world.dns.standing().is_empty());
    world
        .h
        .open(Route::App("shop".into(), AppTab::Domains))
        .wait(1);
    assert!(world.h.sees(reason), "{}", world.h.text());
    world.sound();
    world.h.wait(580);
    assert_eq!(world.authority.asked().len(), 1, "never in a loop");

    // A new credential starts over at once.
    *world.dns.hides.lock().unwrap() = None;
    world.set("shop", "good-other-token");
    world.h.wait(4);
    assert_eq!(world.served(), [WILDCARD]);
}

#[test]
fn a_record_that_stays_is_taken_away_later_also_after_a_restart() {
    let mut world = shop_with_a_wildcard("dns-sticks");
    *world.dns.sticks.lock().unwrap() = Some("it answered 503 Service Unavailable".into());
    world.set("shop", TOKEN);
    world.h.wait(4);
    assert_eq!(world.served(), [WILDCARD], "the certificate is good");
    assert_eq!(world.dns.standing().len(), 1);
    assert_eq!(world.kept_records(), 1);
    world.h.wait(700);
    assert_eq!(
        world.audited("take_away_dns_record"),
        [audit::Result::Failed(
            "deSEC: it answered 503 Service Unavailable. Havn keeps trying".into()
        )],
        "said once"
    );

    let mut world = world.restarted();
    *world.dns.sticks.lock().unwrap() = None;
    world.h.wait(1_300);
    assert!(world.dns.standing().is_empty());
    assert_eq!(world.kept_records(), 0);

    // One whose credential is gone cannot be: that is said, not hidden.
    *world.dns.sticks.lock().unwrap() = Some("it is down".into());
    world.go(Cmd::Renew {
        app: "shop".into(),
        host: WILDCARD.into(),
    });
    world.h.wait(3);
    assert_eq!(world.dns.standing().len(), 1);
    world.remove("shop");
    world.h.wait(700);
    let said = world.audited("take_away_dns_record");
    assert_eq!(
        said[0],
        audit::Result::Failed(
            "the credential for deSEC is gone, so its TXT record proof of *.shop.example.com stays there until someone deletes it".into()
        )
    );
    assert_eq!(world.kept_records(), 0);
}

#[test]
fn a_record_that_cannot_be_taken_away_holds_up_no_other_certificate() {
    let mut world = world("dns-stuck");
    world.create("shop");
    world.create("blog");
    world.set("shop", TOKEN);
    world.h.wait(3);
    assert!(world.credential("shop").is_accepted());

    // The provider is down for two attempts at the same order.
    *world.dns.trouble.lock().unwrap() = Some(DnsError::Failed("it is down".into()));
    world.go(Cmd::AddDomain {
        app: "shop".into(),
        host: WILDCARD.into(),
    });
    world.h.wait(615);
    assert_eq!(world.authority.asked(), [WILDCARD, WILDCARD]);
    assert_eq!(world.kept_records(), 1, "the same record");
    let asked = |world: &World| *world.dns.taking_away.lock().unwrap();
    let before = asked(&world);
    assert!(before <= 3, "{before}");

    // A state that has it twice does no harm either.
    let twice = |state: &mut serde_json::Value| {
        let records = state["config"]["dns"]["records"].as_array_mut().unwrap();
        let mut again = records[0].clone();
        again["retry"] = serde_json::Value::Null;
        records.push(again);
    };
    let mut world = world.after(|sim| sim.restart_with(twice));
    let blog = "blog.apps.example.com";
    world.dns.points(blog, PUBLIC);
    world.h.wait(130);
    assert_eq!(world.served(), [blog]);
    let since = asked(&world) - before;
    assert!(since <= 2, "it waits longer each time: {since}");

    *world.dns.trouble.lock().unwrap() = None;
    world.h.wait(2_400);
    let mut served = world.served();
    served.sort();
    assert_eq!(served, [WILDCARD, blog]);
    assert_eq!(world.kept_records(), 0);
    world.sound();
}

#[test]
fn a_record_that_the_next_credential_does_not_reach_is_not_forgotten_in_silence() {
    let mut world = shop_with_a_wildcard("dns-elsewhere");
    *world.dns.sticks.lock().unwrap() = Some("it is down".into());
    world.set("shop", TOKEN);
    world.h.wait(4);
    assert_eq!(world.kept_records(), 1);
    world.set("shop", "good-elsewhere");
    world.h.wait(700);
    assert_eq!(world.dns.standing().len(), 1);
    assert_eq!(world.kept_records(), 0);
    let said = world.audited("take_away_dns_record");
    assert_eq!(
        said[0],
        audit::Result::Failed(
            "the credential for deSEC does not reach the zone it is in, so its TXT record proof of *.shop.example.com stays there until someone deletes it".into()
        )
    );

    // Where there is no zone nothing is put, so nothing is left to say.
    world.go(Cmd::Renew {
        app: "shop".into(),
        host: WILDCARD.into(),
    });
    world.h.wait(4);
    assert_eq!(world.audited("take_away_dns_record").len(), said.len());
    assert_eq!(world.kept_records(), 0);
    let text = world.domains_of("shop");
    assert!(text.contains("the account has no such zone"), "{text}");
}

#[test]
fn a_record_put_just_before_havn_was_killed_is_taken_away_when_it_is_back() {
    let mut world = shop_with_a_wildcard("dns-killed");
    // What the disk holds while the record stands, before anything else
    // comes of it.
    let killed = fresh_dir("dns-killed-then");
    *world.dns.copies.lock().unwrap() = Some((world.h.world.dir.clone(), killed.clone()));
    world.set("shop", TOKEN);
    world.h.wait(4);
    let record = world.dns.put.lock().unwrap()[0].clone();
    assert!(world.dns.standing().is_empty());
    assert!(killed.join("state.json").exists());

    // Havn as it was then, with the record still at the provider.
    let mut records = world.dns.records.lock().unwrap();
    records.push(("deSEC".into(), record));
    drop(records);
    world.dns.copies.lock().unwrap().take();
    let asked = world.authority.asked().len();
    let mut world = world.after(|sim| sim.restart_in(killed));
    world.h.wait(6);
    assert!(world.dns.standing().is_empty());
    assert_eq!(world.authority.asked().len(), asked + 1, "and asked anew");
    assert_eq!(world.served(), [WILDCARD]);
    world.sound();
}

// ---- default addresses ----

#[test]
fn a_default_address_gets_a_certificate_of_its_own_once_it_points_here() {
    let mut world = world("dns-default");
    world.create("shop");
    world.create("blog");
    let shop = "shop.apps.example.com";
    world
        .h
        .open(Route::App("shop".into(), AppTab::Domains))
        .wait(120);
    assert!(
        matches!(
            world.domain(shop).state,
            DomainState::PointsElsewhere { .. }
        ),
        "{:?}",
        world.domain(shop).state
    );
    assert!(world.authority.asked().is_empty(), "it does not point here");
    let routes = world.h.world.engine.routes().borrow().clone();
    let to_https = |app: &str| {
        let mut apps = routes.apps.iter();
        let app = apps.find(|routes| routes.app == app).unwrap();
        app.to_https.clone()
    };
    assert_eq!(to_https("shop"), [shop], "once it has a certificate");
    world.sound();

    world.dns.points(shop, PUBLIC);
    world.h.wait(65);
    assert_eq!(world.authority.asked(), [shop]);
    assert_eq!(world.served(), [shop]);
    assert!(
        world.h.sees("Let's Encrypt, renewed by Havn"),
        "{}",
        world.h.text()
    );
    world.sound();

    // A person decides whether plain http goes on, as for any domain.
    world.go(Cmd::SetToHttps {
        app: "shop".into(),
        host: shop.into(),
        on: false,
    });
    world.h.wait(2);
    assert!(!world.domain(shop).to_https);

    // It goes with its app, and comes back without a request in a loop.
    let mut last = 1;
    for _ in 0..5 {
        world.delete("shop");
        assert!(world.served().is_empty());
        assert!(!world.has(shop));
        world.create("shop");
        world.h.wait(65);
        last = world.authority.asked().len();
    }
    assert_eq!(last, 4, "four in a week and no more");
    let DomainState::Issuing {
        failing: Some(failing),
        ..
    } = world.domain(shop).state
    else {
        panic!("{:?}", world.domain(shop).state);
    };
    assert_eq!(
        failing.reason,
        "Havn got 4 certificates for this name within a week, and Let's Encrypt gives no more than 5"
    );
    world.sound();
    world.h.world.jump(7 * 86_400);
    world.h.wait(3);
    assert_eq!(world.served(), [shop]);
}

#[test]
fn one_wildcard_covers_every_default_address_and_new_apps_at_once() {
    let mut world = world("dns-one-for-all");
    world.create("shop");
    world.dns.points("shop.apps.example.com", PUBLIC);
    world.h.wait(65);
    assert_eq!(world.served(), ["shop.apps.example.com"]);

    world.set(HAVN, TOKEN);
    world.h.wait(4);
    assert_eq!(world.served(), [EVERY_APP], "in place of one for each");
    assert_eq!(
        world.domain("shop.apps.example.com").state,
        DomainState::Covered
    );
    assert_eq!(
        world.go(Cmd::CheckDomain {
            app: "shop".into(),
            host: "shop.apps.example.com".into()
        }),
        "shop.apps.example.com is covered by the wildcard certificate over every default address."
    );
    world.h.open(Route::Admin(AdminTab::System)).wait(1);
    assert!(world.h.sees(EVERY_APP), "{}", world.h.text());
    world.sound();

    let asked = world.authority.asked().len();
    world.dns.points("blog.apps.example.com", PUBLIC);
    world.create("blog");
    world.h.wait(130);
    assert_eq!(
        world.domain("blog.apps.example.com").state,
        DomainState::Covered
    );
    assert_eq!(world.authority.asked().len(), asked, "nothing to ask for");
    world
        .h
        .open(Route::App("blog".into(), AppTab::Domains))
        .wait(1);
    world.sound();

    // Without the credential each gets its own, and the wildcard serves
    // until they have.
    world.remove(HAVN);
    world.h.wait(1);
    assert!(world.served().contains(&EVERY_APP.to_owned()));
    world.h.wait(70);
    let mut served = world.served();
    served.sort();
    assert_eq!(served, ["blog.apps.example.com", "shop.apps.example.com"]);
    assert!(!world.has(EVERY_APP));
    world.sound();
}

#[test]
fn a_wildcard_that_cannot_be_got_leaves_each_address_its_own() {
    let mut world = world("dns-fallback");
    world.create("shop");
    world.dns.points("shop.apps.example.com", PUBLIC);
    world.set(HAVN, "wrong-token");
    world.h.wait(70);
    assert!(matches!(
        world.credential(HAVN),
        DnsCredential::Rejected { .. }
    ));
    assert_eq!(world.served(), ["shop.apps.example.com"]);
    world.h.open(Route::Admin(AdminTab::System)).wait(1);
    assert!(world.h.sees("the token is not valid"), "{}", world.h.text());
    world.sound();
}

#[test]
fn a_default_address_does_not_wait_for_a_wildcard_that_cannot_be_got() {
    let mut world = world_with("dns-says-why", |config| {
        config.installation.address = "127.0.0.1".to_owned();
    });
    world.create("shop");
    // On its way until something stands in it.
    world.set(HAVN, "wrong-token");
    let text = world.domains_of("shop");
    let on_its_way = "the certificate for *.apps.example.com is on its way";
    assert!(text.contains(on_its_way), "{text}");
    world.h.wait(2);
    let text = world.domains_of("shop");
    assert!(!text.contains("on its way"), "{text}");
    for why in [
        "deSEC rejected the DNS credential: the token is not valid",
        "public_address in havn.toml is not set, so it can get none of its own",
    ] {
        assert!(text.contains(why), "{text}");
    }

    world
        .authority
        .answers(Answer::Refuse("a CAA record forbids it".into()));
    world.set(HAVN, TOKEN);
    world.h.wait(4);
    let text = world.domains_of("shop");
    assert!(
        text.contains("a CAA record forbids it") && !text.contains(on_its_way),
        "{text}"
    );
}

#[test]
fn a_name_that_was_an_apps_before_the_suffix_changed_stays_the_apps() {
    let mut world = world_under("dns-suffix", "old.example.com");
    for app in ["shop", "blog", "news"] {
        world.create(app);
    }
    for host in [EVERY_APP, "news.apps.example.com"] {
        world.go(Cmd::AddDomain {
            app: "shop".into(),
            host: host.into(),
        });
    }
    world.set(HAVN, TOKEN);
    world.h.wait(4);
    assert_eq!(world.served(), ["*.old.example.com"]);

    let suffix = |config: &mut Config| config.installation.suffix = SUFFIX.to_owned();
    let mut world = world.after(|sim| sim.restart_set(suffix));
    let blog = "blog.apps.example.com";
    world.dns.points(blog, PUBLIC);
    world.h.wait(70);
    let hosts = world.h.world.data();
    let hosts = hosts.config.domains().map(|domain| domain.host.clone());
    let mut hosts: Vec<String> = hosts.collect();
    hosts.sort();
    assert_eq!(
        hosts,
        [
            EVERY_APP,
            blog,
            "news.apps.example.com",
            "shop.apps.example.com"
        ],
        "each once"
    );
    assert_eq!(world.served(), [blog], "it waits for no wildcard");
    let text = world.domains_of("news");
    assert!(
        text.contains("Belongs to shop")
            && text.contains("shop has it among its domains, and answers there"),
        "{text}"
    );
    let useless = "shop has *.apps.example.com among its domains.";
    let text = world.page(Route::Admin(AdminTab::System));
    assert!(text.contains(&format!("Not here: {useless}")), "{text}");
    let set = Cmd::SetDnsCredential {
        app: HAVN.into(),
        provider: "deSEC".into(),
        token: TOKEN.into(),
    };
    assert_eq!(
        world.refused(set).message,
        format!("It would do nothing: {useless}")
    );
}

#[test]
fn a_credential_that_would_do_nothing_is_not_taken() {
    let world = world_with("dns-no-proxy", |config| config.proxy = false);
    world
        .run(Command::Apps(apps::Cmd::Create {
            name: "shop".into(),
        }))
        .unwrap();
    let refusal = world.refused(Cmd::SetDnsCredential {
        app: HAVN.into(),
        provider: "deSEC".into(),
        token: TOKEN.into(),
    });
    assert_eq!(refusal.why, Why::Refused);
    assert_eq!(
        refusal.message,
        "It would do nothing: Havn's reverse proxy is off."
    );
    assert_eq!(world.kept_credentials(), 0);
    let note = world.set("shop", TOKEN);
    assert!(
        note.ends_with(
            "The reverse proxy is off on this server, so no certificate is asked for with it."
        ),
        "{note}"
    );
}

#[test]
fn names_that_no_authority_knows_are_never_asked_for() {
    for (test, suffix) in [("dns-localhost", "localhost"), ("dns-number", "10.0.0.5")] {
        let mut world = world_under(test, suffix);
        world.create("shop");
        world.dns.points(&format!("shop.{suffix}"), PUBLIC);
        let refusal = world.refused(Cmd::SetDnsCredential {
            app: HAVN.into(),
            provider: "deSEC".into(),
            token: TOKEN.into(),
        });
        assert_eq!(
            refusal.message,
            format!(
                "It would do nothing: nobody gives certificates for names under {suffix}: app_suffix in havn.toml is not a domain of yours."
            )
        );
        world.h.wait(130);
        assert!(world.authority.asked().is_empty(), "{suffix}");
        assert!(world.dns.put.lock().unwrap().is_empty());
        assert_eq!(world.h.world.data().config.domains().count(), 0);
        let page = Route::App("shop".into(), AppTab::Domains);
        world.h.open(page).wait(1);
        world.sound();
        world.h.open(Route::Admin(AdminTab::System)).wait(1);
        world.sound();
    }
}

#[test]
fn a_state_from_before_all_this_is_taken_over() {
    let mut world = world("dns-older");
    world.create("shop");
    world.h.wait(2);
    let older = |state: &mut serde_json::Value| {
        state["config"].as_object_mut().unwrap().remove("dns");
        let config = state["data"]["config"].as_object_mut().unwrap();
        config.remove("own_dns");
        for app in config["apps"].as_array_mut().unwrap() {
            app.as_object_mut().unwrap().remove("address");
        }
    };
    world.dns.points("shop.apps.example.com", PUBLIC);
    let mut world = world.after(|sim| sim.restart_with(older));
    world.h.wait(4);
    assert_eq!(world.served(), ["shop.apps.example.com"]);
    world.sound();
}

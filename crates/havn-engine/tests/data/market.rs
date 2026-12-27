//! Installing from the marketplace: what is made, in which order, and what
//! is left when it is refused.

use havn_ui_contract::data::databases::Part;
use havn_ui_contract::data::market::{Gives, ITEMS, Install, Value, item};

use super::*;

fn install(h: &Harness<Sim>, id: &str, name: &str) -> Outcome {
    let install = Install {
        item: id.into(),
        name: name.into(),
        node: String::new(),
    };
    let command = Command::Apps(apps::Cmd::Install(install));
    h.world.engine.execute(&admin(), command)
}

/// The variables the web container of `app` was made with.
fn given(h: &Harness<Sim>, app: &str) -> BTreeMap<String, String> {
    let data = h.world.data();
    let container = data.cluster.of_app(app).next().unwrap();
    let found = h.world.mock.labelled("havn.container", &container.id);
    let spec = h.world.mock.spec(&found[0]).unwrap();
    spec.env.into_iter().collect()
}

#[test]
fn an_app_is_installed_with_a_database_of_its_own_and_waits_for_it() {
    let (mut h, _) = installation("market-install");
    h.open(Route::MarketItem("wordpress".into()))
        .type_into("Name", "blog")
        .press("Install WordPress")
        .wait(1);
    assert_eq!(h.ui.route, Route::app("blog"));
    let data = h.world.data();
    let deploy = data.active_deploy("blog").unwrap();
    assert_eq!(deploy.state, DeployState::Queued);
    assert!(
        h.sees("blog gets the database blog-db, which is being created"),
        "{}",
        h.text()
    );
    assert_eq!(data.cluster.of_app("blog").count(), 0);
    sound(&h);

    h.wait(40);
    let data = h.world.data();
    let app = data.app("blog").unwrap();
    assert_eq!(app.live, Some(1));
    assert_eq!(
        app.releases.len(),
        1,
        "it is not deployed once more for the link"
    );
    assert_eq!(db(&h, "blog-db").apps, ["blog"]);
    assert!(h.sees("WordPress, from the marketplace"), "{}", h.text());

    let env = given(&h, "blog");
    assert_eq!(env["WORDPRESS_DB_HOST"], "blog-db.db.havn.internal:3306");
    assert_eq!(env["WORDPRESS_DB_USER"], db(&h, "blog-db").user);
    let password = &env["WORDPRESS_DB_PASSWORD"];
    assert!(env["DATABASE_URL"].contains(password.as_str()), "{env:?}");
    // The page shows what is no secret, and says of the rest that it is.
    let config = data.config.get("blog");
    let host = config.variable("WORDPRESS_DB_HOST").unwrap();
    assert_eq!(host.value, env["WORDPRESS_DB_HOST"]);
    assert!(host.managed.is_some() && !host.secret);
    let secret = config.variable("WORDPRESS_DB_PASSWORD").unwrap();
    assert!(secret.secret && secret.value.is_empty());

    let volumes = &config.volumes;
    assert_eq!(volumes.len(), 1);
    assert_eq!(volumes[0].mount, "/var/www/html");
    assert_eq!(config.health.path, "/wp-login.php");
    sound(&h);

    // A new password reaches every variable it is in.
    let before = password.clone();
    run(
        &h,
        Cmd::RotatePassword {
            name: "blog-db".into(),
        },
    )
    .unwrap();
    h.wait(60);
    let after = given(&h, "blog");
    assert_ne!(after["WORDPRESS_DB_PASSWORD"], before);
    assert!(after["DATABASE_URL"].contains(&after["WORDPRESS_DB_PASSWORD"]));
}

#[test]
fn an_app_gets_secrets_of_its_own_and_its_own_address() {
    let (mut h, _) = installation("market-secrets");
    for name in ["one", "two"] {
        install(&h, "grafana", name).unwrap();
        h.wait(20);
    }
    let (one, two) = (given(&h, "one"), given(&h, "two"));
    const PASSWORD: &str = "GF_SECURITY_ADMIN_PASSWORD";
    assert_eq!(one[PASSWORD].len(), 32);
    assert_ne!(one[PASSWORD], two[PASSWORD]);
    assert!(
        one["GF_SERVER_ROOT_URL"].starts_with("http://one."),
        "{one:?}"
    );
    // The secret is in no state that goes out.
    let sent = serde_json::to_string(&h.world.data()).unwrap();
    assert!(!sent.contains(&one[PASSWORD]));
}

#[test]
fn every_entry_that_is_an_app_can_be_installed() {
    let (mut h, _) = installation("market-every");
    for item in &ITEMS {
        let Gives::App(recipe) = item.gives else {
            let refused = install(&h, item.id, "it").unwrap_err();
            assert_eq!(refused.why, Why::Invalid, "{}", item.id);
            continue;
        };
        install(&h, item.id, item.id).unwrap();
        h.wait(40);
        let data = h.world.data();
        assert_eq!(data.app(item.id).unwrap().live, Some(1), "{}", item.id);
        let env = given(&h, item.id);
        for (name, value) in recipe.variables {
            let is = env
                .get(*name)
                .unwrap_or_else(|| panic!("{}: {name}", item.id));
            match value {
                Value::Is(value) => assert_eq!(is, value),
                Value::Of(Part::Port) => assert!(is.parse::<u16>().is_ok()),
                _ => assert!(!is.is_empty(), "{}: {name}", item.id),
            }
        }
        // Room for the next one.
        h.world
            .ask(apps::Cmd::Delete {
                app: item.id.into(),
            })
            .unwrap();
        if recipe.database.is_some() {
            let delete = Cmd::Delete {
                name: format!("{}-db", item.id),
                apps_may_break: true,
            };
            run(&h, delete).unwrap();
        }
        h.wait(5);
    }
}

#[test]
fn what_is_refused_leaves_nothing_behind() {
    let (mut h, _) = installation("market-refused");
    let nothing = |h: &Harness<Sim>| {
        let data = h.world.data();
        assert!(data.apps.is_empty() && data.databases.list.is_empty());
        assert!(data.config.apps.is_empty() && data.config.deleted_volumes.is_empty());
    };
    let refused = install(&h, "nonesuch", "blog").unwrap_err();
    assert_eq!(refused.why, Why::Missing);
    let refused = install(&h, "wordpress", "My Blog").unwrap_err();
    assert_eq!(refused.why, Why::Invalid);
    // The database's name has no room.
    let refused = install(&h, "wordpress", &"a".repeat(29)).unwrap_err();
    assert!(
        refused.message.contains("Its database would be called"),
        "{}",
        refused.message
    );
    nothing(&h);

    // A rule about where images come from holds for these too.
    let only = system::Cmd::AddRegistry {
        address: "ghcr.io/acme".into(),
        user: String::new(),
        token: String::new(),
        expires: None,
    };
    h.world.ask(only).unwrap();
    let on = system::Cmd::SetRule {
        rule: Rule::AllowedRegistries,
        on: true,
    };
    h.world.ask(on).unwrap();
    let refused = install(&h, "wordpress", "blog").unwrap_err();
    assert!(
        refused.message.contains("not from a registry listed"),
        "{}",
        refused.message
    );
    nothing(&h);
    let off = system::Cmd::SetRule {
        rule: Rule::AllowedRegistries,
        on: false,
    };
    h.world.ask(off).unwrap();

    install(&h, "wordpress", "blog").unwrap();
    let refused = install(&h, "ghost", "blog").unwrap_err();
    assert_eq!(refused.why, Why::Conflict);
    h.wait(1);
    assert_eq!(h.world.data().apps.len(), 1);
    assert!(item("wordpress").is_some());
}

#[test]
fn a_program_that_locks_its_files_is_deployed_again_without_two_copies() {
    let (mut h, _) = installation("market-alone");
    install(&h, "gitea", "gitea").unwrap();
    h.wait(40);
    let start = havn_ui_contract::data::deploys::Cmd::Start {
        app: "gitea".into(),
        source: "image gitea/gitea:next".into(),
        anyway: false,
    };
    h.world.ask(start).unwrap();
    for _ in 0..20 {
        h.wait(1);
        let found = h.world.mock.labelled("havn.app", "gitea");
        assert!(found.len() < 2, "two have the volume open");
    }
    let data = h.world.data();
    assert_eq!(data.app("gitea").unwrap().live, Some(2));
}

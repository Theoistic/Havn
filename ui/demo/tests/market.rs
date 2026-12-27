//! The marketplace: finding something and installing it.

#![allow(clippy::unwrap_used)]

use havn_ui_core::Route;
use havn_ui_core::data::databases::Kind;
use havn_ui_core::data::deploys::DeployState;
use havn_ui_core::data::market::{Category, Gives, ITEMS};
use havn_ui_core::route::AppTab;
use havn_ui_demo::{Harness, World};

fn sound(h: &Harness) {
    let problems = h.problems();
    assert!(problems.is_empty(), "{problems:?}\n{}", h.text());
}

#[test]
fn it_is_reached_from_apps_databases_and_storage() {
    for (from, to) in [
        (Route::Apps, Route::Market(None)),
        (Route::Databases, Route::Market(Some(Category::Databases))),
        (
            Route::DatabaseNew(None),
            Route::Market(Some(Category::Databases)),
        ),
        (Route::Storage, Route::Market(Some(Category::Files))),
    ] {
        let mut h = Harness::at(from);
        h.press("Marketplace");
        assert_eq!(h.ui.route, to);
        sound(&h);
    }
}

#[test]
fn searching_narrows_what_is_shown() {
    let mut h = Harness::at(Route::Market(None));
    assert!(h.sees("WordPress") && h.sees("PostgreSQL"));
    h.type_into("Search", "spreadsheet");
    assert!(h.sees("NocoDB") && !h.sees("WordPress"), "{}", h.text());
    h.type_into("Search", "nothing like it");
    assert!(h.sees("Nothing here has to do with that"));
    sound(&h);
}

#[test]
fn a_database_of_the_kind_that_was_picked_is_made() {
    let mut h = Harness::at(Route::DatabaseNew(Some(Kind::Redis)));
    h.type_into("Name", "cache")
        .press("Create database")
        .wait(2);
    let data = &h.world.data;
    assert_eq!(data.databases.get("cache").unwrap().kind, Kind::Redis);
}

#[test]
fn installing_makes_the_database_first_and_then_the_app_runs() {
    let mut h = Harness::at(Route::MarketItem("wordpress".into()));
    h.type_into("Name", "Blog")
        .press("Install WordPress")
        .wait(1);
    assert_eq!(h.ui.route, Route::app("blog"));
    let deploy = h.world.data.active_deploy("blog").unwrap();
    assert_eq!(deploy.state, DeployState::Queued);
    assert!(h.sees("which is being created"), "{}", h.text());
    sound(&h);

    h.wait(90);
    let app = h.world.data.app("blog").unwrap();
    assert_eq!(app.live, Some(1));
    assert_eq!(app.releases.len(), 1);
    let config = h.world.data.config.get("blog");
    let host = config.variable("WORDPRESS_DB_HOST").unwrap();
    assert_eq!(host.value, "blog-db.db.havn.internal:3306");
    assert!(h.sees("WordPress, from the marketplace"), "{}", h.text());
    sound(&h);

    // Its entry says that it is there.
    h.open(Route::Market(None));
    assert!(h.sees("Installed as"), "{}", h.text());
}

#[test]
fn a_name_that_is_taken_is_said_beside_it_and_nothing_is_sent() {
    let mut h = Harness::at(Route::MarketItem("grafana".into()));
    h.type_into("Name", "shop");
    assert!(
        h.sees("There is already an app called shop."),
        "{}",
        h.text()
    );
    h.press("Install Grafana");
    assert!(h.sent().is_empty());
}

#[test]
fn every_entry_has_a_page_on_a_full_installation_and_on_a_new_one() {
    for world in [World::seeded(), World::first_run()] {
        for item in &ITEMS {
            let route = Route::MarketItem(item.id.into());
            let h = Harness::with(world.clone(), route);
            sound(&h);
            if let Gives::App(recipe) = item.gives {
                assert!(h.sees(recipe.image) && h.sees(recipe.first), "{}", item.id);
            }
        }
    }
}

#[test]
fn a_program_that_locks_its_files_stops_before_its_next_release_starts() {
    let mut h = Harness::at(Route::MarketItem("gitea".into()));
    assert!(
        h.sees("Each one stops the running copy before it starts the new one."),
        "{}",
        h.text()
    );
    h.press("Install Gitea").wait(60);
    assert!(h.world.data.config.stops_first("gitea"));
    sound(&h);
    h.open(Route::App("gitea".into(), AppTab::Deploy));
    assert!(h.sees("Stops the current release, and then starts"));
    sound(&h);

    h.open(Route::MarketItem("grafana".into()))
        .press("Install Grafana")
        .wait(60);
    assert!(!h.world.data.config.stops_first("grafana"));
}

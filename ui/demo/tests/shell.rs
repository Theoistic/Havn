//! What holds on every screen: the connection, the session, search, and
//! the days when a server goes quiet.

#![allow(clippy::unwrap_used)]

use havn_ui_core::Route;
use havn_ui_core::data::Event;
use havn_ui_core::kit::{Effect, Part};
use havn_ui_demo::{Harness, Scenario, World};

#[test]
fn losing_the_connection_freezes_the_screen_and_switches_off_what_sends() {
    let mut h = Harness::at(Route::app("shop"));
    h.wait(3).happen(Scenario::ConnectionLost);
    assert!(h.sees("Connection lost"), "{}", h.text());
    assert!(h.sees("What you see is from 15:58:03"), "{}", h.text());

    let frame = h.frame();
    frame.walk(&mut |part| {
        if let Part::Button(button) = part {
            assert!(
                !(button.effect == Effect::Sends && button.is_enabled()),
                "{} can still be pressed",
                button.label
            );
        }
    });
    let before = h.text();
    h.wait(10);
    assert_eq!(
        h.ui.data.now,
        h.frame_time(),
        "the screen shows the last state, not a guess"
    );
    assert_eq!(
        before,
        h.text(),
        "nothing on screen moves while the connection is lost"
    );

    h.press("Try now").wait(1);
    assert!(!h.sees("Connection lost"));
    assert!(h.button("More").unwrap().is_enabled());
    assert!(h.problems().is_empty(), "{:?}", h.problems());
}

#[test]
fn a_page_older_than_the_server_says_to_reload_and_sends_nothing() {
    let mut h = Harness::at(Route::app("shop"));
    h.ui.apply(Event::Outdated);
    assert!(h.sees("Havn was updated. Reload the page."), "{}", h.text());
    assert!(!h.sees("Connection lost"), "{}", h.text());
    let more = h.button("More").unwrap();
    assert!(!more.is_enabled(), "nothing can be sent");

    // An answer the page can read brings it back.
    h.ui.apply(Event::LinkBack);
    assert!(!h.sees("Havn was updated"));
    assert!(h.button("More").unwrap().is_enabled());
}

#[test]
fn a_request_in_flight_when_the_connection_drops_is_answered_when_it_is_back() {
    let mut h = Harness::at(Route::app("shop"));
    h.press_in("web", "More");
    h.happen(Scenario::ConnectionLost).wait(5);
    assert_eq!(
        h.ui.pending.len(),
        1,
        "still waiting, not lost and not repeated"
    );
    h.happen(Scenario::ConnectionBack).wait(1);
    assert!(h.ui.pending.is_empty());
    assert_eq!(h.world.data.app("shop").unwrap().processes[0].replicas, 4);
}

#[test]
fn an_ended_session_asks_to_sign_in_and_keeps_what_was_typed() {
    let mut h = Harness::at(Route::Apps);
    h.press("New app").type_into("Name", "billing");
    h.happen(Scenario::SessionEnds);
    assert!(h.sees("Your session ended"));
    h.press("Sign in again").wait(1);
    assert!(!h.sees("Your session ended"));
    h.press("Create app").wait(1);
    assert_eq!(
        h.ui.route,
        Route::app("billing"),
        "the form was still filled in"
    );
}

#[test]
fn a_silent_server_is_unknown_never_down() {
    let mut h = Harness::new();
    h.happen(Scenario::NodeStopsReporting("tor-2".into()))
        .wait(8 * 60);
    let text = h.text();
    assert!(text.contains("tor-2 has not reported for 8 min"), "{text}");
    assert!(text.contains("unknown"));
    assert!(
        !text.to_lowercase().contains("down"),
        "a server that says nothing is not known to be down"
    );
    assert!(text.contains("2 of 3"), "{text}");
    assert!(h.problems().is_empty(), "{:?}", h.problems());

    // Apps with a replica elsewhere keep answering; one that ran only there is unknown.
    h.open(Route::Apps);
    let text = h.text();
    assert!(
        text.contains("Unknown"),
        "reports ran only on tor-2: {text}"
    );

    h.happen(Scenario::NodeReturns("tor-2".into())).wait(2);
    assert!(!h.sees("has not reported"));
}

#[test]
fn search_finds_things_by_name_and_says_what_it_does_not_cover() {
    let mut h = Harness::new();
    h.press("Search or jump to").type_into("Search", "booking");
    assert!(h.sees("booking-api"));
    h.type_into("Search", "zzz");
    assert!(h.sees("Nothing called \"zzz\""));
    assert!(h.sees("does not read log lines"));
    h.type_into("Search", "tor-2").press("tor-2");
    assert_eq!(h.ui.route, Route::Node("tor-2".into()));
    assert!(
        h.frame().palette.is_none(),
        "search closes once something is opened"
    );
}

#[test]
fn a_fresh_installation_shows_the_way_to_a_first_app() {
    let mut h = Harness::with(World::first_run(), Route::Fleet);
    assert!(h.sees("Welcome to Havn"));
    assert!(h.sees("Store a copy of the encryption key somewhere else"));
    assert!(h.problems().is_empty(), "{:?}", h.problems());
    h.press("Review key backup")
        .press("I have stored a copy elsewhere")
        .wait(1);
    h.open(Route::Fleet);
    assert!(h.sees("Encryption key backup confirmed"));
    assert!(h.button("Review key backup").is_none());
    h.press("Go to apps");
    assert!(h.sees("No apps yet"));
    assert!(h.problems().is_empty(), "{:?}", h.problems());
    h.press("New app");
    assert!(h.button("Create app").is_some());
    assert!(!h.sees("No apps yet"));
}

#[test]
fn a_long_list_comes_in_pieces_and_says_so() {
    let mut h = Harness::new();
    h.happen(Scenario::ManyContainers).wait(2);
    assert!(h.sees("Showing 200 of 12"), "{}", h.text());
    h.press("Show 200 more");
    assert!(h.sees("Showing 400 of 12"));
    h.type_into("Filter", "docs");
    assert!(
        !h.sees("Showing"),
        "a filter searches everything, and the result is short"
    );
    assert!(h.sees("docs-web-r22-0"));
}

#[test]
fn an_address_that_names_nothing_says_so() {
    for path in [
        "/nope",
        "/apps/ghost",
        "/nodes/ghost",
        "/apps/shop/deploys/999",
    ] {
        let h = Harness::at(Route::parse(path));
        assert!(
            h.frame().page.missing || h.sees("Not built yet"),
            "{path}: {}",
            h.text()
        );
    }
}

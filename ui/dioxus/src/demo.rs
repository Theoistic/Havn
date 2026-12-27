//! The demo panel: a corner of the screen that is not part of Havn.
//!
//! It is there only when the UI runs on the simulated cluster, never in
//! front of a Havn server. It makes things happen in the simulation (a
//! server goes quiet, a deploy fails), changes how fast its clock runs, and
//! starts it over.

use dioxus::prelude::*;
use havn_ui_demo::{Scenario, World};

use crate::runtime::{Runtime, Speed};

#[component]
pub fn DemoPanel(runtime: Signal<Runtime>) -> Element {
    // Whether the panel is open is about the panel, not about Havn.
    let mut open = use_signal(|| false);
    let speed = runtime.read().speed;
    let Some(clock) = runtime
        .read()
        .world()
        .map(|world| world.data.session.clock.time_s(world.now()))
    else {
        // A server stands behind the UI: there is nothing to simulate.
        return rsx! {};
    };

    rsx! {
        aside { class: "demo", aria_label: "Demo controls, not part of Havn",
            if open() {
                div { class: "demo-panel",
                    div { class: "demo-head",
                        strong { "Demo controls" }
                        span { "Not part of Havn. Nothing here is real: the cluster is simulated in your browser." }
                    }
                    div { class: "demo-section",
                        span { class: "demo-label", "Cluster time: {clock}" }
                        div { class: "demo-row", role: "group", aria_label: "Speed of time",
                            for choice in Speed::ALL {
                                button {
                                    class: "demo-btn",
                                    r#type: "button",
                                    aria_pressed: if choice == speed { "true" } else { "false" },
                                    onclick: move |_| runtime.write().speed = choice,
                                    "{choice.label()}"
                                }
                            }
                        }
                        if speed == Speed::Paused {
                            span { class: "demo-note", "While paused nothing happens, and requests are not answered." }
                        }
                    }
                    div { class: "demo-section",
                        span { class: "demo-label", "Make something happen" }
                        div { class: "demo-list",
                            for (label , scenario) in Scenario::menu() {
                                button {
                                    class: "demo-btn",
                                    r#type: "button",
                                    onclick: move |_| runtime.write().happen(scenario.clone()),
                                    "{label}"
                                }
                            }
                        }
                    }
                    div { class: "demo-section",
                        span { class: "demo-label", "Start over" }
                        div { class: "demo-row",
                            button {
                                class: "demo-btn",
                                r#type: "button",
                                onclick: move |_| runtime.write().start_over(World::seeded()),
                                "With the seeded cluster"
                            }
                            button {
                                class: "demo-btn",
                                r#type: "button",
                                onclick: move |_| runtime.write().start_over(World::first_run()),
                                "As a first run"
                            }
                        }
                    }
                }
            }
            button {
                class: "demo-open",
                r#type: "button",
                aria_expanded: if open() { "true" } else { "false" },
                onclick: move |_| open.toggle(),
                "Demo"
            }
        }
    }
}

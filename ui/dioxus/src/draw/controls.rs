//! The things a person presses, types into and reads at a glance.

use dioxus::prelude::*;
use havn_ui_core::Action;
use havn_ui_core::kit::{
    Button, Chip, Choice, ChoiceOption, Empty, Field, FieldKind, Form, Look, Meter, Notice, Ready,
    Spark, Stepper, Switch,
};

use super::{Send, text, tone};

const fn look(look: Look) -> &'static str {
    match look {
        Look::Plain => "plain",
        Look::Primary => "primary",
        Look::Danger => "danger",
        Look::Quiet => "quiet",
    }
}

/// Why a button cannot be pressed, if it says.
fn reason(button: &Button) -> Option<&str> {
    match &button.ready {
        Ready::No(reason) if !reason.trim().is_empty() => Some(reason),
        _ => None,
    }
}

/// A button. One that opens a place is a link, so it can be opened in a
/// new tab; one that is switched off shows why right under it.
pub(crate) fn button(button: &Button, on: Send) -> Element {
    rsx! {
        span { class: "control",
            {bare_button(button, "btn", &button.label, on)}
            if let Some(reason) = reason(button) {
                span { class: "why", "{reason}" }
            }
        }
    }
}

/// What can be done to one row of a table. A row stays one line high:
/// a single action is a button whose reason, when it is switched off, is
/// its tooltip; several are behind one "Actions" button, in a menu that
/// writes each reason under its action.
///
/// `id` names the menu on the page, so it must differ between rows.
pub(crate) fn row_actions(buttons: &[Button], id: &str, on: Send) -> Element {
    match buttons {
        [] => rsx! {},
        [only] => rsx! {
            span {
                class: "row-action",
                title: reason(only).map(str::to_owned),
                {bare_button(only, "btn", &only.label, on)}
                if let Some(reason) = reason(only) {
                    span { class: "sr-only", "{reason}" }
                }
            }
        },
        several => {
            let busy = several.iter().any(|button| button.busy);
            rsx! {
                span { class: "row-menu",
                    button {
                        class: "btn row-menu-open",
                        r#type: "button",
                        "popovertarget": "{id}",
                        aria_haspopup: "menu",
                        aria_busy: if busy { "true" },
                        "Actions"
                        span { class: "row-menu-mark", aria_hidden: "true" }
                    }
                    div {
                        class: "row-menu-list",
                        id: "{id}",
                        "popover": "auto",
                        role: "menu",
                        // Choosing an action closes the menu. One that is
                        // switched off takes no click, so its reason stays
                        // readable.
                        onclick: {
                            let close = format!("document.getElementById('{id}')?.hidePopover?.()");
                            move |_| {
                                document::eval(&close);
                            }
                        },
                        for button in several.iter() {
                            div { class: "row-menu-item", role: "none",
                                {bare_button(button, "row-menu-btn", &button.label, on)}
                                if let Some(reason) = reason(button) {
                                    span { class: "why", "{reason}" }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// The button alone, without its reason, showing `face` on it.
fn bare_button(button: &Button, class: &str, face: &str, on: Send) -> Element {
    let enabled = button.is_enabled();
    let look = look(button.look);
    match &button.action {
        Action::Go(route) if enabled => {
            let path = route.path();
            let route = route.clone();
            rsx! {
                a {
                    class: "{class}",
                    href: "{path}",
                    "data-look": look,
                    onclick: move |event| text::follow(&event, &route, on),
                    "{face}"
                }
            }
        }
        Action::Go(_) => rsx! {
            span { class: "{class}", "data-look": look, aria_disabled: "true", "{face}" }
        },
        action => {
            let action = action.clone();
            rsx! {
                button {
                    class: "{class}",
                    r#type: "button",
                    "data-look": look,
                    disabled: !enabled,
                    aria_busy: if button.busy { "true" },
                    aria_label: if face != button.label { "{button.label}" },
                    title: if face != button.label { "{button.label}" },
                    onclick: move |_| on.call(action.clone()),
                    "{face}"
                    if button.busy {
                        span { class: "working", aria_hidden: "true" }
                    }
                }
            }
        }
    }
}

/// The button a form is sent with. Pressing it, or Enter in a field, sends
/// the form; the form forwards the action, and says under its buttons why
/// one of them is switched off.
fn submit(button: &Button) -> Element {
    rsx! {
        button {
            class: "btn",
            r#type: "submit",
            "data-look": look(button.look),
            disabled: !button.is_enabled(),
            aria_busy: if button.busy { "true" },
            "{button.label}"
            if button.busy {
                span { class: "working", aria_hidden: "true" }
            }
        }
    }
}

pub(crate) fn chip(chip: &Chip) -> Element {
    rsx! {
        span { class: "chip", "data-tone": tone(chip.tone), "{chip.label}" }
    }
}

pub(crate) fn notice(notice: &Notice, on: Send) -> Element {
    rsx! {
        div { class: "notice", "data-tone": tone(notice.tone),
            div { class: "notice-text", {text::text(&notice.text, on)} }
            if !notice.actions.is_empty() {
                div { class: "notice-actions",
                    for action in notice.actions.iter() {
                        {button(action, on)}
                    }
                }
            }
        }
    }
}

pub(crate) fn empty(empty: &Empty, on: Send) -> Element {
    rsx! {
        div { class: "empty",
            div { class: "empty-title", "{empty.title}" }
            p { class: "empty-text", {text::text(&empty.text, on)} }
            if let Some(action) = &empty.action {
                {button(action, on)}
            }
        }
    }
}

/// A place to type or choose. `focus` puts the cursor in it when it
/// appears, for the one field a person opened something to type into.
pub(crate) fn field(field: &Field, on: Send, focus: bool) -> Element {
    let to = field.on_input;
    let blocked = match &field.ready {
        Ready::Yes => None,
        Ready::No(reason) => Some(reason.as_str()),
    };
    let disabled = blocked.is_some();
    let invalid = field.error.is_some();
    let mounted = move |element: MountedEvent| async move {
        if focus {
            // Without focus the field still works, only less well.
            let _ = element.set_focus(true).await;
        }
    };

    let control = match &field.kind {
        FieldKind::Select(options) => rsx! {
            select {
                class: "input",
                disabled,
                aria_invalid: if invalid { "true" },
                onmounted: mounted,
                onchange: move |event| on.call(to(event.value())),
                for (value , label) in options.iter() {
                    option { value: "{value}", selected: *value == field.value, "{label}" }
                }
            }
        },
        FieldKind::Area => rsx! {
            textarea {
                class: "input area",
                rows: "6",
                value: "{field.value}",
                placeholder: "{field.placeholder}",
                disabled,
                aria_invalid: if invalid { "true" },
                onmounted: mounted,
                oninput: move |event| on.call(to(event.value())),
            }
        },
        FieldKind::Check => rsx! {
            input {
                class: "check",
                r#type: "checkbox",
                checked: field.value == "true",
                disabled,
                onmounted: mounted,
                onchange: move |event| on.call(to(event.checked().to_string())),
            }
        },
        FieldKind::Range { min, max } => rsx! {
            input {
                class: "range",
                r#type: "range",
                min: "{min}",
                max: "{max}",
                value: "{field.value}",
                disabled,
                onmounted: mounted,
                oninput: move |event| on.call(to(event.value())),
            }
        },
        kind => {
            let kind = match kind {
                FieldKind::Secret => "password",
                FieldKind::Number => "number",
                FieldKind::Search => "search",
                FieldKind::DateTime => "datetime-local",
                _ => "text",
            };
            rsx! {
                input {
                    class: "input",
                    r#type: kind,
                    value: "{field.value}",
                    placeholder: "{field.placeholder}",
                    autocomplete: "off",
                    spellcheck: "false",
                    disabled,
                    aria_invalid: if invalid { "true" },
                    onmounted: mounted,
                    oninput: move |event| on.call(to(event.value())),
                }
            }
        }
    };

    let tick_box = field.kind == FieldKind::Check;
    rsx! {
        label { class: "field", "data-kind": if tick_box { "check" },
            if tick_box {
                span { class: "field-check",
                    {control}
                    span { class: "field-label", "{field.label}" }
                }
            } else {
                span { class: "field-label", "{field.label}" }
                {control}
            }
            if let Some(error) = &field.error {
                span { class: "field-error", role: "alert", "{error}" }
            }
            if let Some(help) = &field.help {
                span { class: "field-help", "{help}" }
            }
            if let Some(reason) = blocked {
                span { class: "why", "{reason}" }
            }
        }
    }
}

/// Fields sent together. Enter in any of them presses the submit button.
pub(crate) fn form(form: &Form, on: Send) -> Element {
    let send = form.submit.clone();
    rsx! {
        form {
            class: "form",
            onsubmit: move |event| {
                event.prevent_default();
                if send.is_enabled() {
                    on.call(send.action.clone());
                }
            },
            for entry in form.fields.iter() {
                {field(entry, on, false)}
            }
            // The buttons share one line, level with the fields; what
            // keeps one switched off is written once, under the line.
            div { class: "form-actions",
                div { class: "form-buttons",
                    {submit(&form.submit)}
                    if let Some(cancel) = &form.cancel {
                        {bare_button(cancel, "btn", &cancel.label, on)}
                    }
                }
                for why in reasons(std::iter::once(&form.submit).chain(form.cancel.as_ref())) {
                    span { class: "why", "{why}" }
                }
            }
            if let Some(note) = &form.note {
                p { class: "form-note", {text::text(note, on)} }
            }
        }
    }
}

/// One of several, side by side. The one that is on is pressed in.
pub(crate) fn choice(choice: &Choice, on: Send) -> Element {
    rsx! {
        div { class: "choice",
            span { class: "choice-label", "{choice.label}" }
            div { class: "choice-options", role: "group", aria_label: "{choice.label}",
                for option in choice.options.iter() {
                    {choice_option(option, on)}
                }
            }
            // Options switched off for the same reason say it once.
            for why in reasons(choice.options.iter().map(|option| &option.button)) {
                span { class: "why", "{why}" }
            }
        }
    }
}

fn choice_option(option: &ChoiceOption, on: Send) -> Element {
    let action = option.button.action.clone();
    rsx! {
        button {
            class: "choice-option",
            r#type: "button",
            aria_pressed: if option.on { "true" } else { "false" },
            disabled: !option.button.is_enabled(),
            title: reason(&option.button).map(str::to_owned),
            onclick: move |_| on.call(action.clone()),
            "{option.button.label}"
        }
    }
}

/// The different reasons a group of buttons is switched off, each once.
fn reasons<'a>(buttons: impl Iterator<Item = &'a Button>) -> Vec<&'a str> {
    let mut found: Vec<&str> = Vec::new();
    for why in buttons.filter_map(reason) {
        if !found.contains(&why) {
            found.push(why);
        }
    }
    found
}

/// An on/off setting: its name and what it means on the left, the switch
/// on the right.
pub(crate) fn switch(switch: &Switch, on: Send) -> Element {
    let action = switch.button.action.clone();
    rsx! {
        div { class: "switch",
            div { class: "switch-text",
                span { class: "switch-label", "{switch.button.label}" }
                if let Some(note) = &switch.note {
                    span { class: "switch-note", {text::text(note, on)} }
                }
                if let Some(why) = reason(&switch.button) {
                    span { class: "why", "{why}" }
                }
            }
            button {
                class: "toggle",
                r#type: "button",
                role: "switch",
                aria_checked: if switch.on { "true" } else { "false" },
                aria_label: "{switch.button.label}",
                aria_busy: if switch.button.busy { "true" },
                disabled: !switch.button.is_enabled(),
                onclick: move |_| on.call(action.clone()),
                span { class: "toggle-knob", aria_hidden: "true" }
                span { class: "toggle-word",
                    if switch.on {
                        "On"
                    } else {
                        "Off"
                    }
                }
            }
        }
    }
}

/// A number with a button on either side.
pub(crate) fn stepper(stepper: &Stepper, on: Send) -> Element {
    rsx! {
        div { class: "stepper-box",
            div { class: "stepper",
                {bare_button(&stepper.less, "stepper-btn", "−", on)}
                span { class: "stepper-value", "{stepper.value}" }
                {bare_button(&stepper.more, "stepper-btn", "+", on)}
            }
            for why in reasons([&stepper.less, &stepper.more].into_iter()) {
                span { class: "why", "{why}" }
            }
        }
    }
}

/// A share of something as a bar. Past the limit the bar is simply full.
pub(crate) fn meter(meter: &Meter) -> Element {
    let share = if meter.ratio.is_finite() {
        meter.ratio.clamp(0.0, 1.0) * 100.0
    } else {
        0.0
    };
    rsx! {
        div { class: "meter", "data-tone": tone(meter.tone),
            div {
                class: "meter-track",
                role: "meter",
                aria_label: "{meter.label}",
                aria_valuemin: "0",
                aria_valuemax: "100",
                aria_valuenow: "{share:.0}",
                div { class: "meter-fill", width: "{share:.1}%" }
            }
            span { class: "meter-label",
                "{meter.label}"
                span { class: "meter-percent", aria_hidden: "true", "{share:.0}%" }
            }
        }
    }
}

/// A small trend line. The geometry comes from `havn-ui-core`.
pub(crate) fn spark(spark: &Spark) -> Element {
    const WIDTH: f64 = 96.0;
    const HEIGHT: f64 = 22.0;

    match havn_ui_core::spark::path(&spark.values, WIDTH, HEIGHT, spark.ceiling) {
        Some(d) => rsx! {
            svg {
                class: "spark",
                "data-tone": tone(spark.tone),
                width: "{WIDTH}",
                height: "{HEIGHT}",
                view_box: "0 0 {WIDTH} {HEIGHT}",
                role: "img",
                "aria-label": "Trend",
                path { d }
            }
        },
        None => rsx! {
            span { class: "muted", {havn_ui_core::format::MISSING} }
        },
    }
}

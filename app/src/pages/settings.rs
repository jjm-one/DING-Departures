// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! The settings page and the stop editor: fields, toggles, saved stops and search.

use super::*;

pub(super) fn walk_input(
    language: Language,
    id: &str,
    value: Option<u16>,
    attribute: &str,
) -> Element {
    let input = E::new("input")
        .attr("type", "number")
        .attr("inputmode", "numeric")
        .attr("min", "0")
        .attr("max", &MAX_WALK.to_string())
        .attr("placeholder", "–")
        .attr(
            "aria-label",
            t(language, "Minuten zu Fuß", "Minutes on foot"),
        );
    let input = if attribute == "id" {
        input.attr("id", id)
    } else {
        input.attr(attribute, id)
    };
    let input = match value {
        Some(minutes) => input.attr("value", &minutes.to_string()),
        None => input,
    };
    E::new("label")
        .class("walk-input")
        .child(icon(icons::WALK))
        .child(input)
        .child(E::new("span").text("min"))
        .into()
}

/// How long the board shows "run" after the time to leave, for all stops.
pub(super) fn run_field(language: Language, minutes: u16) -> Element {
    E::new("label")
        .class("field")
        .child(
            E::new("span")
                .class("field-text")
                .child(E::new("span").text(t(language, "„Renn“ anzeigen", "Show \u{201c}run\u{201d}")))
                .child(E::new("small").text(t(
                    language,
                    "So viele Minuten nach der Losgeh-Zeit, danach „zu knapp“. 0: gleich „zu knapp“. Gilt für alle Haltestellen.",
                    "This many minutes after the time to leave, then \u{201c}too late\u{201d}. 0: straight to \u{201c}too late\u{201d}. Applies to all stops.",
                ))),
        )
        .child(
            E::new("span")
                .class("walk-input")
                .child(
                    E::new("input")
                        .attr("type", "number")
                        .attr("inputmode", "numeric")
                        .attr("min", "0")
                        .attr("max", &ding_departures::config::MAX_RUN_MINUTES.to_string())
                        .attr("id", "run-minutes")
                        .attr("value", &minutes.to_string()),
                )
                .child(E::new("span").text("min")),
        )
        .into()
}

/// The walking figure's lead, for all stops: a number field in the display
/// settings.
pub(super) fn walk_lead_field(language: Language, minutes: u16) -> Element {
    E::new("label")
        .class("field")
        .child(
            E::new("span")
                .class("field-text")
                .child(E::new("span").text(t(language, "Gehfigur", "Walking figure")))
                .child(E::new("small").text(t(
                    language,
                    "So viele Minuten vor dem Losgehen steht die Figur auf und geht los. Gilt für alle Haltestellen.",
                    "This many minutes before leaving, the seated figure gets up and walks. Applies to all stops.",
                ))),
        )
        .child(
            E::new("span")
                .class("walk-input")
                .child(
                    E::new("input")
                        .attr("type", "number")
                        .attr("inputmode", "numeric")
                        .attr("min", "0")
                        .attr(
                            "max",
                            &ding_departures::config::MAX_WALK_LEAD_MINUTES.to_string(),
                        )
                        .attr("id", "walk-lead")
                        .attr("value", &minutes.to_string()),
                )
                .child(E::new("span").text("min")),
        )
        .into()
}

pub(super) fn icon_button(
    action: &str,
    id: &str,
    path: &str,
    label: &str,
    disabled: bool,
) -> Element {
    let button = E::new("button")
        .class("icon-button")
        .attr("type", "button")
        .attr("data-action", action)
        .attr("data-id", id)
        .attr("aria-label", label)
        .attr("title", label)
        .child(icon(path));
    if disabled {
        button.attr("disabled", "")
    } else {
        button
    }
    .into()
}

/// A settings row with a label, an optional explanation and a control.
pub(super) fn field(label: &str, note: Option<&str>, control: impl Into<Element>) -> E {
    field_in("label", label, note, control)
}

/// A settings row in `tag`: `div` where the control brings its own label.
pub(super) fn field_in(
    tag: &str,
    label: &str,
    note: Option<&str>,
    control: impl Into<Element>,
) -> E {
    E::new(tag)
        .class("field")
        .child(
            E::new("span")
                .class("field-text")
                .child(E::new("span").text(label))
                .maybe(note.map(|note| E::new("small").text(note).into())),
        )
        .child(control)
}

pub(super) fn switch(attribute: &str, id: &str, checked: bool, disabled: bool) -> E {
    let input = E::new("input")
        .attr("type", "checkbox")
        .attr("role", "switch")
        .attr(attribute, id);
    let input = if checked {
        input.attr("checked", "")
    } else {
        input
    };
    if disabled {
        input.attr("disabled", "")
    } else {
        input
    }
}

/// Whether "too late" departures leave the board early; only with a walk.
pub(super) fn too_late_toggle(language: Language, stop: &SavedStop) -> Element {
    field(
        t(
            language,
            "„Zu knapp“ ausblenden",
            "Hide \u{201c}too late\u{201d}",
        ),
        Some(t(
            language,
            "Abfahrten, die du nicht mehr erreichst, verschwinden schon vor der Abfahrt.",
            "Departures you can no longer catch disappear before they leave.",
        )),
        switch(
            "data-too-late",
            &stop.id,
            stop.too_late == TooLate::Remove,
            stop.effective_walk_minutes().is_none(),
        )
        .attr("id", &format!("too-late-{}", stop.id)),
    )
    .into()
}

/// Shows or hides the "leave in" column while keeping the walking time saved.
pub(super) fn leave_in_toggle(language: Language, stop: &SavedStop) -> Element {
    field(
        t(
            language,
            "„Los in“ anzeigen",
            "Show \u{201c}leave in\u{201d}",
        ),
        Some(t(
            language,
            "Zeigt, wann du losgehen musst, statt wann die Bahn fährt.",
            "Shows when to leave instead of when the service departs.",
        )),
        switch(
            "data-leave-in",
            &stop.id,
            stop.show_leave_in.unwrap_or(true),
            false,
        ),
    )
    .into()
}

/// One line under a stop's name: its walk and its service filter.
/// The line under a saved stop's name: its town, walk and services.
pub fn stop_line(language: Language, stop: &SavedStop) -> String {
    match &stop.place {
        Some(place) if !place.is_empty() => format!("{place} · {}", stop_summary(language, stop)),
        _ => stop_summary(language, stop),
    }
}

pub(super) fn stop_summary(language: Language, stop: &SavedStop) -> String {
    let walk = match stop.effective_walk_minutes() {
        Some(minutes) => format!("{minutes} min {}", t(language, "zu Fuß", "on foot")),
        None => t(language, "ohne „Los in“", "no \u{201c}leave in\u{201d}").to_owned(),
    };
    let lines = match stop.lines.len() {
        0 => t(language, "alle Linien", "all services").to_owned(),
        1 => format!("1 {}", t(language, "Linie", "service")),
        count => format!("{count} {}", t(language, "Linien", "services")),
    };
    format!("{walk} · {lines}")
}

pub(super) fn picker_button(id: &str, action: &str, label: &str) -> E {
    E::new("button")
        .class("button")
        .attr("type", "button")
        .attr("data-action", action)
        .attr("data-id", id)
        .text(label)
}

/// Identifies a service or direction for the delegated settings handler.
pub(super) fn service_checkbox(
    stop: &SavedStop,
    line: &str,
    direction: Option<&str>,
    checked: bool,
) -> Element {
    let input = E::new("input")
        .attr("type", "checkbox")
        .attr(
            "id",
            &format!(
                "service-{}:{}:{}",
                crate::api::encode(&stop.id),
                crate::api::encode(line),
                direction.map_or_else(String::new, crate::api::encode)
            ),
        )
        .attr("data-service-stop", &stop.id)
        .attr("data-service-line", line);
    let input = if let Some(direction) = direction {
        input.attr("data-service-direction", direction)
    } else {
        input
    };
    let input = if checked {
        input.attr("checked", "")
    } else {
        input
    };
    E::new("label")
        .child(input)
        .text(direction.unwrap_or(line))
        .into()
}

/// Lists available services alongside selections retained in the stop settings.
pub fn service_options(app: &App, stop: &SavedStop) -> Vec<Element> {
    let language = app.settings.language;
    let state = app.stops.get(&stop.id);
    let mut catalog = state
        .and_then(|state| state.services.clone())
        .unwrap_or_default();
    for (line, directions) in &stop.lines {
        let known = catalog.entry(line.clone()).or_default();
        for direction in directions {
            if !known.contains(direction) {
                known.push(direction.clone());
            }
        }
    }
    let mut elements = vec![E::new("p").class("hint").text(t(language,
        "Ohne Auswahl werden alle Linien angezeigt. Wähle Richtungen, um eine Linie einzugrenzen.",
        "With nothing selected, all services are shown. Select directions to narrow a service.",
    )).into()];
    if state.is_some_and(|state| state.loading) {
        elements.push(
            E::new("p")
                .class("hint")
                .text(t(language, "Lädt …", "Loading …"))
                .into(),
        );
    } else if let Some(error) = state.and_then(|state| state.pull.error.as_deref()) {
        elements.push(E::new("p").class("hint error").text(error).into());
    } else if catalog.is_empty() && state.is_some_and(|state| state.services.is_some()) {
        elements.push(
            E::new("p")
                .class("hint")
                .text(t(
                    language,
                    "Zurzeit meldet DING keine Linien für diese Haltestelle.",
                    "DING currently reports no services for this stop.",
                ))
                .into(),
        );
    }
    let labels = ding_departures::model::sorted_lines(catalog.keys().cloned());
    for line in labels {
        let selected = stop.lines.get(&line);
        let directions = catalog.remove(&line).unwrap_or_default();
        let mut group = E::new("div").class("service-group").child(service_checkbox(
            stop,
            &line,
            None,
            selected.is_some(),
        ));
        if !directions.is_empty() {
            group = group.child(
                E::new("fieldset")
                    .class("service-directions")
                    .child(E::new("legend").text(t(
                        language,
                        "Richtungen (optional)",
                        "Directions (optional)",
                    )))
                    .children(directions.iter().map(|direction| {
                        service_checkbox(
                            stop,
                            &line,
                            Some(direction),
                            selected.is_some_and(|choices| choices.contains(direction)),
                        )
                    })),
            );
        }
        elements.push(group.into());
    }
    let fallback = E::new("label")
        .class("lines-field")
        .text(t(
            language,
            "Weitere Linien oder Muster hinzufügen",
            "Add other lines or patterns",
        ))
        .child(
            E::new("input")
                .attr("type", "text")
                .attr("id", &format!("extra-services-{}", stop.id))
                .attr("placeholder", "RE5, N*")
                .attr("autocomplete", "off"),
        );
    elements.push(
        E::new("div")
            .class("picker-actions")
            .child(picker_button(
                &stop.id,
                "services-refresh",
                t(language, "Linien aktualisieren", "Refresh services"),
            ))
            .maybe((!stop.lines.is_empty()).then(|| {
                picker_button(
                    &stop.id,
                    "services-clear",
                    t(language, "Alle Linien anzeigen", "Show all services"),
                )
                .into()
            }))
            .child(fallback)
            .child(picker_button(
                &stop.id,
                "services-add",
                t(language, "Hinzufügen", "Add"),
            ))
            .into(),
    );
    elements
}

/// Groups the lazy-loaded service controls in a disclosure for one stop.
pub(super) fn service_picker(app: &App, stop: &SavedStop) -> Element {
    E::new("details")
        .class("service-picker")
        .maybe_attr(app.open.contains(&format!("services:{}", stop.id)), "open")
        .child(
            E::new("summary")
                .attr("data-action", "services-open")
                .attr("data-id", &stop.id)
                .text(t(
                    app.settings.language,
                    "Linien und Richtungen",
                    "Services and directions",
                )),
        )
        .child(
            E::new("div")
                .attr("id", &format!("service-options-{}", stop.id))
                .children(service_options(app, stop)),
        )
        .into()
}

/// The chosen stops: one collapsible card each, its name and a summary on
/// top, its settings inside.
pub fn saved_stops(app: &App) -> Vec<Element> {
    let language = app.settings.language;
    let stops = &app.settings.stops;
    if stops.is_empty() {
        return vec![
            E::new("p")
                .class("hint")
                .text(t(
                    language,
                    "Noch keine Haltestelle gewählt. Füge unten eine hinzu.",
                    "No stop chosen yet. Add one below.",
                ))
                .into(),
        ];
    }
    stops
        .iter()
        .enumerate()
        .map(|(index, stop)| {
            let summary = E::new("summary")
                .attr("data-action", "stop-toggle")
                .attr("data-id", &stop.id)
                .child(
                    E::new("span")
                        .class("stop-title")
                        .child(
                            E::new("strong")
                                .children(
                                    stop.vehicles
                                        .iter()
                                        .filter_map(|vehicle| vehicle_icon(Some(*vehicle))),
                                )
                                .child(E::new("span").text(&stop.name)),
                        )
                        .child(
                            E::new("span")
                                .attr("id", &format!("stop-summary-{}", stop.id))
                                .text(&stop_line(language, stop)),
                        ),
                )
                .child(icon(icons::DOWN));
            let walk = field_in(
                "div",
                t(language, "Fußweg", "Walk"),
                Some(t(
                    language,
                    "Mit Puffer zum Einsteigen. Leer lassen: keine Spalte „Los in“.",
                    "With time to board. Leave empty for no \u{201c}leave in\u{201d} column.",
                )),
                walk_input(language, &stop.id, stop.walk_minutes, "data-walk"),
            );
            let actions = E::new("div")
                .class("stop-actions")
                .child(icon_button(
                    "up",
                    &stop.id,
                    icons::UP,
                    t(language, "Nach oben", "Move up"),
                    index == 0,
                ))
                .child(icon_button(
                    "down",
                    &stop.id,
                    icons::DOWN,
                    t(language, "Nach unten", "Move down"),
                    index + 1 == stops.len(),
                ))
                .child(
                    E::new("button")
                        .class("button danger")
                        .attr("type", "button")
                        .attr("data-action", "remove")
                        .attr("data-id", &stop.id)
                        .child(icon(icons::DELETE))
                        .child(E::new("span").text(t(language, "Entfernen", "Remove"))),
                );
            E::new("details")
                .class("stop-settings")
                .maybe_attr(app.open.contains(&format!("stop:{}", stop.id)), "open")
                .child(summary)
                .child(
                    E::new("div")
                        .class("stop-body")
                        .child(walk)
                        .child(leave_in_toggle(language, stop))
                        .child(too_late_toggle(language, stop))
                        .child(service_picker(app, stop))
                        .child(actions),
                )
                .into()
        })
        .collect()
}

/// The stop finder's results.
pub fn search_results(app: &App) -> Vec<Element> {
    let language = app.settings.language;
    let search = &app.search;
    if search.loading {
        return vec![
            E::new("p")
                .class("hint")
                .text(t(language, "Suche …", "Searching …"))
                .into(),
        ];
    }
    if let Some(error) = &search.error {
        return vec![
            E::new("p")
                .class("hint error")
                .text(&format!(
                    "{}: {error}",
                    t(language, "Suche fehlgeschlagen", "Search failed")
                ))
                .into(),
        ];
    }
    if search.query.chars().count() >= 2 && search.results.is_empty() {
        return vec![
            E::new("p")
                .class("hint")
                .text(t(language, "Keine Haltestelle gefunden.", "No stop found."))
                .into(),
        ];
    }
    let full = app.settings.stops.len() >= MAX_STOPS;
    search
        .results
        .iter()
        .enumerate()
        .map(|(index, found)| {
            let chosen = app.settings.stop(&found.id).is_some();
            let action: Element = if chosen {
                E::new("span")
                    .class("chosen")
                    .text(t(language, "Gewählt", "Chosen"))
                    .into()
            } else {
                let button = E::new("button")
                    .class("button")
                    .attr("type", "button")
                    .attr("data-action", "add")
                    .attr("data-index", &index.to_string())
                    .child(icon(icons::ADD))
                    .child(E::new("span").text(t(language, "Hinzufügen", "Add")));
                if full {
                    button.attr("disabled", "")
                } else {
                    button
                }
                .into()
            };
            E::new("div")
                .class("stop-row result")
                .child(
                    E::new("div")
                        .class("stop-title")
                        .child(
                            E::new("strong")
                                .children(
                                    found
                                        .vehicles
                                        .iter()
                                        .filter_map(|vehicle| vehicle_icon(Some(*vehicle))),
                                )
                                .child(E::new("span").text(&found.short)),
                        )
                        .maybe(
                            found
                                .place
                                .as_ref()
                                .map(|place| E::new("span").text(place).into()),
                        ),
                )
                .maybe(
                    (!chosen)
                        .then(|| walk_input(language, &format!("walk-new-{index}"), Some(5), "id")),
                )
                .child(action)
                .into()
        })
        .collect()
}

/// The settings: chosen stops, search, display.
/// One entry of the key to the leaves on the board.
fn leaf_key(drive: &str, label: &str) -> E {
    E::new("li")
        .class(drive)
        .child(icon(icons::LEAF))
        .child(E::new("span").text(label))
}

pub fn settings(app: &App) -> Element {
    let language = app.settings.language;
    let option = |value: &str, label: &str, selected: bool| -> Element {
        let option = E::new("option").attr("value", value).text(label);
        if selected {
            option.attr("selected", "")
        } else {
            option
        }
        .into()
    };
    let animations = E::new("input")
        .attr("type", "checkbox")
        .attr("id", "animations");
    let animations = if app.settings.animations {
        animations.attr("checked", "")
    } else {
        animations
    };
    E::new("main")
        .class("page narrow")
        .child(bar(language, t(language, "Einstellungen", "Settings"), true, None))
        .child(
            E::new("section")
                .class("card")
                .child(E::new("h2").text(t(language, "Deine Haltestellen", "Your stops")))
                .child(E::new("p").class("hint").text(t(
                    language,
                    "Tippe auf eine Haltestelle für Fußweg, Linien und Reihenfolge.",
                    "Tap a stop for its walk, services and order.",
                )))
                .child(E::new("div").class("stop-list").attr("id", "saved").children(saved_stops(app))),
        )
        .child(
            E::new("section")
                .class("card")
                .child(E::new("h2").text(t(language, "Haltestelle hinzufügen", "Add a stop")))
                .child(
                    E::new("form")
                        .class("search")
                        .attr("role", "search")
                        .child(icon(icons::SEARCH))
                        .child(
                            E::new("input")
                                .attr("type", "search")
                                .attr("id", "search")
                                .attr("autocomplete", "off")
                                .attr("enterkeyhint", "search")
                                .attr("maxlength", "60")
                                .attr("value", &app.search.query)
                                .attr(
                                    "placeholder",
                                    t(language, "Name, z. B. Ehinger Tor", "Name, e.g. Ehinger Tor"),
                                )
                                .attr("aria-label", t(language, "Haltestelle suchen", "Search for a stop")),
                        ),
                )
                .child(
                    E::new("div")
                        .class("stop-list")
                        .attr("id", "results")
                        .attr("aria-live", "polite")
                        .children(search_results(app)),
                ),
        )
        .child(
            E::new("section")
                .class("card")
                .child(E::new("h2").text(t(language, "Anzeige", "Display")))
                .child(
                    E::new("label")
                        .class("field")
                        .child(E::new("span").text(t(language, "Sprache", "Language")))
                        .child(
                            E::new("select")
                                .attr("id", "language")
                                .child(option("de", "Deutsch", language == Language::De))
                                .child(option("en", "English", language == Language::En)),
                        ),
                )
                .child(
                    E::new("label")
                        .class("field")
                        .child(
                            E::new("span")
                                .class("field-text")
                                .child(E::new("span").text(t(language, "Animationen", "Animations")))
                                .child(E::new("small").text(t(
                                    language,
                                    "An: Figuren sitzen, gehen und rennen, dringende Abfahrten leuchten rot, verpasste werden grau. Aus: die ruhige Tafel wie auf dem E-Paper-Display.",
                                    "On: figures sit, walk and run, urgent departures glow red, missed ones turn grey. Off: the still board, as on the e-paper panel.",
                                ))),
                        )
                        .child(animations),
                )
                .child(
                    E::new("div")
                        .class("field")
                        .child(
                            E::new("span")
                                .class("field-text")
                                .child(E::new("span").text(t(language, "Fahrzeug", "Vehicle")))
                                .child(E::new("small").text(t(
                                    language,
                                    "SWU-Fahrten zeigen die Fahrzeugnummer und ein Blatt für den Antrieb. Ohne Angaben bleibt das Feld leer.",
                                    "SWU trips show the vehicle number and a leaf for its drive. Without information the field stays empty.",
                                ))),
                        )
                        .child(
                            E::new("ul")
                                .class("leaf-key")
                                .child(leaf_key("electric", t(language, "elektrisch", "electric")))
                                .child(leaf_key("hybrid", "Hybrid"))
                                .child(leaf_key("combustion", t(language, "Verbrenner", "combustion"))),
                        ),
                )
                .child(walk_lead_field(language, app.settings.walk_lead()))
                .child(run_field(language, app.settings.run()))
                .maybe(app.reduced_motion.then(|| {
                    E::new("p")
                        .class("hint")
                        .text(t(
                            language,
                            "Dein System wünscht weniger Bewegung; deshalb waren Animationen beim ersten Öffnen aus.",
                            "Your system asks for reduced motion, so animations started off.",
                        ))
                        .into()
                })),
        )
        .child(footer(app))
        .into()
}

// ---------------------------------------------------------------------------
// Diagnostics

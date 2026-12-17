// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! The pages: overview, board, settings and diagnostics.

use crate::{
    App, Route,
    dom::{E, icon, window},
    now_ms,
    settings::{MAX_STOPS, MAX_WALK, SavedStop},
    t,
};
use chrono::{TimeDelta, Utc};
use ding_departures::{
    config::{Language, TooLate},
    icons,
    model::{Board, Departure, Source, Time, Vehicle, clock},
};
use serde_json::Value;
use web_sys::Element;

fn vehicle_icon(vehicle: Option<Vehicle>) -> Option<Element> {
    Some(icon(match vehicle? {
        Vehicle::Tram => icons::TRAM,
        Vehicle::Bus => icons::BUS,
        Vehicle::Train => icons::TRAIN,
    }))
}

fn bar(language: Language, title: &str, back: bool, extra: Option<Element>) -> Element {
    E::new("header")
        .class("bar")
        .maybe(back.then(|| {
            E::new("a")
                .class("back")
                .attr("href", "#/")
                .attr(
                    "aria-label",
                    t(language, "Zur Übersicht", "Back to overview"),
                )
                .child(icon(icons::BACK))
                .into()
        }))
        .maybe((!back).then(|| {
            E::new("img")
                .class("brand-logo")
                .attr("src", "/icons/icon.svg")
                .attr("width", "32")
                .attr("height", "32")
                .attr("alt", "")
                .into()
        }))
        .child(E::new("h1").text(title))
        .maybe(extra)
        .into()
}

/// The page title.
pub fn title(app: &App) -> String {
    let language = app.settings.language;
    let page = match &app.route {
        Route::Home => t(language, "Abfahrten", "Departures").to_owned(),
        Route::Board(id) => app
            .settings
            .stop(id)
            .map_or_else(|| id.clone(), SavedStop::title),
        Route::Settings => t(language, "Einstellungen", "Settings").to_owned(),
        Route::Debug => t(language, "Diagnose", "Diagnostics").to_owned(),
    };
    if matches!(&app.route, Route::Home) {
        "DING Departures".to_owned()
    } else {
        format!("{page} · DING Departures")
    }
}

// ---------------------------------------------------------------------------
// Overview

/// "+2" or "−1", with a real minus sign.
fn signed(minutes: i64) -> String {
    format!(
        "{}{}",
        if minutes > 0 { '+' } else { '\u{2212}' },
        minutes.unsigned_abs()
    )
}

/// Whether the stop removes `row` early because it reads "too late", as the
/// board does.
fn hidden(board: &Board, row: &Departure, now: Time) -> bool {
    board.too_late == TooLate::Remove
        && now < board.stale_at
        && board
            .walk_minutes
            .is_some_and(|walk| matches!(leave(row, now, walk, board.run_minutes), Leave::Late))
}

/// How a row reads in the "leave" column.
enum Leave {
    In(i64),
    Now,
    Run,
    Late,
}

/// As on the board: the minute count reaches 1, then "now" for the last
/// minute before leaving, "run" for the `run` minutes after, then "too late".
fn leave(row: &Departure, now: Time, walk: u16, run: u16) -> Leave {
    let left = (row.effective() - TimeDelta::minutes(i64::from(walk)) - now).num_seconds();
    match left {
        61.. => Leave::In((left + 59) / 60 - 1),
        1..=60 => Leave::Now,
        _ if left > -60 * i64::from(run) => Leave::Run,
        _ => Leave::Late,
    }
}

fn departure_item(
    language: Language,
    row: &Departure,
    walk: Option<u16>,
    run: u16,
    now: Time,
) -> Element {
    // Rounded like the board: early running reads at least "−1".
    let delay = row.delay_minutes();
    let (label, class) = if row.cancelled {
        (
            t(language, "fällt aus", "cancelled").to_owned(),
            "when urgent",
        )
    } else {
        match walk {
            Some(walk) => match leave(row, now, walk, run) {
                Leave::In(minutes @ 1..=2) => (
                    format!("{} {minutes} min", t(language, "Los in", "Leave in")),
                    "when urgent",
                ),
                Leave::In(minutes) => (
                    format!("{} {minutes} min", t(language, "Los in", "Leave in")),
                    "when",
                ),
                Leave::Now => (
                    t(language, "Jetzt los", "Leave now").to_owned(),
                    "when urgent strong",
                ),
                Leave::Run => (
                    t(language, "Renn!", "Run!").to_owned(),
                    "when urgent strong",
                ),
                Leave::Late => (t(language, "zu knapp", "too late").to_owned(), "when quiet"),
            },
            None => {
                let minutes = ((row.effective() - now).num_seconds() + 59) / 60;
                (format!("in {minutes} min"), "when")
            }
        }
    };
    // The row's state, for its background: soon, now, run or late.
    let state = match walk
        .filter(|_| !row.cancelled)
        .map(|walk| leave(row, now, walk, run))
    {
        Some(Leave::In(1..=2)) => "soon",
        Some(Leave::Now) => "now",
        Some(Leave::Run) => "run",
        Some(Leave::Late) => "late",
        _ if row.cancelled => "cancelled",
        _ => "",
    };
    E::new("li")
        .class(state)
        .child(
            E::new("span")
                .class("line")
                .maybe(vehicle_icon(row.vehicle))
                .child(E::new("span").text(&row.line)),
        )
        .child(E::new("span").class("destination").text(&row.destination))
        .child(
            E::new("span")
                .class("time")
                .text(&clock(row.planned_at))
                .maybe(match delay {
                    _ if row.cancelled => None,
                    Some(0) => None,
                    Some(minutes) => Some(
                        E::new("small")
                            .class(if minutes > 0 { "late" } else { "early" })
                            .text(&signed(minutes))
                            .into(),
                    ),
                    // Without live data nothing says the departure is on time.
                    None => Some(
                        E::new("small")
                            .class("planned")
                            .text(t(language, "laut Plan", "as scheduled"))
                            .into(),
                    ),
                }),
        )
        .child(E::new("span").class(class).text(&label))
        .into()
}

fn status_line(app: &App, id: &str) -> Element {
    let language = app.settings.language;
    let state = app.stops.get(id);
    let now = Utc::now();
    let shown = shown_board(app, id, now);
    let board = shown.as_deref();
    let (class, text) = match (state, board) {
        (_, Some(board)) if board.source == Source::Timetable => (
            "status error",
            format!(
                "{} · {} {}",
                t(language, "Offline-Fahrplan", "Offline timetable"),
                t(language, "Stand", "Updated"),
                board
                    .pull
                    .succeeded_at
                    .map(clock)
                    .unwrap_or_else(|| "–".into())
            ),
        ),
        (Some(state), _)
            if state.pull.consecutive_failures > 0
                && board.is_none_or(|board| now >= board.stale_at) =>
        {
            (
                "status error",
                format!(
                    "{}: {}",
                    t(language, "Keine aktuellen Daten", "No current data"),
                    state.pull.error.as_deref().unwrap_or("?")
                ),
            )
        }
        (_, Some(board)) if now >= board.stale_at => (
            "status error",
            format!(
                "{} · {} {}",
                t(language, "Daten veraltet", "Stale data"),
                t(language, "Stand", "Updated"),
                board.pull.succeeded_at.map(clock).unwrap_or_default()
            ),
        ),
        (_, Some(board)) => {
            let live = board
                .departures
                .iter()
                .any(|row| row.effective() > now && row.predicted_at.is_some());
            (
                "status",
                format!(
                    "{} · {} {}",
                    if live {
                        "Live"
                    } else {
                        t(language, "Fahrplan", "Schedule")
                    },
                    t(language, "Stand", "Updated"),
                    board.pull.succeeded_at.map(clock).unwrap_or_default()
                ),
            )
        }
        _ => ("status", t(language, "Lädt …", "Loading …").to_owned()),
    };
    E::new("p")
        .class(class)
        .maybe(class.ends_with("error").then(|| icon(icons::OFFLINE)))
        .text(&text)
        .into()
}

fn card(app: &App, stop: &SavedStop, index: usize) -> Element {
    let language = app.settings.language;
    let now = Utc::now();
    let shown = shown_board(app, &stop.id, now);
    let board: Option<&Board> = shown.as_deref();
    let rows: Vec<Element> = shown
        .as_deref()
        .map(|board| {
            board
                .departures
                .iter()
                .filter(|row| row.effective() > now)
                .filter(|row| !hidden(board, row, now))
                .take(4)
                .map(|row| {
                    departure_item(
                        language,
                        row,
                        stop.effective_walk_minutes(),
                        board.run_minutes,
                        now,
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    let empty = board.is_some() && rows.is_empty();
    let place = E::new("p").class("place").maybe(
        stop.place
            .as_ref()
            .map(|place| E::new("span").text(place).into()),
    );
    let place = match stop.effective_walk_minutes() {
        Some(minutes) => place.child(E::new("span").class("walk").child(icon(icons::WALK)).text(
            &format!("{minutes} {}", t(language, "min zu Fuß", "min walk")),
        )),
        None => place,
    };
    let card = E::new("a")
        .class("stop-card")
        .attr("href", &format!("#/stop/{}", crate::api::encode(&stop.id)))
        .child(
            E::new("div")
                .class("stop-head")
                .child(
                    E::new("span")
                        .class("roundel")
                        .attr("aria-hidden", "true")
                        .text("H"),
                )
                .child(
                    E::new("div")
                        .class("stop-title")
                        .child(E::new("h2").text(&stop.name))
                        .child(place),
                )
                .child(icon(icons::FORWARD)),
        )
        .child(E::new("ul").class("departures").children(rows))
        .maybe(empty.then(|| {
            E::new("p")
                .class("empty")
                .text(t(
                    language,
                    "Keine Abfahrten in nächster Zeit",
                    "No departures soon",
                ))
                .into()
        }))
        .child(status_line(app, &stop.id));
    crate::dom::style(&card.0, "--order", &index.to_string());
    card.into()
}

/// The stop cards of the overview.
pub fn home_cards(app: &App) -> Vec<Element> {
    app.settings
        .stops
        .iter()
        .enumerate()
        .map(|(index, stop)| card(app, stop, index))
        .collect()
}

/// The overview: one card per chosen stop.
pub fn home(app: &App) -> Element {
    let language = app.settings.language;
    let settings = E::new("a")
        .class("button")
        .attr("href", "#/settings")
        .child(icon(icons::SETTINGS))
        .child(E::new("span").text(t(language, "Einstellungen", "Settings")));
    let body: Element = if app.settings.stops.is_empty() {
        E::new("section")
            .class("welcome")
            .child(E::new("span").class("roundel large").attr("aria-hidden", "true").text("H"))
            .child(E::new("h2").text(t(language, "Noch keine Haltestellen", "No stops yet")))
            .child(E::new("p").text(t(
                language,
                "Wähle die Haltestellen, deren Abfahrten du sehen willst, und wie lange du zu Fuß dorthin brauchst.",
                "Choose the stops whose departures you want to see, and how long you walk there.",
            )))
            .child(
                E::new("a")
                    .class("button primary")
                    .attr("href", "#/settings")
                    .child(icon(icons::ADD))
                    .child(E::new("span").text(t(language, "Haltestelle hinzufügen", "Add a stop"))),
            )
            .into()
    } else {
        E::new("div")
            .class("stops")
            .attr("id", "stops")
            .children(home_cards(app))
            .into()
    };
    E::new("main")
        .class("page")
        .child(bar(
            language,
            "DING Departures",
            false,
            Some(settings.into()),
        ))
        .child(body)
        .child(footer(app))
        .into()
}

fn credits() -> Element {
    E::new("div")
        .class("credits")
        .child(
            E::new("a")
                .attr("href", "https://github.com/jjm-one/Ding-Departures")
                .text("GitHub-Repository"),
        )
        .text(&format!(
            " · {} · ",
            ding_departures::copyright_credit(Utc::now())
        ))
        .child(E::new("a").attr("href", "/license.txt").text("LGPLv3"))
        .text(" · ")
        .child(
            E::new("a").attr("href", "https://jjm.one/").child(
                E::new("img")
                    .attr("src", "/jjm-one-logo.svg")
                    .attr("alt", "jjm.one")
                    .attr("width", "18")
                    .attr("height", "18"),
            ),
        )
        .into()
}

fn footer(app: &App) -> Element {
    let language = app.settings.language;
    E::new("footer")
        .class("app-footer")
        .child(source_note(app))
        .child(
            E::new("a")
                .attr("href", "#/debug")
                .child(icon(icons::DIAGNOSTICS))
                .child(E::new("span").text(t(language, "Diagnose", "Diagnostics"))),
        )
        .child(
            E::new("span")
                .text(t(language, "Daten: ", "Data: "))
                .child(
                    E::new("a")
                        .attr("href", "https://www.ding.eu/")
                        .text("DING"),
                )
                .text(" & ")
                .child(
                    E::new("a")
                        .attr("href", "https://echtzeit.swu.de/")
                        .text("SWU"),
                )
                .text(t(
                    language,
                    " · Einstellungen bleiben in diesem Browser",
                    " · Settings stay in this browser",
                )),
        )
        .child(credits())
        .into()
}

// ---------------------------------------------------------------------------
// Board

/// The departures as text, for screen readers.
pub fn board_text(app: &App) -> Element {
    let language = app.settings.language;
    let Route::Board(id) = &app.route else {
        return E::new("div").into();
    };
    let now = Utc::now();
    let walk = app
        .settings
        .stop(id)
        .and_then(SavedStop::effective_walk_minutes);
    let rows: Vec<Element> = shown_board(app, id, now)
        .map(|board| {
            board
                .departures
                .iter()
                .filter(|row| row.effective() > now)
                .filter(|row| !hidden(&board, row, now))
                .take(8)
                .map(|row| departure_item(language, row, walk, board.run_minutes, now))
                .collect()
        })
        .unwrap_or_default();
    E::new("ul").children(rows).into()
}

fn control(action: &str, path: &str, label: &str) -> E {
    E::new("button")
        .class("icon-button")
        .attr("type", "button")
        .attr("data-action", action)
        .attr("aria-label", label)
        .attr("title", label)
        .child(icon(path))
}

/// The board shown for a stop at `now`: live, from the offline timetable,
/// or the last one, as on the canvas.
fn shown_board<'a>(app: &'a App, id: &str, now: Time) -> Option<std::borrow::Cow<'a, Board>> {
    let stop = app.settings.stop(id)?;
    let state = app.stops.get(id)?;
    state
        .shown(stop, app.settings.walk_lead(), app.settings.run(), now)
        .map(|board| match board {
            std::borrow::Cow::Borrowed(board) => board.as_shown(now),
            std::borrow::Cow::Owned(board) => std::borrow::Cow::Owned(board),
        })
}

/// Buttons to turn and pause the notice pages, shown with several pages.
fn notice_bar(language: Language) -> Element {
    E::new("div")
        .class("notice-controls")
        .attr("id", "notice-controls")
        .attr("role", "group")
        .attr("aria-label", t(language, "Meldungen", "Notices"))
        .attr("hidden", "")
        .child(control(
            "notice-previous",
            icons::PREVIOUS,
            t(language, "Vorherige Meldung (←)", "Previous notice (←)"),
        ))
        .child(
            control(
                "notice-pause",
                icons::PAUSE,
                t(
                    language,
                    "Meldungen anhalten (Leertaste)",
                    "Pause notices (space)",
                ),
            )
            .attr("id", "notice-pause")
            .attr("aria-pressed", "false"),
        )
        .child(control(
            "notice-next",
            icons::FORWARD,
            t(language, "Nächste Meldung (→)", "Next notice (→)"),
        ))
        .child(
            E::new("span")
                .class("notice-label")
                .attr("id", "notice-label")
                .attr("aria-live", "polite"),
        )
        .into()
}

/// Shows the notice controls for `page` of `pages`, paused or not.
pub fn notice_controls(language: Language, (page, pages, paused): (usize, usize, bool)) {
    let Some(bar) = crate::dom::by_id("notice-controls") else {
        return;
    };
    if pages < 2 {
        let _ = bar.set_attribute("hidden", "");
        return;
    }
    let _ = bar.remove_attribute("hidden");
    if let Some(label) = crate::dom::by_id("notice-label") {
        let state = if paused {
            t(language, " · angehalten", " · paused")
        } else {
            ""
        };
        label.set_text_content(Some(&format!(
            "{} {} {} {pages}{state}",
            t(language, "Meldung", "Notice"),
            page + 1,
            t(language, "von", "of"),
        )));
    }
    if let Some(button) = crate::dom::by_id("notice-pause") {
        let _ = button.set_attribute("aria-pressed", if paused { "true" } else { "false" });
        let label = if paused {
            t(
                language,
                "Meldungen weiterlaufen lassen (Leertaste)",
                "Resume notices (space)",
            )
        } else {
            t(
                language,
                "Meldungen anhalten (Leertaste)",
                "Pause notices (space)",
            )
        };
        let _ = button.set_attribute("aria-label", label);
        let _ = button.set_attribute("title", label);
        crate::dom::replace(
            &button,
            [icon(if paused { icons::PLAY } else { icons::PAUSE })],
        );
    }
}

/// Shown over a board scrolled to later departures: back to the next ones.
fn scroll_top(language: Language) -> Element {
    let label = t(
        language,
        "Zurück zu den nächsten Abfahrten (Pos1)",
        "Back to the next departures (Home)",
    );
    E::new("button")
        .class("scroll-top")
        .attr("type", "button")
        .attr("id", "scroll-top")
        .attr("data-action", "scroll-top")
        .attr("aria-label", label)
        .attr("title", label)
        .attr("hidden", "")
        .child(icon(icons::UP))
        .child(E::new("span").attr("id", "scroll-top-label"))
        .into()
}

/// Shows the "back to top" button while the board is scrolled.
pub fn update_scroll_top(language: Language, offset: usize) {
    let Some(button) = crate::dom::by_id("scroll-top") else {
        return;
    };
    if offset == 0 {
        let _ = button.set_attribute("hidden", "");
    } else {
        let _ = button.remove_attribute("hidden");
    }
    if let Some(label) = crate::dom::by_id("scroll-top-label") {
        label.set_text_content(Some(&format!(
            "+{offset} {}",
            t(language, "nach oben", "to top")
        )));
    }
}

/// A stop's board, full width.
pub fn board(app: &App, id: &str) -> Element {
    let language = app.settings.language;
    let Some(stop) = app.settings.stop(id) else {
        return E::new("main")
            .class("page")
            .child(bar(
                language,
                t(language, "Haltestelle", "Stop"),
                true,
                None,
            ))
            .child(
                E::new("section")
                    .class("welcome")
                    .child(E::new("h2").text(t(
                        language,
                        "Diese Haltestelle ist nicht gewählt",
                        "This stop is not chosen",
                    )))
                    .child(
                        E::new("a")
                            .class("button primary")
                            .attr("href", "#/settings")
                            .child(icon(icons::SETTINGS))
                            .child(E::new("span").text(t(
                                language,
                                "Zu den Einstellungen",
                                "Open settings",
                            ))),
                    ),
            )
            .into();
    };
    let fullscreen = E::new("button")
        .class("icon-button")
        .attr("type", "button")
        .attr("data-action", "fullscreen")
        .attr("aria-label", t(language, "Vollbild", "Full screen"))
        .attr("title", t(language, "Vollbild", "Full screen"))
        .child(icon(icons::FULLSCREEN));
    E::new("main")
        .class("page board-page")
        .child(bar(language, &stop.title(), true, Some(fullscreen.into())))
        .child(
            E::new("div")
                .class("board-frame")
                .attr("id", "board-frame")
                .child(
                    E::new("div")
                        .class("board-area")
                        .attr("id", "board-area")
                        .child(
                            E::new("canvas")
                                .attr("id", "board")
                                .attr("width", "800")
                                .attr("height", "480")
                                .attr("role", "img")
                                .attr(
                                    "aria-label",
                                    &format!(
                                        "{} {}",
                                        t(language, "Abfahrtstafel", "Departure board"),
                                        stop.title()
                                    ),
                                )
                                .attr("aria-describedby", "board-text"),
                        )
                        .child(scroll_top(language)),
                )
                .child(notice_bar(language)),
        )
        .child(
            E::new("div")
                .class("visually-hidden")
                .attr("id", "board-text")
                .attr("aria-live", "polite")
                .child(board_text(app)),
        )
        .child(source_note(app))
        .child(credits())
        .into()
}

// ---------------------------------------------------------------------------
// Settings

fn walk_input(language: Language, id: &str, value: Option<u16>, attribute: &str) -> Element {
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
fn run_field(language: Language, minutes: u16) -> Element {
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
fn walk_lead_field(language: Language, minutes: u16) -> Element {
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

fn icon_button(action: &str, id: &str, path: &str, label: &str, disabled: bool) -> Element {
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
fn field(label: &str, note: Option<&str>, control: impl Into<Element>) -> E {
    field_in("label", label, note, control)
}

/// A settings row in `tag`: `div` where the control brings its own label.
fn field_in(tag: &str, label: &str, note: Option<&str>, control: impl Into<Element>) -> E {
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

fn switch(attribute: &str, id: &str, checked: bool, disabled: bool) -> E {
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
fn too_late_toggle(language: Language, stop: &SavedStop) -> Element {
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
fn leave_in_toggle(language: Language, stop: &SavedStop) -> Element {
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

fn stop_summary(language: Language, stop: &SavedStop) -> String {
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

fn picker_button(id: &str, action: &str, label: &str) -> E {
    E::new("button")
        .class("button")
        .attr("type", "button")
        .attr("data-action", action)
        .attr("data-id", id)
        .text(label)
}

/// Identifies a service or direction for the delegated settings handler.
fn service_checkbox(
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
fn service_picker(app: &App, stop: &SavedStop) -> Element {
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

fn table(rows: Vec<(String, String, bool)>) -> Element {
    E::new("table")
        .children(rows.into_iter().map(|(name, value, bad)| {
            E::new("tr")
                .child(E::new("th").text(&name))
                .child(
                    E::new("td")
                        .class(if bad { "bad" } else { "" })
                        .text(&value),
                )
                .into()
        }))
        .into()
}

fn section(title: &str, rows: Vec<(String, String, bool)>) -> Element {
    E::new("section")
        .class("card")
        .child(E::new("h2").text(title))
        .child(table(rows))
        .into()
}

fn ago(language: Language, time: Option<Time>, now: Time) -> String {
    let Some(time) = time else {
        return "–".into();
    };
    let seconds = (now - time).num_seconds();
    let relative = match seconds {
        ..-5 => format!("{} {} s", t(language, "in", "in"), -seconds),
        -5..60 => t(language, "gerade eben", "just now").to_owned(),
        60..3600 => format!("{} {} min", t(language, "vor", ""), seconds / 60),
        _ => format!("{} {} h", t(language, "vor", ""), seconds / 3600),
    };
    let relative = relative.trim().to_owned();
    let relative = if language == Language::En && seconds >= 60 {
        format!("{relative} ago")
    } else {
        relative
    };
    format!("{} ({relative})", clock(time))
}

fn duration(seconds: u64) -> String {
    match seconds {
        0..120 => format!("{seconds} s"),
        120..7200 => format!("{} min", seconds / 60),
        7200..172_800 => format!("{} h {} min", seconds / 3600, seconds / 60 % 60),
        _ => format!("{} d {} h", seconds / 86400, seconds / 3600 % 24),
    }
}

fn number(value: &Value) -> String {
    match value {
        Value::Null => "–".into(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// A source state for people.
fn source_state_text(language: Language, state: &str) -> &'static str {
    match state {
        "up" => t(language, "erreichbar", "up"),
        "down" => t(language, "gestört", "down"),
        "no_live_data" => t(language, "ohne Live-Daten", "no live data"),
        _ => t(language, "noch unbekannt", "not known yet"),
    }
}

/// A small note in the footer while DING is down or SWU's real-time
/// information is missing for a stop in SWU's network shown on the page.
/// Stops outside SWU's network rely on DING alone and never get one.
fn source_note(app: &App) -> Element {
    E::new("p")
        .class("source-note")
        .attr("id", "source-status")
        .attr("aria-live", "polite")
        .children(source_status(app))
        .into()
}

/// The footer note's lines.
pub fn source_status(app: &App) -> Vec<Element> {
    let language = app.settings.language;
    let sources = crate::api::sources();
    let since = |since: &Option<Time>| {
        since.map_or(String::new(), |since| {
            format!(" {} {}", t(language, "seit", "since"), clock(since))
        })
    };
    let mut notes = Vec::new();
    if sources.ding_down() {
        let at = sources.ding.as_ref().and_then(|(_, at)| *at);
        notes.push(format!(
            "{}{}",
            t(
                language,
                "DING-Echtzeitinformation gestört",
                "DING real-time information down"
            ),
            since(&at)
        ));
    }
    let swu_down = sources.swu_down();
    let swu_missing = match &app.route {
        Route::Board(id) => app
            .stops
            .get(id)
            .is_some_and(|state| state.swu_missing(swu_down)),
        Route::Home => app.settings.stops.iter().any(|stop| {
            app.stops
                .get(&stop.id)
                .is_some_and(|state| state.swu_missing(swu_down))
        }),
        _ => false,
    };
    if swu_missing {
        let at = sources
            .swu
            .as_ref()
            .filter(|_| swu_down)
            .and_then(|(_, at)| *at);
        notes.push(format!(
            "{}{}",
            t(
                language,
                "Ohne SWU-Echtzeitinformation",
                "No SWU real-time information"
            ),
            since(&at)
        ));
    }
    notes
        .into_iter()
        .map(|note| E::new("span").text(&note).into())
        .collect()
}

/// Whether SWU's times are available for a stop and how many rows use them.
fn swu_row(
    language: Language,
    state: &crate::data::StopState,
    departures: usize,
) -> (String, String, bool) {
    let name = t(language, "SWU-Echtzeit", "SWU live times").to_owned();
    if state.no_swu {
        let text = t(
            language,
            "nicht verfügbar (keine SWU-Haltestelle)",
            "not available (not an SWU stop)",
        );
        return (name, text.into(), false);
    }
    if let Some(error) = &state.swu_error {
        return (
            name,
            format!("{}: {error}", t(language, "nicht verwendet", "not used")),
            true,
        );
    }
    if state.swu.is_empty() {
        let text = t(language, "noch keine Daten", "no data yet");
        return (name, text.into(), false);
    }
    let text = if state.swu_matched > 0 {
        format!(
            "{} · {} / {departures} {}",
            t(language, "verwendet", "in use"),
            state.swu_matched,
            t(
                language,
                "Abfahrten mit SWU-Zeit",
                "departures with SWU time"
            )
        )
    } else {
        format!(
            "{} · {} {}",
            t(language, "verfügbar", "available"),
            state.swu.len(),
            t(
                language,
                "SWU-Abfahrten, keine passt gerade",
                "SWU departures, none matches now"
            )
        )
    };
    (name, text, false)
}

/// The diagnostics' sections.
pub fn debug_sections(app: &App) -> Vec<Element> {
    let language = app.settings.language;
    let now = Utc::now();
    let row = |name: &str, value: String| (name.to_owned(), value, false);
    let window = window();
    let standalone = window
        .match_media("(display-mode: standalone)")
        .ok()
        .flatten()
        .is_some_and(|query| query.matches());
    let yes = |flag: bool| {
        t(
            language,
            if flag { "ja" } else { "nein" },
            if flag { "yes" } else { "no" },
        )
        .to_owned()
    };
    let online = window.navigator().on_line();
    let screen = format!(
        "{} × {} px · {}×",
        window
            .inner_width()
            .ok()
            .and_then(|value| value.as_f64())
            .unwrap_or(0.0),
        window
            .inner_height()
            .ok()
            .and_then(|value| value.as_f64())
            .unwrap_or(0.0),
        window.device_pixel_ratio()
    );
    let motion = if app.settings.animations {
        t(language, "an", "on")
    } else {
        t(
            language,
            "aus (Tafel wie auf dem E-Paper)",
            "off (board as on the panel)",
        )
    };
    let mut sections = vec![section(
        t(language, "App", "App"),
        vec![
            row(
                t(language, "Version", "Version"),
                env!("CARGO_PKG_VERSION").into(),
            ),
            row(
                t(language, "Geöffnet seit", "Open for"),
                duration(((now_ms() - app.started_ms) / 1000.0) as u64),
            ),
            row("Service Worker", app.service_worker.clone()),
            row(
                t(language, "Als App installiert", "Installed as app"),
                yes(standalone),
            ),
            (t(language, "Online", "Online").into(), yes(online), !online),
            row(t(language, "Animationen", "Animations"), motion.into()),
            row(t(language, "Fenster", "Window"), screen),
            row(
                t(language, "Gewählte Haltestellen", "Chosen stops"),
                format!("{} / {MAX_STOPS}", app.settings.stops.len()),
            ),
            row(
                t(
                    language,
                    "Eigene Client-ID (anonym)",
                    "Own client ID (anonymous)",
                ),
                crate::api::client_id(),
            ),
        ],
    )];
    let timings = app
        .board
        .as_ref()
        .map(|view| view.timings)
        .unwrap_or(app.timings);
    if timings.renders > 0 {
        sections.push(section(
            t(language, "Darstellung der Tafel", "Board drawing"),
            vec![
                row(
                    t(language, "Gezeichnete Bilder", "Frames drawn"),
                    timings.renders.to_string(),
                ),
                row(
                    t(
                        language,
                        "Zeichendauer, zuletzt / Mittel",
                        "Drawing time, last / mean",
                    ),
                    format!(
                        "{:.0} ms / {:.0} ms",
                        timings.last_render_ms,
                        timings.total_render_ms / timings.renders as f64
                    ),
                ),
                row(
                    t(language, "Ausrichtung", "Orientation"),
                    if timings.portrait {
                        t(language, "hochkant", "portrait")
                    } else {
                        t(language, "quer", "landscape")
                    }
                    .into(),
                ),
                row(
                    t(language, "Pixeldichte", "Pixel density"),
                    format!("{}×", timings.scale),
                ),
                row(
                    t(language, "Übergänge", "Transitions"),
                    timings.transitions.to_string(),
                ),
                row(
                    t(
                        language,
                        "Bilder pro Sekunde (Animation)",
                        "Frames per second (animation)",
                    ),
                    if timings.fps > 0.0 {
                        format!("{:.0}", timings.fps)
                    } else {
                        "–".into()
                    },
                ),
            ],
        ));
    }
    let server = match (&app.server.status, &app.server.error) {
        (_, Some(error)) => vec![(t(language, "Fehler", "Error").into(), error.clone(), true)],
        (Some(status), None) => {
            let counters = &status["counters"];
            let backoff = status["upstream_backoff_seconds"].as_u64();
            let swu_backoff = status["swu_backoff_seconds"].as_u64();
            let swu_on = status["swu_enabled"].as_bool().unwrap_or(false);
            vec![
                row(
                    t(language, "Version", "Version"),
                    number(&status["version"]),
                ),
                row(
                    t(language, "Läuft seit", "Running for"),
                    duration(status["uptime_seconds"].as_u64().unwrap_or(0)),
                ),
                row(
                    t(
                        language,
                        "DING-Anfragen / Fehler",
                        "DING requests / failures",
                    ),
                    format!(
                        "{} / {}",
                        number(&counters["ding_requests"]),
                        number(&counters["ding_failures"])
                    ),
                ),
                row(
                    t(language, "SWU-Anfragen / Fehler", "SWU requests / failures"),
                    format!(
                        "{} / {}",
                        number(&counters["swu_requests"]),
                        number(&counters["swu_failures"])
                    ),
                ),
                row(
                    t(
                        language,
                        "Letzte DING-Antwortzeit",
                        "Last DING response time",
                    ),
                    counters["last_upstream_ms"]
                        .as_u64()
                        .map_or("–".into(), |ms| format!("{ms} ms")),
                ),
                (
                    t(language, "Letzter DING-Fehler", "Last DING error").into(),
                    counters["last_error"].as_str().unwrap_or("–").to_owned(),
                    counters["last_error"].is_string(),
                ),
                (
                    t(language, "Pause auf DINGs Wunsch", "Pause DING asked for").into(),
                    backoff.map_or("–".into(), |seconds| format!("{seconds} s")),
                    backoff.is_some(),
                ),
                row(
                    t(language, "SWU-Echtzeit", "SWU live times"),
                    if swu_on {
                        format!(
                            "{} · {} {}",
                            t(language, "an", "on"),
                            number(&status["swu_stops_known"]),
                            t(language, "SWU-Haltestellen bekannt", "SWU stops known")
                        )
                    } else {
                        t(language, "aus", "off").into()
                    },
                ),
                row(
                    t(language, "Letzte SWU-Antwortzeit", "Last SWU response time"),
                    counters["swu_last_ms"]
                        .as_u64()
                        .map_or("–".into(), |ms| format!("{ms} ms")),
                ),
                (
                    t(language, "Letzter SWU-Fehler", "Last SWU error").into(),
                    counters["swu_last_error"]
                        .as_str()
                        .unwrap_or("–")
                        .to_owned(),
                    counters["swu_last_error"].is_string(),
                ),
                (
                    t(language, "Pause auf SWUs Wunsch", "Pause SWU asked for").into(),
                    swu_backoff.map_or("–".into(), |seconds| format!("{seconds} s")),
                    swu_backoff.is_some(),
                ),
                row(
                    t(
                        language,
                        "Zwischengespeichert: Haltestellen / Suchen / SWU",
                        "Cached: stops / searches / SWU",
                    ),
                    format!(
                        "{} / {} / {}",
                        number(&status["cached_stops"]),
                        number(&status["cached_searches"]),
                        number(&status["cached_swu_stops"])
                    ),
                ),
                row(
                    t(
                        language,
                        "Aus dem Zwischenspeicher / ältere Antworten",
                        "From cache / older answers",
                    ),
                    format!(
                        "{} / {}",
                        number(&counters["cache_hits"]),
                        number(&counters["stale_answers"])
                    ),
                ),
                row(
                    t(
                        language,
                        "Aufrufe: App / Dateien / API",
                        "Requests: app / files / API",
                    ),
                    format!(
                        "{} / {} / {}",
                        number(&counters["pages"]),
                        number(&counters["files"]),
                        number(&counters["api"])
                    ),
                ),
                row(
                    t(
                        language,
                        "Wegen zu vieler Anfragen abgewiesen: gesamt / DING / SWU",
                        "Refused for too many requests: all / DING / SWU",
                    ),
                    format!(
                        "{} / {} / {}",
                        number(&counters["limited"]),
                        number(&counters["limited_ding"]),
                        number(&counters["limited_swu"])
                    ),
                ),
                row(
                    t(
                        language,
                        "Offline-Fahrplan des Servers",
                        "Server's offline timetable",
                    ),
                    match &status["timetable"] {
                        Value::Null => t(language, "aus", "off").into(),
                        timetable if timetable["available"] == true => format!(
                            "{} {} · {} {}",
                            t(language, "geladen", "loaded"),
                            timetable["downloaded_at"]
                                .as_str()
                                .and_then(|at| at.parse::<Time>().ok())
                                .map_or("–".into(), clock),
                            number(&timetable["cached_stops"]),
                            t(language, "Haltestellen bereit", "stops ready")
                        ),
                        timetable => timetable["error"]
                            .as_str()
                            .unwrap_or(t(language, "wird geladen", "loading"))
                            .to_owned(),
                    },
                ),
            ]
        }
        (None, None) => vec![row(
            t(language, "Status", "Status"),
            t(language, "Lädt …", "Loading …").into(),
        )],
    };
    sections.push(section(t(language, "Server", "Server"), server));
    if let Some(sources) = app
        .server
        .status
        .as_ref()
        .map(|status| &status["sources"])
        .filter(|sources| sources.is_object())
    {
        let mut rows = Vec::new();
        for (key, name) in [("ding", "DING"), ("swu", "SWU")] {
            let source = &sources[key];
            if !source.is_object() {
                continue;
            }
            let since = source["since"]
                .as_str()
                .and_then(|since| since.parse::<Time>().ok());
            let state = source["state"].as_str().unwrap_or("unknown");
            rows.push((
                format!("{name}: {}", t(language, "Zustand", "state")),
                format!(
                    "{}{}",
                    source_state_text(language, state),
                    since.map_or(String::new(), |since| format!(
                        " {} {}",
                        t(language, "seit", "since"),
                        clock(since)
                    ))
                ),
                matches!(state, "down" | "no_live_data"),
            ));
            rows.push(row(
                &format!(
                    "{name}: {}",
                    t(language, "letzte gute Antwort", "last good answer")
                ),
                ago(
                    language,
                    source["last_ok"].as_str().and_then(|at| at.parse().ok()),
                    now,
                ),
            ));
            rows.push(row(
                &format!(
                    "{name}: {}",
                    t(language, "Verfügbarkeit 24 h", "availability 24 h")
                ),
                source["availability"]
                    .as_f64()
                    .map_or("–".into(), |share| format!("{share} %")),
            ));
            for outage in source["outages"].as_array().into_iter().flatten().take(5) {
                let from = outage["from"]
                    .as_str()
                    .and_then(|at| at.parse::<Time>().ok());
                let until = outage["until"]
                    .as_str()
                    .and_then(|at| at.parse::<Time>().ok());
                let (Some(from), state) = (from, outage["state"].as_str().unwrap_or("down")) else {
                    continue;
                };
                rows.push((
                    format!("{name}: {}", t(language, "Störung", "outage")),
                    format!(
                        "{}–{} · {} · {}",
                        clock(from),
                        until.map_or(t(language, "jetzt", "now").to_owned(), clock),
                        source_state_text(language, state),
                        outage["reason"].as_str().unwrap_or("")
                    ),
                    until.is_none(),
                ));
            }
        }
        if let Some(vehicles) = sources["swu_vehicles_on_trips"].as_u64() {
            rows.push(row(
                t(
                    language,
                    "SWU-Fahrzeuge auf Fahrten (letzte Prüfung)",
                    "SWU vehicles on trips (last check)",
                ),
                vehicles.to_string(),
            ));
        }
        if let Some(seconds) = sources["swu_paused_seconds"].as_u64() {
            rows.push((
                t(
                    language,
                    "SWU-Anfragen pausiert (keine Live-Daten)",
                    "SWU requests paused (no live data)",
                )
                .to_owned(),
                format!("{seconds} s"),
                true,
            ));
        }
        sections.push(section(t(language, "Datenquellen", "Data sources"), rows));
    }
    if let Some(usage) = app.server.status.as_ref().map(|status| &status["usage"]) {
        let distinct = &usage["distinct_clients"];
        let window = &usage["last_window"];
        let mut rows = vec![row(
            t(
                language,
                "Verschiedene Nutzer: Stunde / Tag / Woche / Monat",
                "Distinct users: hour / day / week / month",
            ),
            format!(
                "{} / {} / {} / {}",
                number(&distinct["hour"]),
                number(&distinct["day"]),
                number(&distinct["week"]),
                number(&distinct["month"])
            ),
        )];
        if window.is_object() {
            let minutes = window["started_at"]
                .as_str()
                .zip(window["ended_at"].as_str())
                .and_then(|(start, end)| {
                    Some((end.parse::<Time>().ok()? - start.parse::<Time>().ok()?).num_minutes())
                })
                .unwrap_or(0);
            let spread = &window["per_client"];
            rows.extend([
                row(
                    t(
                        language,
                        "Letzte Auswertung: Zeitraum",
                        "Last summary: period",
                    ),
                    format!("{minutes} min"),
                ),
                row(
                    t(
                        language,
                        "Anfragen / Nutzer / aus dem Zwischenspeicher",
                        "Requests / users / from cache",
                    ),
                    format!(
                        "{} / {} / {}",
                        number(&window["requests"]),
                        number(&window["clients"]),
                        number(&window["cache_hits"])
                    ),
                ),
                row(
                    t(
                        language,
                        "Anfragen je Nutzer: höchstens / Mittel / Median",
                        "Requests per user: max / mean / median",
                    ),
                    format!(
                        "{} / {} / {}",
                        number(&spread["max"]),
                        number(&spread["mean"]),
                        number(&spread["median"])
                    ),
                ),
                row(
                    t(language, "An DING / an SWU", "To DING / to SWU"),
                    format!(
                        "{} / {}",
                        number(&window["ding_requests"]),
                        number(&window["swu_requests"])
                    ),
                ),
            ]);
        }
        sections.push(section(t(language, "Nutzung", "Usage"), rows));
    }
    for stop in &app.settings.stops {
        let state = app.stops.get(&stop.id).cloned().unwrap_or_default();
        let pull = &state.pull;
        let board = state.board.as_ref();
        let next = pull.attempted_at.map(|at| {
            at + state.interval(
                now,
                matches!(&app.route, Route::Board(id) if id == &stop.id),
            )
        });
        sections.push(section(
            &stop.title(),
            vec![
                row(t(language, "Haltestellen-ID", "Stop ID"), stop.id.clone()),
                row(
                    t(language, "Letzte Anfrage", "Last request"),
                    ago(language, pull.attempted_at, now),
                ),
                row(
                    t(language, "Daten von DING", "Data from DING"),
                    ago(language, pull.succeeded_at, now),
                ),
                row(
                    t(language, "Anfragen / erfolgreich", "Requests / successful"),
                    format!("{} / {}", pull.attempts, pull.successes),
                ),
                row(
                    t(language, "Dauer / Größe", "Duration / size"),
                    format!(
                        "{} / {}",
                        pull.elapsed_ms.map_or("–".into(), |ms| format!("{ms} ms")),
                        if state.bytes > 0 {
                            format!("{:.1} kB", state.bytes as f64 / 1000.0)
                        } else {
                            "–".into()
                        }
                    ),
                ),
                (
                    t(
                        language,
                        "Fehler in Folge / letzter",
                        "Failures in a row / last",
                    )
                    .into(),
                    format!(
                        "{} / {}",
                        pull.consecutive_failures,
                        pull.error.as_deref().unwrap_or("–")
                    ),
                    pull.consecutive_failures > 0,
                ),
                (
                    t(
                        language,
                        "Ältere Antwort vom Server",
                        "Older answer from server",
                    )
                    .into(),
                    yes(state.relayed_stale),
                    state.relayed_stale,
                ),
                row(
                    t(language, "Abfahrten / Meldungen", "Departures / notices"),
                    board.map_or("–".into(), |board| {
                        format!("{} / {}", board.departures.len(), board.notices.len())
                    }),
                ),
                swu_row(
                    language,
                    &state,
                    board.map_or(0, |board| board.departures.len()),
                ),
                (
                    t(language, "Offline-Fahrplan", "Offline timetable").into(),
                    match (&state.offline, &state.offline_error) {
                        (Some(offline), error) => format!(
                            "{} {} · {} {}{}",
                            offline.schedule.calls(),
                            t(language, "Fahrten", "trips"),
                            t(language, "bis", "through"),
                            offline.schedule.ends.format("%d.%m.%Y"),
                            error
                                .as_ref()
                                .map_or(String::new(), |error| format!(" · {error}"))
                        ),
                        (None, Some(error)) => error.clone(),
                        (None, None) if state.offline_loading => {
                            t(language, "wird geladen", "loading").into()
                        }
                        (None, None) => "–".into(),
                    },
                    state.offline.is_none() && state.offline_error.is_some(),
                ),
                row(
                    t(language, "Nächste Anfrage", "Next request"),
                    match &app.route {
                        Route::Home | Route::Board(_) => ago(language, next, now),
                        _ => t(
                            language,
                            "nur auf Übersicht und Tafel",
                            "only on overview and board",
                        )
                        .into(),
                    },
                ),
            ],
        ));
    }
    sections
}

/// The diagnostics page.
pub fn debug(app: &App) -> Element {
    let language = app.settings.language;
    E::new("main")
        .class("page narrow")
        .child(bar(
            language,
            t(language, "Diagnose", "Diagnostics"),
            true,
            None,
        ))
        .child(
            E::new("div")
                .attr("id", "debug")
                .children(debug_sections(app)),
        )
        .child(footer(app))
        .into()
}

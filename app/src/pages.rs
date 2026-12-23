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
    model::Drive,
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

/// "Vehicle 53, electric", for screen readers; the board draws the number
/// and a leaf.
fn vehicle_note(language: Language, row: &Departure) -> Option<String> {
    let drive = match row.drive? {
        Drive::Electric => t(language, "elektrisch", "electric"),
        Drive::Hybrid => "Hybrid",
        Drive::Combustion => t(language, "Verbrenner", "combustion"),
    };
    Some(format!(
        "{} {}, {drive}",
        t(language, "Fahrzeug", "Vehicle"),
        row.fleet?
    ))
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
                .map(|row| {
                    let item = departure_item(language, row, walk, board.run_minutes, now);
                    if let Some(note) = vehicle_note(language, row) {
                        let _ = item.append_child(&E::new("span").text(&note).0);
                    }
                    item
                })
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

mod debug;
mod settings;
pub use debug::*;
pub use settings::*;

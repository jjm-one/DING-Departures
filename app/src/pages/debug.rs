// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! The debug page and the settings tables it shares.

use super::*;

pub(super) fn table(rows: Vec<(String, String, bool)>) -> Element {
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

pub(super) fn section(title: &str, rows: Vec<(String, String, bool)>) -> Element {
    E::new("section")
        .class("card")
        .child(E::new("h2").text(title))
        .child(table(rows))
        .into()
}

pub(super) fn ago(language: Language, time: Option<Time>, now: Time) -> String {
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

pub(super) fn duration(seconds: u64) -> String {
    match seconds {
        0..120 => format!("{seconds} s"),
        120..7200 => format!("{} min", seconds / 60),
        7200..172_800 => format!("{} h {} min", seconds / 3600, seconds / 60 % 60),
        _ => format!("{} d {} h", seconds / 86400, seconds / 3600 % 24),
    }
}

pub(super) fn number(value: &Value) -> String {
    match value {
        Value::Null => "–".into(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// A source state for people.
pub(super) fn source_state_text(language: Language, state: &str) -> &'static str {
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
pub(super) fn source_note(app: &App) -> Element {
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
pub(super) fn swu_row(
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
                (
                    t(language, "Version", "Version").into(),
                    {
                        let server = number(&status["version"]);
                        if server == env!("CARGO_PKG_VERSION") {
                            server
                        } else {
                            format!(
                                "{server} ({} {})",
                                t(language, "App", "app"),
                                env!("CARGO_PKG_VERSION")
                            )
                        }
                    },
                    status["version"]
                        .as_str()
                        .is_some_and(|server| server != env!("CARGO_PKG_VERSION")),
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
                (
                    t(
                        language,
                        "Ersatzserver EFA-BW: Anfragen / Fehler / Antworten für DING",
                        "Fallback EFA-BW: requests / failures / answers for DING",
                    )
                    .into(),
                    format!(
                        "{} / {} / {}",
                        number(&counters["fallback_requests"]),
                        number(&counters["fallback_failures"]),
                        number(&counters["fallback_answers"])
                    ),
                    counters["fallback_answers"].as_u64().unwrap_or(0) > 0,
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
                        "Aus dem Zwischenspeicher / ältere Antworten / Minutensperre",
                        "From cache / older answers / once-a-minute rule",
                    ),
                    format!(
                        "{} / {} / {}",
                        number(&counters["cache_hits"]),
                        number(&counters["stale_answers"]),
                        number(&counters["throttled"])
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
                (
                    t(
                        language,
                        "Aussortiert: unplausibel / doppelt / Vorhersage ignoriert",
                        "Left out: implausible / repeated / prediction ignored",
                    )
                    .into(),
                    format!(
                        "{} / {} / {}",
                        pull.answer.rejected,
                        pull.answer.duplicates,
                        pull.answer.ignored_predictions
                    ),
                    pull.answer.rejected > 0,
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

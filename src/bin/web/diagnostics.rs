// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! The diagnostics: request statistics, service health, host load, and the
//! `/debug` page and `/debug.json` report built from them.

use super::{Memory, Web, system::System};
use axum::{extract::State, response::Response};
use chrono::{DateTime, TimeDelta, Utc};
use ding_departures::{
    config::{Language, NTP_MARKER, Palette, clock_ready},
    health::{self, Health, PanelStatus, Reason, State as Status},
    model::Time,
};
use serde::Serialize;
use std::{collections::VecDeque, fs, path::Path, sync::Arc};

// ---------------------------------------------------------------------------
// Request statistics

/// Requests to the web service in one period.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Counts {
    pub requests: u64,
    /// Board and diagnostics page views.
    pub pages: u64,
    /// Board images sent.
    pub frames: u64,
    /// Board images the browser already had (304 Not Modified).
    pub unchanged: u64,
    /// Requests refused by `WEB_ALLOWED_HOSTS`.
    pub denied: u64,
}

impl std::ops::AddAssign for Counts {
    fn add_assign(&mut self, other: Self) {
        self.requests += other.requests;
        self.pages += other.pages;
        self.frames += other.frames;
        self.unchanged += other.unchanged;
        self.denied += other.denied;
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct Rendering {
    pub count: u64,
    pub average_ms: f64,
    pub max_ms: f64,
    pub last_ms: Option<f64>,
}

/// Counts per minute for the last hour, plus totals since the start.
#[derive(Debug, Default)]
pub struct Traffic {
    minutes: VecDeque<(i64, Counts)>,
    total: Counts,
    rendering: Rendering,
}

impl Traffic {
    pub fn add(&mut self, now: Time, update: impl Fn(&mut Counts)) {
        let minute = now.timestamp().div_euclid(60);
        update(&mut self.total);
        if self.minutes.back().is_none_or(|(last, _)| *last != minute) {
            self.minutes.push_back((minute, Counts::default()));
        }
        if let Some((_, counts)) = self.minutes.back_mut() {
            update(counts);
        }
        while self
            .minutes
            .front()
            .is_some_and(|(first, _)| *first <= minute - 60)
        {
            self.minutes.pop_front();
        }
    }

    /// Counts of the last `minutes` minutes, including the current one.
    pub fn window(&self, now: Time, minutes: i64) -> Counts {
        let minute = now.timestamp().div_euclid(60);
        let mut sum = Counts::default();
        for (at, counts) in &self.minutes {
            if *at > minute - minutes {
                sum += *counts;
            }
        }
        sum
    }

    pub fn rendered(&mut self, milliseconds: f64) {
        let rendering = &mut self.rendering;
        let total = rendering.average_ms * rendering.count as f64 + milliseconds;
        rendering.count += 1;
        rendering.average_ms = total / rendering.count as f64;
        rendering.max_ms = rendering.max_ms.max(milliseconds);
        rendering.last_ms = Some(milliseconds);
    }
}

// ---------------------------------------------------------------------------
// Report

#[derive(Serialize)]
struct Requests {
    last_5_minutes: Counts,
    last_hour: Counts,
    since_start: Counts,
    rendering: Rendering,
}

pub fn panel_status(web: &Web) -> Option<PanelStatus> {
    PanelStatus::load(&web.panel_status).ok()
}

/// The fields of the diagnostics page's panel form.
#[derive(serde::Deserialize)]
pub struct CommandForm {
    token: Option<String>,
    action: Option<String>,
    mode: Option<String>,
    cycle: Option<String>,
}

/// Compares two secrets without stopping at the first difference.
fn same_secret(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |diff, (x, y)| diff | (x ^ y))
            == 0
}

/// `POST /panel/command`: leaves a refresh request for the panel service
/// next to its status file, then returns to the diagnostics. Only forms of
/// this site may ask: another site in the browser may not.
pub async fn command(
    State(web): State<Arc<Web>>,
    headers: axum::http::HeaderMap,
    axum::Form(form): axum::Form<CommandForm>,
) -> Response {
    use axum::{http::StatusCode, response::IntoResponse};
    let header = |name| {
        headers
            .get(name)
            .and_then(|value: &axum::http::HeaderValue| value.to_str().ok())
            .unwrap_or("")
    };
    // Over plain HTTP on the LAN browsers send no Sec-Fetch-Site and, with
    // this site's referrer policy, `Origin: null`: the form's token proves
    // the request comes from the diagnostics page. The headers still turn
    // away other sites where browsers send them.
    let host = header("host");
    let origin = header("origin");
    let cross_site = matches!(header("sec-fetch-site"), "cross-site" | "same-site")
        || (!origin.is_empty()
            && origin != "null"
            && origin
                .split_once("://")
                .is_none_or(|(_, rest)| rest != host));
    let token_ok = form
        .token
        .as_deref()
        .is_some_and(|token| same_secret(token, &web.command_token));
    if cross_site || !token_ok {
        return (
            StatusCode::FORBIDDEN,
            "Requests only from the diagnostics page: reload it and try again",
        )
            .into_response();
    }
    let field = |name: &str| match name {
        "action" => form.action.as_deref(),
        "mode" => form.mode.as_deref(),
        "cycle" => form.cycle.as_deref(),
        _ => None,
    };
    let Some(action) = field("action").and_then(health::PanelAction::parse) else {
        return (StatusCode::BAD_REQUEST, "Unknown action").into_response();
    };
    if panel_status(&web).is_none() {
        return (StatusCode::CONFLICT, "The panel service is not running").into_response();
    }
    let path = web.panel_command.clone();
    let command = health::PanelCommand {
        action,
        requested_at: Utc::now(),
        mode: field("mode")
            .and_then(ding_departures::panel::PartialMode::parse)
            .map(|mode| mode.name().to_owned()),
        cycle: field("cycle")
            .and_then(ding_departures::panel::PartialCycle::parse)
            .map(|cycle| cycle.name().to_owned()),
    };
    if let Err(error) = ding_departures::storage::write_json(&path, &command) {
        eprintln!("Panel request {}: {error:#}", path.display());
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "Cannot leave the request for the panel: is its volume writable?",
        )
            .into_response();
    }
    let location = format!(
        "/debug?sent={}&at={}{}{}#panel",
        action.name(),
        Utc::now().timestamp(),
        command
            .mode
            .as_ref()
            .map_or(String::new(), |mode| format!("&mode={mode}")),
        command
            .cycle
            .as_ref()
            .map_or(String::new(), |cycle| format!("&cycle={cycle}"))
    );
    (
        StatusCode::SEE_OTHER,
        [(axum::http::header::LOCATION, location)],
    )
        .into_response()
}

pub fn report(web: &Web, memory: &Memory) -> serde_json::Value {
    let now = Utc::now();
    let marker = fs::metadata(NTP_MARKER)
        .ok()
        .and_then(|meta| meta.modified().ok())
        .map(DateTime::<Utc>::from);
    let ntp = if marker.is_some() {
        "synchronized"
    } else if clock_ready() {
        "unverified"
    } else {
        "waiting"
    };
    let panel = panel_status(web);
    let traffic = web
        .traffic
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let requests = Requests {
        last_5_minutes: traffic.window(now, 5),
        last_hour: traffic.window(now, 60),
        since_start: traffic.total,
        rendering: traffic.rendering,
    };
    let data = web.path.parent().unwrap_or(Path::new("/"));
    serde_json::json!({
        "api_version": ding_departures::http_api::VERSION_V1,
        "clock": {
            "local_time": now.with_timezone(&chrono_tz::Europe::Berlin).to_rfc3339(),
            "zone": "Europe/Berlin", "ntp_status": ntp, "last_sync": marker,
        },
        "services": {
            "collector": health::collector(memory.board.as_deref(), now),
            "web": {"state": "healthy", "started_at": web.started_at},
            "panel": health::panel(panel.as_ref(), now),
        },
        "requests": requests,
        "preview": {"started_at": web.started_at, "renders": memory.renders, "cache_hits": memory.hits},
        "panel": panel,
        "system": System::read(data),
        "collector": memory.board.as_deref().map(|snapshot| serde_json::json!({
            "started_at": snapshot.started_at, "updated_at": snapshot.updated_at,
            "timetable": snapshot.timetable, "requests": snapshot.requests,
            "sources": snapshot.sources,
            "stations": snapshot.boards.iter().map(|board| serde_json::json!({
                "id": board.id, "name": board.name, "source": board.source,
                "departures": board.departures.len(),
                "timetable_through": board.timetable_through, "pull": board.pull,
            })).collect::<Vec<_>>(),
        })),
    })
}

pub async fn json(State(web): State<Arc<Web>>) -> Response {
    let memory = web.read();
    axum::Json(report(&web, &memory)).into_response()
}

use axum::response::IntoResponse;

// ---------------------------------------------------------------------------
// Formatting

/// Formats numbers, times and durations for one language.
#[derive(Clone, Copy)]
pub struct Words {
    pub lang: Language,
    pub now: Time,
}

impl Words {
    pub fn t<'a>(&self, de: &'a str, en: &'a str) -> &'a str {
        self.lang.pick(de, en)
    }

    /// A panel refresh or request kind for people.
    pub fn refresh_kind(&self, kind: &str) -> String {
        let t = |de, en| self.t(de, en).to_owned();
        match kind {
            "full" => t("voll", "full"),
            "fast" => t("schnell voll", "fast full"),
            "partial" => t("teilweise", "partial"),
            "partial-test" => t("Test: Feld umkehren", "test: invert a window"),
            "partial-card" => t("Test: Testkarte", "test: test card"),
            "partial-replay" => t("Test: letzte wiederholen", "test: repeat the last"),
            "clear" => t("Anzeige geleert", "display cleared"),
            "next" => t("nächste Haltestelle", "next stop"),
            "full-requested" => t("volle angefordert", "full requested"),
            "fast-requested" => t("schnelle angefordert", "fast requested"),
            other => other.to_owned(),
        }
    }

    /// A decimal number with the language's decimal separator.
    pub fn number(&self, value: f64, decimals: usize) -> String {
        let text = format!("{value:.decimals$}");
        match self.lang {
            Language::De => text.replace('.', ","),
            Language::En => text,
        }
    }

    pub fn bytes(&self, bytes: u64) -> String {
        const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
        let mut value = bytes as f64;
        let mut unit = 0;
        while value >= 1000.0 && unit + 1 < UNITS.len() {
            value /= 1000.0;
            unit += 1;
        }
        let decimals = if unit == 0 || value >= 100.0 { 0 } else { 1 };
        format!("{} {}", self.number(value, decimals), UNITS[unit])
    }

    /// A span of time, coarsened to its two largest units: "3 h 5 min".
    pub fn span(&self, delta: TimeDelta) -> String {
        let seconds = delta.num_seconds().abs();
        let (days, hours, minutes) = (seconds / 86_400, seconds / 3600 % 24, seconds / 60 % 60);
        let day = self.t("T", "d");
        match seconds {
            0..60 => format!("{seconds} s"),
            60..3600 => format!("{minutes} min"),
            3600..86_400 if minutes == 0 => format!("{hours} h"),
            3600..86_400 => format!("{hours} h {minutes} min"),
            _ if hours == 0 => format!("{days} {day}"),
            _ => format!("{days} {day} {hours} h"),
        }
    }

    /// "vor 12 s" / "12 s ago", or "in 40 s" for future times.
    pub fn relative(&self, time: Time) -> String {
        let delta = self.now - time;
        let span = self.span(delta);
        if delta < TimeDelta::zero() {
            format!("in {span}")
        } else {
            match self.lang {
                Language::De => format!("vor {span}"),
                Language::En => format!("{span} ago"),
            }
        }
    }

    /// Local time with its distance from now; the date only if not today.
    pub fn when(&self, time: Option<Time>) -> String {
        let Some(time) = time else {
            return "—".into();
        };
        let local = time.with_timezone(&chrono_tz::Europe::Berlin);
        let today = self
            .now
            .with_timezone(&chrono_tz::Europe::Berlin)
            .date_naive();
        let clock = if local.date_naive() == today {
            local.format("%H:%M:%S").to_string()
        } else {
            match self.lang {
                Language::De => local.format("%d.%m.%Y %H:%M").to_string(),
                Language::En => local.format("%Y-%m-%d %H:%M").to_string(),
            }
        };
        format!("{clock} · {}", self.relative(time))
    }

    pub fn state(&self, state: Status) -> &'static str {
        match state {
            Status::Healthy => self.t("In Ordnung", "Healthy"),
            Status::Degraded => self.t("Eingeschränkt", "Degraded"),
            Status::Unhealthy => self.t("Gestört", "Unhealthy"),
            Status::Inactive => self.t("Nicht aktiv", "Not running"),
        }
    }

    pub fn reason(&self, reason: &Reason) -> String {
        match reason {
            Reason::Ok => String::new(),
            Reason::NoDataset => self.t("Noch kein Datensatz", "No dataset yet").into(),
            Reason::DatasetSilent { minutes } => match self.lang {
                Language::De => format!("Seit {minutes} min keine Aktualisierung"),
                Language::En => format!("No update for {minutes} min"),
            },
            Reason::StaleDepartures => self
                .t("Abfahrtsdaten veraltet", "Departure data is stale")
                .into(),
            Reason::OfflineTimetable => self
                .t(
                    "DING nicht erreichbar, zeigt den Offline-Fahrplan",
                    "DING unreachable, showing the offline timetable",
                )
                .into(),
            Reason::NoTimetable => self
                .t(
                    "DING nicht erreichbar, kein Offline-Fahrplan",
                    "DING unreachable, no offline timetable",
                )
                .into(),
            Reason::TimetableChecksFailing { failures } => match self.lang {
                Language::De => format!("{failures} Fahrplanprüfungen fehlgeschlagen"),
                Language::En => format!("{failures} timetable checks failed"),
            },
            Reason::NoStatus => self
                .t(
                    "E-Paper-Ausgabe nicht eingerichtet",
                    "E-paper output not set up",
                )
                .into(),
            Reason::NoHeartbeat { minutes: 0 } => {
                self.t("Kein Lebenszeichen", "No heartbeat").into()
            }
            Reason::NoHeartbeat { minutes } => match self.lang {
                Language::De => format!("Seit {minutes} min kein Lebenszeichen"),
                Language::En => format!("No heartbeat for {minutes} min"),
            },
            Reason::PanelError { message } => format!("{}: {message}", self.t("Fehler", "Error")),
        }
    }
}

// ---------------------------------------------------------------------------
// Page

pub fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// One table row: plain text, or a service state with its explanation.
pub enum Row {
    Text(String, String),
    Health(String, Health),
}

/// DING's and SWU's state, last good answer, availability and recent
/// outages, as the collector sees them.
fn source_rows(words: &Words, sources: &ding_departures::monitor::Sources) -> Vec<Row> {
    use ding_departures::monitor::State;
    let t = |de, en| words.t(de, en);
    let state = |state: State| match state {
        State::Up => t("erreichbar", "up"),
        State::Down => t("gestört", "down"),
        State::NoLiveData => t("ohne Live-Daten", "no live data"),
        State::Unknown => t("noch unbekannt", "not known yet"),
    };
    let mut rows = Vec::new();
    for (name, source) in [("DING", &sources.ding), ("SWU", &sources.swu)] {
        let since = source.since.map_or(String::new(), |since| {
            format!(" {} {}", t("seit", "since"), words.when(Some(since)))
        });
        rows.push(text(
            &format!("{name}: {}", t("Zustand", "state")),
            format!("{}{since}", state(source.state)),
        ));
        rows.push(text(
            &format!("{name}: {}", t("letzte gute Antwort", "last good answer")),
            words.when(source.last_ok),
        ));
        if let Some(error) = &source.last_error {
            rows.push(text(
                &format!("{name}: {}", t("letzter Fehler", "last error")),
                format!("{} · {error}", words.when(source.last_failure)),
            ));
        }
        rows.push(text(
            &format!("{name}: {}", t("Anfragen / Fehler", "requests / failures")),
            format!("{} / {}", source.requests, source.failures),
        ));
        rows.push(text(
            &format!("{name}: {}", t("Verfügbarkeit 24 h", "availability 24 h")),
            source.availability.map_or("—".into(), |share| {
                format!("{} %", words.number(share, 1))
            }),
        ));
        for outage in source.outages.iter().take(5) {
            rows.push(text(
                &format!("{name}: {}", t("Störung", "outage")),
                format!(
                    "{} – {} · {} · {}",
                    words.when(Some(outage.from)),
                    outage.until.map_or_else(
                        || t("jetzt", "now").to_owned(),
                        |until| words.when(Some(until))
                    ),
                    state(outage.state),
                    outage.reason
                ),
            ));
        }
    }
    if let Some(seconds) = sources.swu_pause(words.now) {
        rows.push(text(
            t(
                "SWU-Anfragen pausiert (keine Live-Daten)",
                "SWU requests paused (no live data)",
            ),
            format!("{seconds} s"),
        ));
    }
    rows
}

fn text(key: &str, value: impl Into<String>) -> Row {
    Row::Text(key.into(), value.into())
}

/// A countdown to `at`: the page's script counts it down each second.
fn countdown(words: &Words, at: Option<Time>) -> String {
    let Some(at) = at else {
        return "—".into();
    };
    let seconds = (at - words.now).num_seconds();
    let text = if seconds <= 0 {
        words.t("jetzt", "now").to_owned()
    } else {
        format!(
            "{} {}:{:02}",
            words.t("in", "in"),
            seconds / 60,
            seconds % 60
        )
    };
    format!(
        "<time class=\"countdown\" datetime=\"{}\" data-now=\"{}\">{}</time> <span class=\"status-detail\">{}</span>",
        at.to_rfc3339(),
        escape(words.t("jetzt", "now")),
        escape(&text),
        escape(&words.when(Some(at)))
    )
}

/// When the panel refreshes next, by kind, counting down.
fn panel_timers(html: &mut String, words: &Words, status: &PanelStatus) {
    let t = |de, en| words.t(de, en);
    let none = |label: &str| -> String {
        match status.planned_until {
            Some(_) => escape(t(
                "nicht in der nächsten Stunde (ohne neue Daten)",
                "not within the next hour (without new data)",
            )),
            None => escape(label),
        }
    };
    let row = |key: &str, value: String| {
        format!(
            "<tr><th scope=\"row\">{}</th><td>{value}</td></tr>",
            escape(key)
        )
    };
    let planned = |at: Option<Time>| {
        if at.is_some() {
            countdown(words, at)
        } else {
            none(t("wird berechnet", "being worked out"))
        }
    };
    let mut rows = vec![
        row(
            t("Nächste Prüfung", "Next check"),
            countdown(words, status.next_refresh_at),
        ),
        row(
            t("Nächste Teilaktualisierung", "Next partial refresh"),
            if status.supports_partial && status.mode == "partial" {
                planned(status.next_partial_at)
            } else {
                escape(t("aus", "off"))
            },
        ),
        row(
            t(
                "Nächste schnelle volle Aktualisierung",
                "Next fast full refresh",
            ),
            planned(status.next_fast_at),
        ),
        row(
            t(
                "Nächste gründliche volle Aktualisierung",
                "Next thorough full refresh",
            ),
            planned(status.next_full_at),
        ),
        row(
            t(
                "Volle Aktualisierung frühestens (Ruhezeit)",
                "Full refresh not before (rest)",
            ),
            countdown(words, status.full_allowed_at),
        ),
        row(
            t(
                "Gründliche fällig ab (stündlich)",
                "Thorough due from (hourly)",
            ),
            countdown(words, status.clean_due_at),
        ),
    ];
    rows.push(row(
        t(
            "Teilaktualisierungen bis zum Aufräumen",
            "Partial refreshes until cleanup",
        ),
        format!(
            "{} / {}",
            status.partials_since_full,
            ding_departures::refresh::MAX_PARTIALS
        ),
    ));
    html.push_str(&format!(
        "<section class=\"diagnostic-card\"><h2>{}</h2><table><tbody>{}</tbody></table><p class=\"panel-hint\">{}</p></section>",
        escape(t("Geplante Aktualisierungen", "Planned refreshes")),
        rows.concat(),
        escape(t(
            "Vorausberechnet mit den aktuellen Daten; neue Daten können den Plan ändern.",
            "Worked out ahead with the current data; new data can change the plan.",
        ))
    ));
}

/// Buttons that ask the panel service for a refresh, with what each does
/// and whether one waits. `sent`: the action just requested, confirmed
/// above the buttons; `mode`: the partial mode chosen last.
fn panel_controls(
    html: &mut String,
    words: &Words,
    status: &PanelStatus,
    token: &str,
    sent: Option<&str>,
    (mode, cycle): (Option<&str>, Option<&str>),
) {
    let t = |de, en| words.t(de, en);
    let rest = status.full_allowed_at.filter(|at| *at > words.now);
    let rest_note = |text: &str| {
        rest.map_or_else(
            || text.to_owned(),
            |at| format!("{} {}", t("frühestens", "not before"), words.when(Some(at))),
        )
    };
    html.push_str(&format!(
        "<section class=\"diagnostic-card\" id=\"panel\"><h2>{}</h2>",
        escape(t("E-Paper steuern", "Control the e-paper"))
    ));
    if let Some(action) = sent {
        html.push_str(&format!(
            "<p class=\"panel-sent\" role=\"status\">{} {}</p>",
            escape(t("Angefordert:", "Requested:")),
            escape(&words.refresh_kind(action))
        ));
    }
    if let Some(command) = &status.pending {
        html.push_str(&format!(
            "<p class=\"panel-sent\">{} {} · {}</p>",
            escape(t("Wartet:", "Waiting:")),
            escape(&words.refresh_kind(command.action.name())),
            escape(&rest.map_or_else(
                || t("beim nächsten Durchlauf", "at the next round").to_owned(),
                |at| format!("{} {}", t("ab", "from"), words.when(Some(at)))
            ))
        ));
    }
    html.push_str(&format!(
        "<form method=\"post\" action=\"/panel/command\"><input type=\"hidden\" name=\"token\" value=\"{}\">",
        escape(token)
    ));
    let group = |html: &mut String, title: &str, buttons: &[(&str, &str, String)], extra: &str| {
        html.push_str(&format!(
            "<fieldset class=\"panel-group\"><legend>{}</legend>{extra}<div class=\"panel-controls\">",
            escape(title)
        ));
        for (action, label, hint) in buttons {
            html.push_str(&format!(
                "<button type=\"submit\" name=\"action\" value=\"{action}\"><span>{}</span><small>{}</small></button>",
                escape(label),
                escape(hint)
            ));
        }
        html.push_str("</div></fieldset>");
    };
    group(
        html,
        t("Ganze Anzeige", "Whole display"),
        &[
            (
                "full",
                t("Volle Aktualisierung", "Full refresh"),
                rest_note(t(
                    "Gründlich, entfernt Geisterbilder",
                    "Thorough, clears ghosting",
                )),
            ),
            (
                "fast",
                t("Schnelle volle Aktualisierung", "Fast full refresh"),
                rest_note(t("Schneller, mit Rot", "Quicker, with red")),
            ),
            (
                "clear",
                t("Anzeige leeren", "Clear the display"),
                t(
                    "Ganz weiß; die Tafel kommt nach der Ruhezeit zurück",
                    "All white; the board returns after the rest",
                )
                .into(),
            ),
        ],
        "",
    );
    if status.supports_partial {
        let current = mode
            .or(status.partial_mode.as_deref())
            .unwrap_or("previous");
        let options = [
            (
                "previous",
                t(
                    "vorheriges Bild als alt (Standard)",
                    "previous image as old (default)",
                ),
            ),
            (
                "white",
                t("alt = weiß (Waveshare C)", "old = white (Waveshare C)"),
            ),
            (
                "inverted",
                t(
                    "alt = 0xFF, neu invertiert (Waveshare Python)",
                    "old = 0xFF, new inverted (Waveshare Python)",
                ),
            ),
        ]
        .iter()
        .map(|(value, label)| {
            format!(
                "<option value=\"{value}\"{}>{}</option>",
                if *value == current { " selected" } else { "" },
                escape(label)
            )
        })
        .collect::<String>();
        let current_cycle = cycle
            .or(status.partial_cycle.as_deref())
            .unwrap_or("window");
        let cycles = [
            (
                "window",
                t(
                    "Einrichtung je Streifen (Standard)",
                    "set-up per strip (default)",
                ),
            ),
            (
                "shared",
                t(
                    "eine Einrichtung für alle (schneller)",
                    "one set-up for all (faster)",
                ),
            ),
        ]
        .iter()
        .map(|(value, label)| {
            format!(
                "<option value=\"{value}\"{}>{}</option>",
                if *value == current_cycle {
                    " selected"
                } else {
                    ""
                },
                escape(label)
            )
        })
        .collect::<String>();
        let select = format!(
            "<label class=\"panel-mode\">{} <select name=\"mode\">{options}</select></label><label class=\"panel-mode\">{} <select name=\"cycle\">{cycles}</select></label>",
            escape(t("Datenvariante", "Data variant")),
            escape(t("Ablauf", "Cycle"))
        );
        group(
            html,
            t("Teilaktualisierung testen", "Test partial refresh"),
            &[
                (
                    "partial-card",
                    t("Testkarte ein- und ausblenden", "Show and hide a test card"),
                    t(
                        "Neuer Text mit Uhrzeit für 5 s, dann weg",
                        "New text with the time for 5 s, then gone",
                    )
                    .into(),
                ),
                (
                    "partial-test",
                    t("Feld umkehren", "Invert a window"),
                    t(
                        "3 s schwarz/weiß vertauscht",
                        "Black and white swapped for 3 s",
                    )
                    .into(),
                ),
                (
                    "partial-replay",
                    t(
                        "Letzte Teilaktualisierung wiederholen",
                        "Repeat the last partial refresh",
                    ),
                    t(
                        "Rückgängig, 3 s, dann wieder wie geplant",
                        "Undone, 3 s, then as planned again",
                    )
                    .into(),
                ),
            ],
            &select,
        );
    }
    group(
        html,
        t("Haltestelle", "Stop"),
        &[(
            "next",
            t("Nächste Haltestelle", "Next stop"),
            t("Wie der Knopf am Gerät", "Like the button on the device").into(),
        )],
        "",
    );
    html.push_str(&format!(
        "</form><p class=\"panel-hint\">{}</p></section>",
        escape(t(
            "Die Anzeige übernimmt Anfragen innerhalb einer Sekunde; das Ergebnis steht unter „Letzte Vorgänge“. Zwischen vollen Aktualisierungen braucht das Panel 3 Minuten Ruhe, zwischen zwei Tests 20 Sekunden. Zeigt eine Testvariante sichtbar Wirkung, die Standardvariante aber nicht, EPD_PARTIAL_MODE auf diese Variante setzen; klappt „eine Einrichtung für alle“ zuverlässig, EPD_PARTIAL_CYCLE=shared setzen.",
            "The panel picks requests up within a second; the result appears under “Recent panel activity”. The panel needs 3 minutes of rest between full refreshes and 20 seconds between tests. If a test variant visibly works and the default does not, set EPD_PARTIAL_MODE to that variant; if “one set-up for all” works reliably, set EPD_PARTIAL_CYCLE=shared.",
        ))
    ));
}

/// The panel's last refreshes and requests.
fn panel_events(html: &mut String, words: &Words, status: &PanelStatus) {
    let t = |de, en| words.t(de, en);
    if status.events.is_empty() {
        return;
    }
    html.push_str(&format!(
        "<section class=\"diagnostic-card\"><h2>{}</h2><div class=\"table-scroll\"><table class=\"panel-events\"><thead><tr><th>{}</th><th>{}</th><th>{}</th><th>BUSY</th><th>{}</th><th>{}</th></tr></thead><tbody>",
        escape(t("Letzte Vorgänge der Anzeige", "Recent panel activity")),
        escape(t("Zeit", "Time")),
        escape(t("Art", "Kind")),
        escape(t("Dauer", "Took")),
        escape(t("Fenster", "Windows")),
        escape(t("Hinweis", "Note")),
    ));
    for event in &status.events {
        let mut kind = words.refresh_kind(&event.kind);
        if let Some(mode) = event.mode.as_deref().filter(|mode| *mode != "previous") {
            kind.push_str(&format!(" · {mode}"));
        }
        if let Some(cycle) = event.cycle.as_deref().filter(|cycle| *cycle != "window") {
            kind.push_str(&format!(" · {cycle}"));
        }
        if event.manual {
            kind.push_str(t(" (manuell)", " (manual)"));
        }
        let windows = match (event.windows, event.pixels) {
            (Some(windows), Some(pixels)) => format!("{windows} · {pixels} px"),
            (Some(windows), None) => windows.to_string(),
            _ => "—".into(),
        };
        // A refresh whose controller never reported BUSY did not happen.
        let note = match (&event.error, event.busy_ms) {
            (Some(error), _) => error.clone(),
            (None, Some(busy)) if busy < 50 && event.ms.is_some() => t(
                "Controller meldete kaum BUSY: Aktualisierung vermutlich ohne Wirkung",
                "Controller hardly reported BUSY: the refresh probably had no effect",
            )
            .to_owned(),
            _ => event.station.clone().unwrap_or_default(),
        };
        html.push_str(&format!(
            "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
            escape(&words.when(event.at)),
            escape(&kind),
            event.ms.map_or("—".into(), |ms| format!(
                "{} s",
                words.number(ms as f64 / 1000.0, 1)
            )),
            match (event.busy_ms, event.windows_busy_ms.as_slice()) {
                (Some(ms), []) => format!("{ms} ms"),
                (Some(ms), strips) => format!(
                    "{ms} ms ({})",
                    strips
                        .iter()
                        .map(u64::to_string)
                        .collect::<Vec<_>>()
                        .join(" / ")
                ),
                (None, _) => "—".into(),
            },
            escape(&windows),
            escape(&note),
        ));
    }
    html.push_str("</tbody></table></div></section>");
}

fn section(html: &mut String, words: &Words, title: &str, rows: &[Row]) {
    html.push_str(&format!(
        "<section class=\"diagnostic-card\"><h2>{}</h2><table><tbody>",
        escape(title)
    ));
    for row in rows {
        let (key, value) = match row {
            Row::Text(key, value) => (key, escape(value)),
            Row::Health(key, health) => {
                let state = serde_json::to_value(health.state).unwrap_or_default();
                let reason = words.reason(&health.reason);
                let detail = if reason.is_empty() {
                    String::new()
                } else {
                    format!("<span class=\"status-detail\">{}</span>", escape(&reason))
                };
                (
                    key,
                    format!(
                        "<span class=\"status status-{}\">{}</span>{detail}",
                        state.as_str().unwrap_or_default(),
                        words.state(health.state)
                    ),
                )
            }
        };
        html.push_str(&format!(
            "<tr><th scope=\"row\">{}</th><td>{value}</td></tr>",
            escape(key)
        ));
    }
    html.push_str("</tbody></table></section>");
}

fn counts(words: &Words, counts: Counts) -> String {
    let total = words.t("gesamt", "total");
    let (pages, frames) = (words.t("Seiten", "pages"), words.t("Bilder", "images"));
    format!(
        "{} {total} · {} {pages} · {} {frames}",
        counts.requests, counts.pages, counts.frames
    )
}

/// `/debug?sent=<action>&at=<unix seconds>`: the confirmation after a
/// panel button, shown for a minute.
#[derive(serde::Deserialize, Default)]
pub struct Sent {
    sent: Option<String>,
    at: Option<i64>,
    mode: Option<String>,
    cycle: Option<String>,
}

pub async fn page(
    State(web): State<Arc<Web>>,
    sent: Result<axum::extract::Query<Sent>, axum::extract::rejection::QueryRejection>,
) -> Response {
    let sent = sent.map(|query| query.0).unwrap_or_default();
    let memory = web.read();
    let now = Utc::now();
    let lang = memory
        .board
        .as_ref()
        .map(|board| board.language)
        .unwrap_or_default();
    let words = Words { lang, now };
    let t = |de, en| words.t(de, en);
    let title = t("Diagnose", "Diagnostics");
    let mut html = format!(
        "<!doctype html><html lang=\"{}\"><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><meta http-equiv=\"refresh\" content=\"20\"><title>{title} · DING Departures</title><link rel=\"icon\" href=\"/icons/icon.svg\" type=\"image/svg+xml\"><link rel=\"stylesheet\" href=\"/preview.css\"><script src=\"/debug.js\" defer></script><main><nav aria-label=\"Navigation\"><a href=\"/\">{}</a><a href=\"/panel\">{}</a><a href=\"/debug\" aria-current=\"page\">{title}</a></nav><h1>{title}</h1>",
        t("de", "en"),
        t("Abfahrtstafel", "Departure board"),
        t("E-Paper-Simulation", "E-paper simulation"),
    );
    let snapshot = memory.board.as_deref();
    let panel = panel_status(&web);
    let uptime = now - web.started_at;

    section(
        &mut html,
        &words,
        t("Dienste", "Services"),
        &[
            Row::Health(
                t("Collector (DING-Abrufe)", "Collector (DING requests)").into(),
                health::collector(snapshot, now),
            ),
            Row::Health(
                t("Web-Vorschau", "Web preview").into(),
                Health {
                    state: Status::Healthy,
                    reason: Reason::Ok,
                },
            ),
            Row::Health(
                t("E-Paper-Anzeige", "E-paper display").into(),
                health::panel(panel.as_ref(), now),
            ),
            text(
                t("Web-Vorschau läuft seit", "Web preview running for"),
                words.span(uptime),
            ),
            text(
                t("Collector läuft seit", "Collector running for"),
                snapshot.map_or("—".into(), |snapshot| {
                    words.span(now - snapshot.started_at)
                }),
            ),
        ],
    );

    {
        let traffic = web
            .traffic
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let rendering = traffic.rendering;
        let hour = traffic.window(now, 60);
        let mut rows = vec![
            text(
                t("Web-Anfragen, letzte 5 min", "Web requests, last 5 min"),
                counts(&words, traffic.window(now, 5)),
            ),
            text(
                t("Web-Anfragen, letzte Stunde", "Web requests, last hour"),
                counts(&words, hour),
            ),
            text(
                t("Web-Anfragen seit Start", "Web requests since start"),
                counts(&words, traffic.total),
            ),
            text(
                t(
                    "Unveränderte Bilder (Browser-Cache), letzte Stunde",
                    "Unchanged images (browser cache), last hour",
                ),
                hour.unchanged.to_string(),
            ),
            text(
                t(
                    "Abgewiesene Anfragen seit Start",
                    "Refused requests since start",
                ),
                traffic.total.denied.to_string(),
            ),
            text(
                t(
                    "Renderzeit Ø / max / zuletzt",
                    "Render time avg / max / last",
                ),
                if rendering.count == 0 {
                    "—".into()
                } else {
                    format!(
                        "{} / {} / {} ms",
                        words.number(rendering.average_ms, 1),
                        words.number(rendering.max_ms, 1),
                        words.number(rendering.last_ms.unwrap_or_default(), 1)
                    )
                },
            ),
        ];
        if let Some(snapshot) = snapshot {
            let ding = snapshot.requests;
            rows.extend([
                text(
                    t(
                        "DING-Abrufe, letzte 5 min / Stunde",
                        "DING requests, last 5 min / hour",
                    ),
                    format!("{} / {}", ding.last_5_minutes, ding.last_hour),
                ),
                text(
                    t("DING-Fehler, letzte Stunde", "DING failures, last hour"),
                    ding.failures_last_hour.to_string(),
                ),
                text(
                    t(
                        "DING-Abrufe seit Start (Fehler)",
                        "DING requests since start (failures)",
                    ),
                    format!("{} ({})", ding.total, ding.failures_total),
                ),
            ]);
        }
        section(&mut html, &words, t("Aufrufe", "Requests"), &rows);
    }

    if let Some(snapshot) = snapshot {
        let rows = source_rows(&words, &snapshot.sources);
        section(&mut html, &words, t("Datenquellen", "Data sources"), &rows);
    }

    if let Some(status) = &panel {
        let mode = match status.mode.as_str() {
            "partial" => t("Teilaktualisierung, wo möglich", "Partial where possible"),
            _ => t("Nur vollständig", "Full refresh only"),
        };
        let palette = status.palette.map(|palette| match palette {
            Palette::Tricolor => t("Schwarz/Weiß/Rot", "Black/white/red"),
            Palette::Grayscale => t("Schwarz/Grau/Weiß", "Black/grey/white"),
            Palette::Monochrome => t("Schwarz/Weiß", "Black/white"),
        });
        let panel = match palette {
            Some(palette) => format!("{} · {palette}", status.panel),
            None => status.panel.clone(),
        };
        section(
            &mut html,
            &words,
            t("E-Paper-Anzeige", "E-paper display"),
            &[
                text(t("Panel · Farben", "Panel · colours"), panel),
                text(
                    t("Modus · Intervall", "Mode · interval"),
                    format!("{mode} · {} s", status.interval_seconds),
                ),
                text(
                    t("Letzte Aktualisierung", "Last refresh"),
                    words.when(status.last_refresh_at),
                ),
                text(
                    t("Dauer der letzten Aktualisierung", "Last refresh took"),
                    status.last_refresh_ms.map_or("—".into(), |ms| {
                        format!("{} s", words.number(ms as f64 / 1000.0, 1))
                    }),
                ),
                text(
                    t("Zuletzt gezeigte Haltestelle", "Last stop shown"),
                    status.last_station.clone().unwrap_or_else(|| "—".into()),
                ),
                text(
                    t(
                        "Aktualisierungen voll / teilweise",
                        "Refreshes full / partial",
                    ),
                    format!("{} / {}", status.full_refreshes, status.partial_refreshes),
                ),
                text(
                    t("Übersprungen (unverändert)", "Skipped (unchanged)"),
                    status.unchanged.to_string(),
                ),
                text(
                    t("Letztes Lebenszeichen", "Last heartbeat"),
                    words.when(status.heartbeat_at),
                ),
                text(
                    t("Läuft seit", "Running for"),
                    status
                        .started_at
                        .map_or("—".into(), |at| words.span(now - at)),
                ),
                text(
                    t("Letzter Fehler", "Last error"),
                    status.last_error.clone().unwrap_or_else(|| "—".into()),
                ),
                text(
                    t("Letzte Art · BUSY-Zeit", "Last kind · BUSY time"),
                    format!(
                        "{} · {}",
                        status
                            .last_kind
                            .as_deref()
                            .map_or("—".into(), |kind| words.refresh_kind(kind)),
                        status
                            .last_busy_ms
                            .map_or("—".into(), |ms| format!("{ms} ms"))
                    ),
                ),
                text(
                    t(
                        "Voll (davon schnell) / teilweise",
                        "Full (of these fast) / partial",
                    ),
                    format!(
                        "{} ({}) / {}",
                        status.full_refreshes, status.fast_refreshes, status.partial_refreshes
                    ),
                ),
                text(
                    t("Letzte volle Aktualisierung", "Last full refresh"),
                    words.when(status.last_full_at),
                ),
                text(
                    t("Letzte Teilaktualisierung", "Last partial refresh"),
                    words.when(status.last_partial_at),
                ),
                text(
                    t(
                        "Teilaktualisierungen seit voller",
                        "Partial refreshes since full",
                    ),
                    status.partials_since_full.to_string(),
                ),
                text(
                    t("Nächste Prüfung", "Next check"),
                    words.when(status.next_refresh_at),
                ),
                text(
                    t("Teilaktualisierung möglich", "Partial refresh supported"),
                    t(
                        if status.supports_partial {
                            "ja"
                        } else {
                            "nein"
                        },
                        if status.supports_partial { "yes" } else { "no" },
                    ),
                ),
                text(
                    t("Anschlüsse", "Wiring"),
                    status.wiring.clone().unwrap_or_else(|| "—".into()),
                ),
                text(
                    t("Wartende Anfrage", "Waiting request"),
                    status.pending.as_ref().map_or("—".into(), |command| {
                        format!(
                            "{} · {}",
                            words.refresh_kind(command.action.name()),
                            words.when(Some(command.requested_at))
                        )
                    }),
                ),
            ],
        );
        let confirmed = sent
            .sent
            .as_deref()
            .and_then(health::PanelAction::parse)
            .filter(|_| sent.at.is_some_and(|at| (now.timestamp() - at).abs() < 60))
            .map(health::PanelAction::name);
        let mode = sent
            .mode
            .as_deref()
            .and_then(ding_departures::panel::PartialMode::parse)
            .map(|mode| mode.name());
        panel_timers(&mut html, &words, status);
        let cycle = sent
            .cycle
            .as_deref()
            .and_then(ding_departures::panel::PartialCycle::parse)
            .map(|cycle| cycle.name());
        panel_controls(
            &mut html,
            &words,
            status,
            &web.command_token,
            confirmed,
            (mode, cycle),
        );
        panel_events(&mut html, &words, status);
    }

    let data = web.path.parent().unwrap_or(Path::new("/"));
    let system = System::read(data);
    let percent = |value: Option<f64>| {
        value.map_or(String::new(), |value| {
            format!(" ({} %)", words.number(value, 0))
        })
    };
    section(
        &mut html,
        &words,
        t("Server", "Server"),
        &[
            text(
                t("Systemlast 1 / 5 / 15 min", "Load 1 / 5 / 15 min"),
                system.load.map_or("—".into(), |load| {
                    format!(
                        "{} / {} / {} · {} {}",
                        words.number(load[0], 2),
                        words.number(load[1], 2),
                        words.number(load[2], 2),
                        system.cpus,
                        t("Kerne", "cores")
                    )
                }),
            ),
            text(
                t("Arbeitsspeicher belegt", "Memory used"),
                match (system.memory_total_kb, system.memory_available_kb) {
                    (Some(total), Some(available)) => format!(
                        "{} {} {}{}",
                        words.bytes(total.saturating_sub(available) * 1024),
                        t("von", "of"),
                        words.bytes(total * 1024),
                        percent(system.memory_used_percent())
                    ),
                    _ => "—".into(),
                },
            ),
            text(
                t("Speicherplatz frei (Daten)", "Disk free (data)"),
                match (system.disk_total_bytes, system.disk_free_bytes) {
                    (Some(total), Some(free)) => format!(
                        "{} {} {}{}",
                        words.bytes(free),
                        t("von", "of"),
                        words.bytes(total),
                        percent(system.disk_used_percent())
                            .replace(')', &format!(" {})", t("belegt", "used")))
                    ),
                    _ => "—".into(),
                },
            ),
            text(
                t("CPU-Temperatur", "CPU temperature"),
                system.temperature_celsius.map_or("—".into(), |celsius| {
                    format!("{} °C", words.number(celsius, 1))
                }),
            ),
            text(
                t("Server läuft seit", "Server up for"),
                system.uptime_seconds.map_or("—".into(), |seconds| {
                    words.span(TimeDelta::seconds(seconds as i64))
                }),
            ),
            text(
                t("Speicher der Web-Vorschau", "Web preview memory"),
                system
                    .process_memory_kb
                    .map_or("—".into(), |kb| words.bytes(kb * 1024)),
            ),
        ],
    );

    let marker = fs::metadata(NTP_MARKER)
        .ok()
        .and_then(|meta| meta.modified().ok())
        .map(DateTime::<Utc>::from);
    let ntp = if marker.is_some() {
        t("Synchronisiert", "Synchronized")
    } else if clock_ready() {
        t("Nicht geprüft", "Unverified")
    } else {
        t("Warte auf NTP", "Waiting for NTP")
    };
    section(
        &mut html,
        &words,
        t("Uhr", "Clock"),
        &[
            text(
                t("Ortszeit", "Local time"),
                now.with_timezone(&chrono_tz::Europe::Berlin)
                    .format("%H:%M:%S")
                    .to_string(),
            ),
            text("NTP", ntp),
            text(
                t("Letzte NTP-Synchronisierung", "Last NTP sync"),
                words.when(marker),
            ),
        ],
    );

    if let Some(snapshot) = snapshot {
        section(
            &mut html,
            &words,
            t(
                "Collector und Offline-Fahrplan",
                "Collector and offline timetable",
            ),
            &[
                text(
                    t("Datensatz aktualisiert", "Dataset updated"),
                    words.when(Some(snapshot.updated_at)),
                ),
                text(
                    t("Letzte Fahrplanprüfung", "Last timetable check"),
                    words.when(snapshot.timetable.checked_at),
                ),
                text(
                    t("Nächste Fahrplanprüfung", "Next timetable check"),
                    if snapshot.timetable.fetching {
                        t("Läuft gerade", "In progress").into()
                    } else {
                        words.when(snapshot.timetable.next_check_at)
                    },
                ),
                text(
                    t(
                        "Fehlgeschlagene Prüfungen in Folge",
                        "Consecutive failed checks",
                    ),
                    snapshot.timetable.consecutive_failures.to_string(),
                ),
                text(
                    t("Haltestellen im Cache", "Cached stops"),
                    snapshot.timetable.cached_stops.to_string(),
                ),
                text(
                    t("Fahrplanfehler", "Timetable error"),
                    snapshot
                        .timetable
                        .error
                        .clone()
                        .unwrap_or_else(|| "—".into()),
                ),
            ],
        );
        for board in &snapshot.boards {
            let pull = &board.pull;
            section(
                &mut html,
                &words,
                &board.name,
                &[
                    text(
                        t("Letzter Abruf", "Last request"),
                        words.when(pull.attempted_at),
                    ),
                    text(
                        t("Letzter erfolgreicher Abruf", "Last successful request"),
                        words.when(pull.succeeded_at),
                    ),
                    text(
                        t("Nächster Abruf", "Next request"),
                        words.when(pull.next_at),
                    ),
                    text(
                        t("Dauer", "Duration"),
                        pull.elapsed_ms.map_or("—".into(), |ms| format!("{ms} ms")),
                    ),
                    text(
                        t("Erfolge / Versuche", "Successes / attempts"),
                        format!("{} / {}", pull.successes, pull.attempts),
                    ),
                    text(
                        t("Fehler in Folge", "Consecutive failures"),
                        pull.consecutive_failures.to_string(),
                    ),
                    text(
                        t("Fehler", "Error"),
                        pull.error.clone().unwrap_or_else(|| "—".into()),
                    ),
                    text(
                        t("Abfahrten von", "Departures from"),
                        if pull.answer.fallback {
                            t(
                                "EFA-BW (DING antwortet nicht)",
                                "EFA-BW (DING not answering)",
                            )
                        } else {
                            "DING"
                        },
                    ),
                    text(
                        t(
                            "Aussortiert: unplausibel / doppelt / Vorhersage ignoriert",
                            "Left out: implausible / repeated / prediction ignored",
                        ),
                        format!(
                            "{} / {} / {}",
                            pull.answer.rejected,
                            pull.answer.duplicates,
                            pull.answer.ignored_predictions
                        ),
                    ),
                    text(
                        t("Mit SWU-Zeit", "With SWU time"),
                        pull.answer.swu_merged.to_string(),
                    ),
                    text(
                        t(
                            "Bekannte Linien der Haltestelle",
                            "Lines the stop advertises",
                        ),
                        pull.answer.serving_lines.map_or_else(
                            || {
                                t("unbekannt (Abfahrten genügen)", "unknown (from departures)")
                                    .into()
                            },
                            |count| count.to_string(),
                        ),
                    ),
                    text(
                        t("Offline-Fahrplan bis", "Offline timetable through"),
                        board
                            .timetable_through
                            .map_or("—".into(), |date| date.to_string()),
                    ),
                ],
            );
        }
    }
    html.push_str("<footer><a href=\"/api/v1/diagnostics\">JSON</a>");
    html.push_str(&super::credits());
    html.push_str("</footer></main></html>");
    super::media("text/html; charset=utf-8", html)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_match_only_when_identical() {
        assert!(same_secret("abc123", "abc123"));
        assert!(same_secret("", ""));
        for other in ["abc124", "abc12", "abc1234", "", "ABC123"] {
            assert!(!same_secret("abc123", other), "{other}");
        }
    }

    #[test]
    fn traffic_keeps_an_hour_of_minutes() {
        let start: Time = "2026-12-11T22:00:10Z".parse().unwrap();
        let mut traffic = Traffic::default();
        for minute in 0..90 {
            let at = start + TimeDelta::minutes(minute);
            traffic.add(at, |counts| counts.requests += 1);
            traffic.add(at, |counts| counts.frames += 2);
        }
        let now = start + TimeDelta::minutes(89);
        assert_eq!(traffic.minutes.len(), 60);
        assert_eq!(traffic.window(now, 5).requests, 5);
        assert_eq!(traffic.window(now, 60).frames, 120);
        assert_eq!(traffic.total.requests, 90);
        // Quiet minutes leave no gaps in the arithmetic.
        let later = now + TimeDelta::minutes(30);
        assert_eq!(traffic.window(later, 60).requests, 30);
        assert_eq!(traffic.window(later, 5).requests, 0);
    }

    #[test]
    fn rendering_tracks_average_maximum_and_last() {
        let mut traffic = Traffic::default();
        for ms in [10.0, 30.0, 20.0] {
            traffic.rendered(ms);
        }
        let rendering = traffic.rendering;
        assert_eq!(rendering.count, 3);
        assert!((rendering.average_ms - 20.0).abs() < 1e-9);
        assert_eq!((rendering.max_ms, rendering.last_ms), (30.0, Some(20.0)));
    }

    #[test]
    fn words_format_numbers_sizes_and_times_per_language() {
        let now: Time = "2026-12-11T22:30:00Z".parse().unwrap();
        let de = Words {
            lang: Language::De,
            now,
        };
        let en = Words {
            lang: Language::En,
            now,
        };
        assert_eq!(de.number(0.523, 2), "0,52");
        assert_eq!(en.number(0.523, 2), "0.52");
        assert_eq!(de.bytes(3_884_188 * 1024), "4,0 GB");
        assert_eq!(en.bytes(512), "512 B");
        assert_eq!(en.bytes(123_456_789), "123 MB");
        assert_eq!(de.span(TimeDelta::seconds(42)), "42 s");
        assert_eq!(de.span(TimeDelta::minutes(185)), "3 h 5 min");
        assert_eq!(de.span(TimeDelta::hours(50)), "2 T 2 h");
        assert_eq!(en.span(TimeDelta::hours(48)), "2 d");
        assert_eq!(de.relative(now - TimeDelta::seconds(12)), "vor 12 s");
        assert_eq!(en.relative(now - TimeDelta::minutes(5)), "5 min ago");
        assert_eq!(de.relative(now + TimeDelta::seconds(40)), "in 40 s");
        // 22:29:48 UTC is 23:29:48 in Berlin, today.
        assert_eq!(
            de.when(Some(now - TimeDelta::seconds(12))),
            "23:29:48 · vor 12 s"
        );
        assert_eq!(
            de.when(Some(now - TimeDelta::days(2))),
            "09.12.2026 23:30 · vor 2 T"
        );
        assert_eq!(de.when(None), "—");
    }

    #[test]
    fn request_counts_read_as_a_sentence() {
        let de = Words {
            lang: Language::De,
            now: Utc::now(),
        };
        let counts = Counts {
            requests: 28,
            pages: 14,
            frames: 12,
            ..Counts::default()
        };
        assert_eq!(
            super::counts(&de, counts),
            "28 gesamt · 14 Seiten · 12 Bilder"
        );
    }

    #[test]
    fn states_and_reasons_are_worded() {
        let now = Utc::now();
        let de = Words {
            lang: Language::De,
            now,
        };
        assert_eq!(de.state(Status::Unhealthy), "Gestört");
        assert_eq!(
            de.reason(&Reason::NoHeartbeat { minutes: 12 }),
            "Seit 12 min kein Lebenszeichen"
        );
        assert_eq!(de.reason(&Reason::Ok), "");
        let mut html = String::new();
        let health = Health {
            state: Status::Degraded,
            reason: Reason::PanelError {
                message: "<busy>".into(),
            },
        };
        section(
            &mut html,
            &de,
            "Dienste",
            &[Row::Health("E-Paper".into(), health)],
        );
        assert!(html.contains("status status-degraded\">Eingeschränkt"));
        assert!(html.contains("Fehler: &lt;busy&gt;"), "{html}");
    }
}

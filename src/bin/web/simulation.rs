// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! The e-paper simulation (`/panel`): runs the panel service's refresh
//! planner on a virtual clock over the next hour and hands the browser the
//! refreshes and the panel's frames, which it plays back with the look and
//! timing of the real panel.

use super::{Web, media};
use axum::{
    extract::{Path, Query, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use chrono::{TimeDelta, Utc};
use ding_departures::{
    config::{Language, clock_ready},
    model::Time,
    panel::Model,
    refresh::{
        Setup,
        simulate::{Kind, simulate},
    },
    render,
};
use serde::Deserialize;
use std::{collections::HashMap, sync::Arc};

/// How far ahead the simulation looks.
const HORIZON: TimeDelta = TimeDelta::minutes(60);
const CACHED_RUNS: usize = 6;

/// A finished simulation, kept until the data or the panel changes.
pub struct Simulation {
    stamp: Option<ding_departures::storage::FileStamp>,
    model: Model,
    configured: Model,
    partial: bool,
    minimum: u64,
    max_partials: u8,
    /// Identifies this run in frame URLs, so a page never mixes two runs.
    generation: u64,
    from: Time,
    json: axum::body::Bytes,
    /// Distinct frames, run-length encoded (see [`run_lengths`]).
    frames: Vec<axum::body::Bytes>,
}

#[derive(Deserialize)]
pub struct SimulationQuery {
    panel: Option<String>,
    /// Start again from now, rather than reuse a run with the same data.
    fresh: Option<bool>,
}

/// Panel frames as runs: one byte for the ink (0 paper, 1 black, 2 accent),
/// two bytes (little-endian) for the run's length.
pub fn run_lengths(pixels: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut rest = pixels;
    while let Some(&ink) = rest.first() {
        let length = rest
            .iter()
            .take(u16::MAX as usize)
            .take_while(|&&pixel| pixel == ink)
            .count();
        out.push(ink);
        out.extend_from_slice(&(length as u16).to_le_bytes());
        rest = &rest[length..];
    }
    out
}

fn describe(model: Model, language: Language) -> String {
    let resolution = model.resolution();
    let colours = match model {
        Model::ColorV1 | Model::ColorV2 => language.pick("Schwarz/Weiß/Rot", "black/white/red"),
        Model::MonoV2 => language.pick("Schwarz/Weiß, Graustufen", "black/white, grey levels"),
        Model::MonoV1 => language.pick("Schwarz/Weiß", "black/white"),
    };
    format!(
        "{} · {} × {} · {colours}",
        model.name(),
        resolution.width,
        resolution.height
    )
}

/// Reuses a matching simulation or runs the refresh planner against a fixed dataset.
/// Each generation owns its serialized timeline and compressed frames.
fn run(
    web: &Web,
    wanted: Option<&str>,
    fresh: bool,
) -> Result<Arc<Simulation>, (StatusCode, &'static str)> {
    let status = super::diagnostics::panel_status(web);
    let configured = status
        .as_ref()
        .and_then(|status| Model::parse(&status.panel).ok())
        .unwrap_or(Model::DEFAULT);
    let model = match wanted {
        Some(name) if !name.is_empty() => {
            Model::parse(name).map_err(|_| (StatusCode::BAD_REQUEST, "Unknown panel"))?
        }
        _ => configured,
    };
    let (stamp, snapshot) = {
        let memory = web.read();
        (memory.stamp, memory.board.clone())
    };
    let snapshot = snapshot
        .filter(|snapshot| !snapshot.boards.is_empty())
        .ok_or((StatusCode::SERVICE_UNAVAILABLE, "No data"))?;
    if !clock_ready() {
        return Err((StatusCode::SERVICE_UNAVAILABLE, "Clock not synchronized"));
    }
    // The configured panel runs as the panel service has it set up;
    // other panels with their defaults.
    let setup = match &status {
        Some(status) if model == configured => Setup {
            model,
            partial: model.partial() && status.mode == "partial",
            minimum: status.interval_seconds.max(30),
            max_partials: status
                .max_partials
                .unwrap_or(ding_departures::refresh::MAX_PARTIALS),
        },
        _ => Setup::new(model),
    };
    let now = Utc::now();
    if let Some(simulation) = web
        .simulation
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .iter()
        .rev()
        .find(|simulation| {
            let age = now - simulation.from;
            simulation.stamp == stamp
                && simulation.model == model
                && simulation.configured == configured
                && simulation.partial == setup.partial
                && simulation.minimum == setup.minimum
                && simulation.max_partials == setup.max_partials
                && age >= TimeDelta::zero()
                && age < HORIZON / 2
                && !(fresh && age > TimeDelta::seconds(30))
        })
        .cloned()
    {
        return Ok(simulation);
    }
    let palette = model.palette(snapshot.palette);
    let from = now - TimeDelta::nanoseconds(i64::from(now.timestamp_subsec_nanos()));
    let until = from + HORIZON;
    let events = simulate(&snapshot, setup, palette, from, until);
    let mut index: HashMap<&[u8], usize> = HashMap::new();
    let mut frames = Vec::new();
    let mut rows = Vec::new();
    for event in &events {
        let next = index.len();
        let frame = *index.entry(event.frame.as_slice()).or_insert_with(|| {
            frames.push(axum::body::Bytes::from(run_lengths(&event.frame)));
            next
        });
        rows.push(serde_json::json!({
            "at": event.at.timestamp(),
            "kind": match event.kind {
                Kind::Full => "full",
                Kind::Fast => "fast",
                Kind::Partial => "partial",
            },
            "seconds": event.seconds,
            "regions": event.regions.iter()
                .map(|region| [region.left, region.top, region.right, region.bottom])
                .collect::<Vec<_>>(),
            "frame": frame,
            "stop": event.view,
            "dropped": event.dropped,
        }));
    }
    let cached = web
        .simulation
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let generation = cached.back().map_or_else(
        || web.started_at.timestamp_micros().max(0) as u64,
        |previous| previous.generation + 1,
    );
    drop(cached);
    let resolution = model.resolution();
    let language = snapshot.language;
    let json = serde_json::json!({
        "api_version": ding_departures::http_api::VERSION_V1,
        "generation": generation,
        "panel": model.name(),
        "configured": configured.name(),
        "panels": Model::ALL.iter().map(|model| serde_json::json!({
            "name": model.name(),
            "label": describe(*model, language),
        })).collect::<Vec<_>>(),
        "partial": setup.partial,
        "minimum": setup.minimum,
        "palette": palette,
        "colors": &render::colors(palette)[..3],
        "width": resolution.width,
        "height": resolution.height,
        "from": from.timestamp(),
        "until": until.timestamp(),
        "data_at": snapshot.updated_at.timestamp(),
        "stops": snapshot.boards.iter().map(|board| board.name.clone()).collect::<Vec<_>>(),
        "events": rows,
    });
    let simulation = Arc::new(Simulation {
        stamp,
        model,
        configured,
        partial: setup.partial,
        minimum: setup.minimum,
        max_partials: setup.max_partials,
        generation,
        from,
        json: serde_json::to_vec(&json).unwrap_or_default().into(),
        frames,
    });
    let mut cached = web
        .simulation
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if cached.len() == CACHED_RUNS {
        cached.pop_front();
    }
    cached.push_back(simulation.clone());
    Ok(simulation)
}

/// How long a request waits for a simulation already running (on a slow
/// Pi one can take a minute) before it asks the browser to try again.
const QUEUE: std::time::Duration = std::time::Duration::from_secs(120);

/// `/panel/simulation.json`: the refreshes of the next hour. One simulation
/// runs at a time; later requests wait for it and mostly reuse its result.
pub async fn timeline(
    State(web): State<Arc<Web>>,
    Query(query): Query<SimulationQuery>,
) -> Response {
    let Ok(Ok(permit)) =
        tokio::time::timeout(QUEUE, web.simulation_slot.clone().acquire_owned()).await
    else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            [(header::RETRY_AFTER, "2")],
            "Simulation busy",
        )
            .into_response();
    };
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        run(&web, query.panel.as_deref(), query.fresh.unwrap_or(false))
    })
    .await;
    match result {
        Ok(Ok(simulation)) => media("application/json", simulation.json.clone()),
        Ok(Err(error)) => error.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// `/panel/frame/{generation}/{index}`: one frame of a simulation.
pub async fn frame(
    State(web): State<Arc<Web>>,
    Path((generation, index)): Path<(u64, usize)>,
) -> Response {
    let cached = web
        .simulation
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .iter()
        .find(|simulation| simulation.generation == generation)
        .and_then(|simulation| simulation.frames.get(index).cloned());
    match cached {
        Some(bytes) => (
            [
                (header::CONTENT_TYPE, "application/octet-stream"),
                (header::CACHE_CONTROL, "private, max-age=3600"),
            ],
            bytes,
        )
            .into_response(),
        None => (StatusCode::NOT_FOUND, "Simulation has moved on").into_response(),
    }
}

/// `/panel`: the simulation page.
/// Renders the simulation controls and embeds localized strings for the player.
pub async fn page(State(web): State<Arc<Web>>) -> Response {
    let language = web
        .read()
        .board
        .as_ref()
        .map(|board| board.language)
        .unwrap_or_default();
    let strings = strings(language);
    let mut page = include_str!("../../../assets/panel.html").to_owned();
    for (key, value) in [
        ("language", language.pick("de", "en").to_owned()),
        (
            "title",
            language
                .pick("E-Paper-Simulation", "E-paper simulation")
                .to_owned(),
        ),
        ("board", language.pick("Abfahrtstafel", "Departure board").into()),
        ("diagnostics", language.pick("Diagnose", "Diagnostics").into()),
        (
            "lead",
            language
                .pick(
                    "So würde das E-Paper-Display die nächste Stunde aktualisieren: dieselbe Planung wie der Panel-Dienst, mit den aktuellen Daten und ohne neue Daten. Ablauf und Dauer der Aktualisierungen sind nachgebildet.",
                    "How the e-paper panel would refresh over the next hour: the panel service's own planning, with the current data and no new data. The look and length of each refresh are approximated.",
                )
                .into(),
        ),
        ("strings", super::diagnostics::escape(&strings)),
    ] {
        page = page.replace(&format!("{{{{{key}}}}}"), &value);
    }
    let note = super::source_note(web.read().board.as_deref());
    media(
        "text/html; charset=utf-8",
        page.replace("{{credits}}", &super::credits())
            .replace("{{sources}}", &note),
    )
}

/// Texts for the page script, as JSON.
fn strings(language: Language) -> String {
    let pick = |de: &str, en: &str| language.pick(de, en).to_owned();
    serde_json::json!({
        "locale": pick("de-DE", "en-GB"),
        "full": pick("Vollständige Aktualisierung", "Full refresh"),
        "fast": pick("Schnelle Vollaktualisierung", "Fast full refresh"),
        "partial": pick("Teilaktualisierung", "Partial refresh"),
        "fullShort": pick("Voll", "Full"),
        "fastShort": pick("Schnell", "Fast"),
        "partialShort": pick("Teil", "Partial"),
        "idle": pick("Ruht", "Idle"),
        "next": pick("nächste", "next"),
        "none": pick("keine weitere in dieser Stunde", "none left this hour"),
        "windows": pick("Fenster", "windows"),
        "window": pick("Fenster", "window"),
        "dropped": pick("„zu knapp“ entfernt", "\u{201c}too late\u{201d} removed"),
        "rotate": pick("Haltestelle", "Stop"),
        "before": pick("Panel-Dienst startet", "Panel service starts"),
        "live": pick("Live", "Live"),
        "play": pick("Abspielen", "Play"),
        "pause": pick("Anhalten", "Pause"),
        "now": pick("Jetzt", "Now"),
        "rerun": pick("Neu simulieren", "Simulate again"),
        "showWindows": pick("Fenster markieren", "Mark windows"),
        "speed": pick("Tempo", "Speed"),
        "panel": pick("Display", "Panel"),
        "configured": pick("eingestellt", "configured"),
        "time": pick("Zeit", "Time"),
        "kind": pick("Art", "Kind"),
        "duration": pick("Dauer", "Duration"),
        "details": pick("Details", "Details"),
        "summary": pick("In der nächsten Stunde", "Over the next hour"),
        "busy": pick("Display beschäftigt", "Panel busy"),
        "partialOff": pick("Teilaktualisierung aus", "Partial refresh off"),
        "dataAt": pick("Daten von", "Data from"),
        "loading": pick("Simuliere …", "Simulating …"),
        "failed": pick("Keine Daten für die Simulation.", "No data to simulate."),
        "noClock": pick(
            "Die Uhr des Pi ist noch nicht synchronisiert.",
            "The Pi's clock is not synchronized yet.",
        ),
        "error": pick("Simulation fehlgeschlagen", "Simulation failed"),
        "seconds": pick("s", "s"),
        "minutes": pick("min", "min"),
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_run_length_encode() {
        let pixels = [0, 0, 0, 1, 2, 2];
        assert_eq!(run_lengths(&pixels), [0, 3, 0, 1, 1, 0, 2, 2, 0]);
        let long = vec![1u8; 70_000];
        let runs = run_lengths(&long);
        assert_eq!(runs, [1, 0xff, 0xff, 1, 0x71, 0x11]);
        assert!(run_lengths(&[]).is_empty());
    }
}

// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! DING's departure monitor (EFA `XML_DM_REQUEST`) and stop finder
//! (`XML_STOPFINDER_REQUEST`): parsing their answers, and (with the
//! `collector` feature) requesting departures.

use crate::{
    config::{Language, Station},
    model::{Departure, Notice, Time, Vehicle},
};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[cfg(feature = "collector")]
mod failover;
#[cfg(feature = "collector")]
mod http;
#[cfg(feature = "collector")]
pub use failover::{Failover, Fetched};
#[cfg(feature = "collector")]
pub use http::{Failure, client, request, serving_lines, swu_departures, swu_stops};
mod departures;
pub mod swu;

pub use departures::serving_lines as parse_serving_lines;
pub use departures::{next_departure, service_catalog};

/// DING's EFA server.
pub const DING_BASE: &str = "https://www.ding.eu/ding3";
/// The EFA server of Baden-Württemberg (EFA-BW): the same software and data,
/// asked when DING does not answer.
pub const BW_BASE: &str = "https://www.efa-bw.de/nvbw";
/// DING's departure monitor.
pub const DEPARTURES_URL: &str = "https://www.ding.eu/ding3/XML_DM_REQUEST";
/// DING's stop finder.
pub const STOPS_URL: &str = "https://www.ding.eu/ding3/XML_STOPFINDER_REQUEST";
/// Largest DING response accepted, in bytes.
pub const LIMIT: u64 = 4 * 1024 * 1024;

/// DING's name for `language`: the language of the texts in its answers
/// (notices, where DING has them in that language).
pub fn language_code(language: Language) -> &'static str {
    language.pick("de", "en")
}

/// Query of a departure monitor request for the stop `id`, with texts in
/// `language`.
pub fn departures_query(id: &str, language: Language) -> [(&'static str, &str); 7] {
    [
        ("name_dm", id),
        ("type_dm", "stop"),
        ("useRealtime", "1"),
        ("mode", "direct"),
        ("outputFormat", "rapidJSON"),
        ("limit", "60"),
        ("language", language_code(language)),
    ]
}

/// How plausible a departure answer was.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Quality {
    /// Departures in the answer that were looked at.
    pub events: usize,
    /// Left out as implausible: no line, no time, or too far ahead.
    pub rejected: usize,
    /// Left out as the same departure again.
    pub duplicates: usize,
    /// Left out by the stop's own line and direction filters.
    pub filtered: usize,
    /// Predictions ignored for being too far from the timetable.
    pub ignored_predictions: usize,
}

/// What DING reports for one stop.
pub struct Live {
    /// Stop name.
    pub name: Option<String>,
    /// Lines serving the stop.
    pub lines: Vec<String>,
    /// Departures in board order.
    pub departures: Vec<Departure>,
    /// Service notices.
    pub notices: Vec<Notice>,
    /// What was left out of the answer.
    pub quality: Quality,
}

fn text<'a>(node: &'a Value, key: &str) -> Option<&'a str> {
    node.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}
fn plain_html(html: &str) -> String {
    let mut plain = String::new();
    let mut in_tag = false;
    for ch in html.chars() {
        match (ch, in_tag) {
            ('<', false) => {
                in_tag = true;
                plain.push(' ');
            }
            ('>', true) => in_tag = false,
            (_, false) => plain.push(ch),
            _ => {}
        }
    }
    html_escape::decode_html_entities(&plain)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Adds a notice from its HTML title and HTML body: plain text, the longest
/// body per title, at most 40 notices.
fn push_notice(notices: &mut Vec<Notice>, title: Option<&str>, body: Option<&str>) {
    let Some(title) = title else { return };
    let title: String = plain_html(title).chars().take(240).collect();
    if title.is_empty() {
        return;
    }
    let body: String = plain_html(body.unwrap_or("")).chars().take(2400).collect();
    if let Some(previous) = notices.iter_mut().find(|notice| notice.title == title) {
        if previous.body.len() < body.len() {
            previous.body = body;
        }
    } else if notices.len() < 40 {
        notices.push(Notice { title, body });
    }
}

/// Turns a DING response into departures and notices for `station`.
pub fn parse(payload: &Value, station: &Station, now: Time) -> Result<Live> {
    parse_from(payload, station, now, now)
}

/// Like `parse`, but keeps departures whose time is after `keep_after`
/// rather than after `now`: SWU may still see a vehicle at the stop that
/// DING has already sent on (see `swu::sharpen`).
pub fn parse_from(payload: &Value, station: &Station, now: Time, keep_after: Time) -> Result<Live> {
    departures::parse_from(payload, station, now, keep_after)
}

/// Query of a serving lines request: the lines of the stop `id`.
pub fn serving_lines_query(id: &str, language: Language) -> [(&'static str, &str); 5] {
    [
        ("outputFormat", "rapidJSON"),
        ("mode", "odv"),
        ("type_sl", "stopID"),
        ("name_sl", id),
        ("language", language_code(language)),
    ]
}

/// Query of a stop finder request for stops named like `name`, with texts
/// in `language`.
pub fn stops_query(name: &str, language: Language) -> [(&'static str, &str); 5] {
    [
        ("outputFormat", "rapidJSON"),
        ("type_sf", "stop"),
        ("name_sf", name),
        ("anyMaxSizeHitList", "20"),
        ("language", language_code(language)),
    ]
}

/// A stop the stop finder found.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StopMatch {
    /// DING stop ID, for example `de:08421:1202`.
    pub id: String,
    /// Full name, usually with the town: "Ulm, Multscherschule".
    pub name: String,
    /// The stop's own name: "Multscherschule".
    pub short: String,
    /// The town.
    pub place: Option<String>,
    /// Kinds of vehicles serving it.
    pub vehicles: Vec<Vehicle>,
}

/// The stops in a stop finder answer, best matches first, at most 20.
pub fn parse_stops(payload: &Value) -> Vec<StopMatch> {
    let Some(locations) = payload["locations"].as_array() else {
        return Vec::new();
    };
    let mut found: Vec<(i64, StopMatch)> = Vec::new();
    for location in locations {
        let Some(id) = text(location, "id") else {
            continue;
        };
        let global = location["isGlobalId"].as_bool() != Some(false) && id.contains(':');
        if text(location, "type") != Some("stop") || !global || id.len() > 80 {
            continue;
        }
        if found.iter().any(|(_, stop)| stop.id == id) {
            continue;
        }
        let name = plain_html(text(location, "name").unwrap_or(id));
        let short = text(location, "disassembledName")
            .map(plain_html)
            .unwrap_or_else(|| name.clone());
        let place = text(&location["parent"], "name").map(plain_html);
        let classes = location["productClasses"]
            .as_array()
            .or_else(|| location["assignedStops"][0]["productClasses"].as_array());
        let mut vehicles = Vec::new();
        for class in classes.into_iter().flatten().filter_map(Value::as_u64) {
            let vehicle = match class {
                0..=2 => Vehicle::Train,
                3 | 4 => Vehicle::Tram,
                5..=7 | 10 => Vehicle::Bus,
                _ => continue,
            };
            if !vehicles.contains(&vehicle) {
                vehicles.push(vehicle);
            }
        }
        let quality = location["matchQuality"].as_i64().unwrap_or(0)
            + i64::from(location["isBest"].as_bool() == Some(true)) * 1_000_000;
        found.push((
            quality,
            StopMatch {
                id: id.to_owned(),
                name,
                short,
                place,
                vehicles,
            },
        ));
    }
    found.sort_by_key(|(quality, _)| std::cmp::Reverse(*quality));
    found.into_iter().take(20).map(|(_, stop)| stop).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_ask_for_the_board_language() {
        let lang = |query: &[(&str, &str)]| {
            query
                .iter()
                .find(|(name, _)| *name == "language")
                .map(|(_, value)| value.to_string())
        };
        assert_eq!(
            lang(&departures_query("de:08421:1202", Language::De)).as_deref(),
            Some("de")
        );
        assert_eq!(
            lang(&departures_query("de:08421:1202", Language::En)).as_deref(),
            Some("en")
        );
        assert_eq!(
            lang(&stops_query("Ehinger Tor", Language::En)).as_deref(),
            Some("en")
        );
    }

    #[test]
    fn html_notices_become_plain_text() {
        assert_eq!(
            plain_html("<p>Gro&szlig;e<br>Stra&szlig;e</p>\n  <b>gesperrt</b>"),
            "Große Straße gesperrt"
        );
        assert_eq!(plain_html("a &lt; b &amp;&amp; c"), "a < b && c");
        assert_eq!(plain_html("<p></p>"), "");
    }

    #[test]
    fn the_stop_finder_lists_stops_best_first() {
        let payload = serde_json::json!({
            "version": "10.4",
            "locations": [
                {"id":"de:08421:1201","isGlobalId":true,"name":"Ulm, Theater",
                 "disassembledName":"Theater","type":"stop","matchQuality":700,
                 "parent":{"id":"placeID:8421000:20","name":"Ulm","type":"locality"},
                 "productClasses":[4,5]},
                {"id":"de:08421:1202","isGlobalId":true,"name":"Ulm, Multscherschule",
                 "disassembledName":"Multscherschule","type":"stop","isBest":true,
                 "parent":{"id":"placeID:8421000:20","name":"Ulm","type":"locality"},
                 "assignedStops":[{"id":"de:08421:1202","productClasses":[4,5],"connectingMode":100}],
                 "properties":{"stopId":"9001202"}},
                {"id":"streetID:1500000123","type":"street","name":"Ulm, Multscherweg"},
                {"id":"9001202","isGlobalId":false,"type":"stop","name":"Duplicate"},
                {"id":"de:08421:1202","isGlobalId":true,"type":"stop","name":"Again"}
            ]
        });
        let stops = parse_stops(&payload);
        let ids: Vec<_> = stops.iter().map(|stop| stop.id.as_str()).collect();
        assert_eq!(ids, ["de:08421:1202", "de:08421:1201"]);
        assert_eq!(stops[0].short, "Multscherschule");
        assert_eq!(stops[0].place.as_deref(), Some("Ulm"));
        assert_eq!(stops[0].vehicles, [Vehicle::Tram, Vehicle::Bus]);
        assert!(parse_stops(&serde_json::json!({"locations": {}})).is_empty());
        assert!(parse_stops(&serde_json::json!(null)).is_empty());
    }

    #[test]
    fn notices_are_deduplicated_and_bounded() {
        let mut notices = Vec::new();
        push_notice(&mut notices, Some("Umleitung"), Some("kurz"));
        push_notice(&mut notices, Some("Umleitung"), Some("länger als vorher"));
        push_notice(&mut notices, Some("<i></i>"), Some("ohne Titel"));
        push_notice(&mut notices, None, Some("ohne Titel"));
        push_notice(&mut notices, Some("Nur Titel"), None);
        assert_eq!(notices.len(), 2);
        assert_eq!(notices[0].title, "Umleitung");
        assert_eq!(notices[0].body, "länger als vorher", "the longer body wins");
        assert_eq!(
            (notices[1].title.as_str(), notices[1].body.as_str()),
            ("Nur Titel", "")
        );

        let mut notices = Vec::new();
        for n in 0..60 {
            push_notice(&mut notices, Some(&format!("Meldung {n}")), Some("x"));
        }
        assert_eq!(notices.len(), 40);
        let mut notices = Vec::new();
        push_notice(
            &mut notices,
            Some(&"T".repeat(500)),
            Some(&"B".repeat(5000)),
        );
        assert_eq!(notices[0].title.chars().count(), 240);
        assert_eq!(notices[0].body.chars().count(), 2400);
    }

    #[test]
    fn serving_lines_are_asked_for_by_stop() {
        let query = serving_lines_query("de:08421:1350", Language::En);
        assert!(query.contains(&("name_sl", "de:08421:1350")));
        assert!(query.contains(&("mode", "odv")));
        assert!(query.contains(&("language", "en")));
    }
}

#[cfg(any(feature = "collector", feature = "public-web"))]
mod retry;
#[cfg(any(feature = "collector", feature = "public-web"))]
pub use retry::retry_after;

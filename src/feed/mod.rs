// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! DING's departure monitor (EFA `XML_DM_REQUEST`) and stop finder
//! (`XML_STOPFINDER_REQUEST`): parsing their answers, and (with the
//! `collector` feature) requesting departures.

use crate::{
    config::{Language, Station},
    model::{Departure, Notice, Time, Vehicle, sorted_lines},
};
use anyhow::{Result, ensure};
use chrono::{NaiveDate, TimeZone, Utc};
use chrono_tz::Europe::Berlin;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[cfg(feature = "collector")]
mod http;
#[cfg(feature = "collector")]
pub use http::{Failure, client, request, swu_departures, swu_stops};
pub mod swu;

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
        ("outputFormat", "JSON"),
        ("limit", "60"),
        ("language", language_code(language)),
    ]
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
}

fn text<'a>(node: &'a Value, key: &str) -> Option<&'a str> {
    node.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}
fn number(node: &Value, key: &str) -> Option<u32> {
    let value = node.get(key)?;
    value
        .as_u64()
        .and_then(|n| n.try_into().ok())
        .or_else(|| value.as_str()?.parse().ok())
}

fn timestamp(node: &Value, now: Time) -> Option<Time> {
    let local = NaiveDate::from_ymd_opt(
        number(node, "year")?.try_into().ok()?,
        number(node, "month")?,
        number(node, "day")?,
    )?
    .and_hms_opt(
        number(node, "hour")?,
        number(node, "minute")?,
        number(node, "second").unwrap_or(0),
    )?;
    match Berlin.from_local_datetime(&local) {
        chrono::LocalResult::Single(value) => Some(value.with_timezone(&Utc)),
        chrono::LocalResult::Ambiguous(first, second) => [first, second]
            .into_iter()
            .map(|date| date.with_timezone(&Utc))
            .min_by_key(|date| (*date - now).num_seconds().unsigned_abs()),
        chrono::LocalResult::None => None,
    }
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

fn gather(node: &Value, notices: &mut Vec<Notice>) {
    if let Some(title) = text(node, "infoLinkText") {
        let title: String = plain_html(title).chars().take(240).collect();
        if title.is_empty() {
            return;
        }
        let info = &node["infoText"];
        let body: String = plain_html(
            text(info, "content")
                .or_else(|| text(info, "htmlText"))
                .unwrap_or(""),
        )
        .chars()
        .take(2400)
        .collect();
        if let Some(previous) = notices.iter_mut().find(|notice| notice.title == title) {
            if previous.body.len() < body.len() {
                previous.body = body;
            }
        } else if notices.len() < 40 {
            notices.push(Notice { title, body });
        }
    } else if let Some(values) = node.as_array() {
        for value in values {
            gather(value, notices);
        }
    } else if let Some(values) = node.as_object() {
        for value in values.values() {
            gather(value, notices);
        }
    }
}

/// The earliest departure after `now` in a departure monitor answer, of any
/// service and not cancelled; predicted where DING has a prediction.
pub fn next_departure(payload: &Value, now: Time) -> Option<Time> {
    payload["departureList"]
        .as_array()?
        .iter()
        .filter(|row| {
            !text(row, "realtimeTripStatus")
                .unwrap_or("")
                .split('|')
                .any(|value| value.contains("CANCEL") || value == "DELETED")
        })
        .filter_map(|row| {
            timestamp(&row["realDateTime"], now).or_else(|| timestamp(&row["dateTime"], now))
        })
        .filter(|at| *at > now)
        .min()
}

/// Turns a DING response into departures and notices for `station`.
pub fn parse(payload: &Value, station: &Station, now: Time) -> Result<Live> {
    parse_from(payload, station, now, now)
}

/// Like `parse`, but keeps departures whose time is after `keep_after`
/// rather than after `now`: SWU may still see a vehicle at the stop that
/// DING has already sent on (see `swu::sharpen`).
pub fn parse_from(payload: &Value, station: &Station, now: Time, keep_after: Time) -> Result<Live> {
    let point = &payload["dm"]["points"]["point"];
    ensure!(
        text(&point["ref"], "gid") == Some(station.id.as_str()),
        "DING returned a different or unknown stop"
    );
    let mut live = Live {
        name: text(point, "name").map(str::to_owned),
        lines: Vec::new(),
        departures: Vec::new(),
        notices: Vec::new(),
    };
    gather(&point["infos"], &mut live.notices);
    let services = &payload["servingLines"]["lines"];
    let services = services
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_else(|| std::slice::from_ref(services));
    for entry in services {
        let line = &entry["mode"]["line"];
        if let Some(label) = text(line, "number")
            && station.matches(label, text(line, "destination").unwrap_or(""))
        {
            live.lines.push(label.to_owned());
            gather(entry, &mut live.notices);
        }
    }
    if let Some(rows) = payload["departureList"].as_array() {
        for row in rows.iter().take(60) {
            let service = &row["servingLine"];
            let Some(line) = text(service, "number") else {
                continue;
            };
            let destination = text(service, "direction").unwrap_or("–");
            if !station.matches(line, destination) {
                continue;
            }
            for key in ["stopInfos", "lineInfos", "tripInfos"] {
                gather(&row[key], &mut live.notices);
            }
            let Some(planned_at) = timestamp(&row["dateTime"], now) else {
                continue;
            };
            let status = text(row, "realtimeTripStatus").unwrap_or("");
            let cancelled = status.split('|').any(|value| {
                matches!(
                    value,
                    "CANCELLED" | "CANCELED" | "TRIP_CANCELLED" | "DELETED"
                )
            }) || service["cancelled"].as_bool() == Some(true)
                || matches!(text(service, "cancelled"), Some("1" | "true"));
            let real = number(service, "realtime") == Some(1)
                || status.split('|').any(|value| value == "MONITORED");
            let predicted_at = if real {
                timestamp(&row["realDateTime"], now)
            } else {
                None
            };
            if predicted_at.unwrap_or(planned_at) <= keep_after {
                continue;
            }
            live.lines.push(line.to_owned());
            let vehicle = match number(service, "motType") {
                Some(4) => Some(Vehicle::Tram),
                Some(5) => Some(Vehicle::Bus),
                Some(0..=2) => Some(Vehicle::Train),
                _ => None,
            };
            live.departures.push(Departure {
                line: line.to_owned(),
                destination: destination.to_owned(),
                platform: text(row, "platform").unwrap_or("–").to_owned(),
                vehicle,
                planned_at,
                predicted_at,
                cancelled,
            });
        }
    }
    live.departures.sort_by(Departure::chronological);
    live.lines = sorted_lines(live.lines);
    Ok(live)
}

/// Services advertised for the stop and directions observed in the departure monitor.
pub fn service_catalog(payload: &Value) -> std::collections::BTreeMap<String, Vec<String>> {
    let advertised = &payload["servingLines"]["lines"];
    let advertised = advertised
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_else(|| std::slice::from_ref(advertised));
    let departures = payload["departureList"].as_array().into_iter().flatten();
    let services = advertised
        .iter()
        .map(|entry| (&entry["mode"]["line"], "destination"))
        .chain(departures.map(|row| (&row["servingLine"], "direction")));
    let mut catalog = std::collections::BTreeMap::<String, Vec<String>>::new();
    for (service, field) in services.take(512) {
        let Some(line) = text(service, "number")
            .map(str::trim)
            .filter(|line| !line.is_empty())
        else {
            continue;
        };
        let directions = catalog.entry(line.to_owned()).or_default();
        if let Some(direction) = text(service, field)
            .map(str::trim)
            .filter(|direction| !direction.is_empty() && *direction != "–")
            && !directions.iter().any(|known| known == direction)
        {
            directions.push(direction.to_owned());
        }
    }
    for directions in catalog.values_mut() {
        directions.sort();
    }
    catalog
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
    use chrono::TimeDelta;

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
    fn replacement_and_unicode() {
        let config = crate::config::Settings::parse(
            br#"{"schema":"ding-departures.stations","version":1,"stations":[{"id":"de:08421:1019","lines":{"2":["Kuhberg"]}}]}"#,
        )
        .unwrap();
        let payload = serde_json::json!({"dm":{"points":{"point":{"ref":{"gid":"de:08421:1019"}}}},
            "departureList":[{"servingLine":{"number":"2","motType":"5","direction":"Kuhberg (als Bus)"},
              "dateTime":{"year":"2026","month":"12","day":"11","hour":"18","minute":"4"},
              "lineInfos":{"lineInfo":{"infoLinkText":"Änderung","infoText":{"content":"<p>Gro&szlig;e Stra&szlig;e.</p>"}}}}]});
        let now = "2026-12-11T16:30:00Z".parse().unwrap();
        let live = parse(&payload, &config.stations[0], now).unwrap();
        assert_eq!(live.departures[0].vehicle, Some(Vehicle::Bus));
        assert_eq!(live.notices[0].body, "Große Straße.");
    }

    #[test]
    fn refuses_wrong_or_missing_stop_identity() {
        let config =
            crate::config::Settings::parse(br#"{"schema":"ding-departures.stations","version":1,"stations":[{"id":"de:08421:1350"}]}"#).unwrap();
        let now = "2026-12-11T16:30:00Z".parse().unwrap();
        assert!(parse(&serde_json::json!({}), &config.stations[0], now).is_err());
        let wrong = serde_json::json!({"dm":{"points":{"point":{"ref":{"gid":"de:08421:1019"}}}}});
        assert!(parse(&wrong, &config.stations[0], now).is_err());
    }

    #[test]
    fn live_departures_are_ordered_by_their_real_time() {
        let config =
            crate::config::Settings::parse(br#"{"schema":"ding-departures.stations","version":1,"stations":[{"id":"de:08421:1350"}]}"#).unwrap();
        let at =
            |minute| serde_json::json!({"year":2026,"month":12,"day":11,"hour":17,"minute":minute});
        // DING lists by timetable; line 2 is 9 minutes late, line 4 early.
        let payload = serde_json::json!({
            "dm":{"points":{"point":{"ref":{"gid":"de:08421:1350"}}}},
            "departureList":[
                {"servingLine":{"number":"2","direction":"Kuhberg","realtime":"1"},"dateTime":at(10),"realDateTime":at(19)},
                {"servingLine":{"number":"3","direction":"Wiblingen","realtime":"1"},"dateTime":at(12),"realDateTime":at(12)},
                {"servingLine":{"number":"5","direction":"Wissenschaftsstadt"},"dateTime":at(15)},
                {"servingLine":{"number":"4","direction":"Böfingen","realtime":"1"},"dateTime":at(16),"realDateTime":at(11)}
            ]
        });
        let live = parse(
            &payload,
            &config.stations[0],
            "2026-12-11T16:00:00Z".parse().unwrap(),
        )
        .unwrap();
        let lines: Vec<_> = live
            .departures
            .iter()
            .map(|row| row.line.as_str())
            .collect();
        assert_eq!(lines, ["4", "3", "5", "2"]);
    }

    #[test]
    fn returns_cancelled_and_monitored_trips_but_drops_past_rows() {
        let config =
            crate::config::Settings::parse(br#"{"schema":"ding-departures.stations","version":1,"stations":[{"id":"de:08421:1350"}]}"#).unwrap();
        let at =
            |minute| serde_json::json!({"year":2026,"month":12,"day":11,"hour":17,"minute":minute});
        let payload = serde_json::json!({
            "dm":{"points":{"point":{"ref":{"gid":"de:08421:1350"}}}},
            "departureList":[
                {"servingLine":{"number":"2","direction":"Kuhberg"},"dateTime":at(20)},
                {"servingLine":{"number":"7","direction":"Einsingen"},"dateTime":at(34),"realtimeTripStatus":"CANCELLED"},
                {"servingLine":{"number":"1","direction":"Böfingen"},"dateTime":at(36),"realDateTime":at(39),"realtimeTripStatus":"MONITORED"}
            ]
        });
        let result = parse(
            &payload,
            &config.stations[0],
            "2026-12-11T16:30:00Z".parse().unwrap(),
        )
        .unwrap();
        assert_eq!(result.lines, ["1", "7"]);
        assert_eq!(result.departures.len(), 2);
        assert!(result.departures[0].cancelled);
        assert_eq!(
            (result.departures[1].effective() - result.departures[1].planned_at).num_minutes(),
            3
        );
    }

    fn station(json: &str) -> crate::config::Station {
        let raw =
            format!(r#"{{"schema":"ding-departures.stations","version":1,"stations":[{json}]}}"#);
        crate::config::Settings::parse(raw.as_bytes())
            .unwrap()
            .stations
            .remove(0)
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
    fn notices_are_collected_deduplicated_and_bounded() {
        let notice = |title: &str, body: &str| serde_json::json!({"infoLinkText": title, "infoText": {"content": body}});
        let tree = serde_json::json!({
            "a": [notice("Umleitung", "kurz"), {"nested": notice("Umleitung", "länger als vorher")}],
            "b": notice("<i></i>", "ohne Titel"),
            "c": {"infoLinkText": "Nur Titel"},
        });
        let mut notices = Vec::new();
        gather(&tree, &mut notices);
        assert_eq!(notices.len(), 2);
        assert_eq!(notices[0].title, "Umleitung");
        assert_eq!(notices[0].body, "länger als vorher", "the longer body wins");
        assert_eq!(
            (notices[1].title.as_str(), notices[1].body.as_str()),
            ("Nur Titel", "")
        );

        let many: Vec<_> = (0..60)
            .map(|n| notice(&format!("Meldung {n}"), "x"))
            .collect();
        let mut notices = Vec::new();
        gather(&serde_json::Value::Array(many), &mut notices);
        assert_eq!(notices.len(), 40);
        let long = notice(&"T".repeat(500), &"B".repeat(5000));
        let mut notices = Vec::new();
        gather(&long, &mut notices);
        assert_eq!(notices[0].title.chars().count(), 240);
        assert_eq!(notices[0].body.chars().count(), 2400);
    }

    #[test]
    fn local_times_handle_daylight_saving_changes() {
        let at = |hour, minute| serde_json::json!({"year": "2026", "month": 10, "day": 25, "hour": hour, "minute": minute});
        // 02:30 happens twice on 25 Oct 2026; the occurrence closer to now wins.
        let first: Time = "2026-10-25T00:30:00Z".parse().unwrap();
        let second: Time = "2026-10-25T01:30:00Z".parse().unwrap();
        assert_eq!(
            timestamp(&at(2, 30), first - TimeDelta::minutes(5)),
            Some(first)
        );
        assert_eq!(
            timestamp(&at(2, 30), second + TimeDelta::minutes(5)),
            Some(second)
        );
        // 02:30 does not exist on 29 Mar 2026.
        let spring =
            serde_json::json!({"year": 2026, "month": 3, "day": 29, "hour": 2, "minute": 30});
        assert_eq!(timestamp(&spring, first), None);
        // Numbers may arrive as strings; missing fields fail.
        assert_eq!(number(&serde_json::json!({"n": "05"}), "n"), Some(5));
        assert_eq!(number(&serde_json::json!({"n": 7}), "n"), Some(7));
        assert_eq!(number(&serde_json::json!({"n": "x"}), "n"), None);
        assert_eq!(timestamp(&serde_json::json!({"year": 2026}), first), None);
    }

    #[test]
    fn filters_vehicles_and_predictions_follow_the_feed() {
        let stop = station(r#"{"id":"de:08421:1350","lines":{"2":[],"RE5":["Stuttgart"]}}"#);
        let at =
            |minute| serde_json::json!({"year":2026,"month":12,"day":11,"hour":18,"minute":minute});
        let payload = serde_json::json!({
            "dm":{"points":{"point":{"ref":{"gid":"de:08421:1350"},"name":"Ulm Ehinger Tor"}}},
            "servingLines":{"lines":[
                {"mode":{"line":{"number":"2","destination":"Kuhberg"}}},
                {"mode":{"line":{"number":"7","destination":"Einsingen"}}}
            ]},
            "departureList":[
                {"servingLine":{"number":"2","direction":"Kuhberg","motType":"4"},"platform":"A",
                 "dateTime":at(10),"realDateTime":at(14)},
                {"servingLine":{"number":"2","direction":"Kuhberg","motType":"4","realtime":"1"},
                 "dateTime":at(20),"realDateTime":at(22)},
                {"servingLine":{"number":"RE5","direction":"Stuttgart Hbf","motType":"0"},"dateTime":at(30)},
                {"servingLine":{"number":"RE5","direction":"Lindau","motType":"0"},"dateTime":at(31)},
                {"servingLine":{"number":"7","direction":"Einsingen","motType":"5"},"dateTime":at(40)}
            ]
        });
        let now: Time = "2026-12-11T17:00:00Z".parse().unwrap();
        let live = parse(&payload, &stop, now).unwrap();
        assert_eq!(live.name.as_deref(), Some("Ulm Ehinger Tor"));
        assert_eq!(live.lines, ["2", "RE5"]);
        let rows: Vec<_> = live
            .departures
            .iter()
            .map(|row| {
                (
                    row.line.as_str(),
                    row.vehicle,
                    row.platform.as_str(),
                    row.predicted_at.is_some(),
                )
            })
            .collect();
        assert_eq!(
            rows,
            [
                // Without the realtime flag the real time is ignored.
                ("2", Some(Vehicle::Tram), "A", false),
                ("2", Some(Vehicle::Tram), "–", true),
                ("RE5", Some(Vehicle::Train), "–", false),
            ]
        );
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
}

#[cfg(any(feature = "collector", feature = "public-web"))]
mod retry;
#[cfg(any(feature = "collector", feature = "public-web"))]
pub use retry::retry_after;

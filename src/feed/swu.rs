// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! SWU's open mobility API (`api.swu.de/mobility`, CC0): live departure
//! times of the services SWU Verkehr runs in Ulm and Neu-Ulm, to the
//! second and including early running. DING stays the source of the
//! departures themselves; SWU only sharpens the predicted times of the rows
//! it also knows.

use crate::model::{Departure, Time};
use chrono::DateTime;
use serde_json::Value;
use std::collections::BTreeMap;

/// The API's base address.
pub const BASE_URL: &str = "https://api.swu.de/mobility/v1";
/// Departures of one stop.
pub const DEPARTURES_PATH: &str = "/stop/passage/Departures";
/// Every stop with its platforms.
pub const STOPS_PATH: &str = "/stop/attributes/BaseData";
/// Rows asked for: enough for the board's next hour at a busy stop.
pub const LIMIT: u16 = 40;
/// Largest answer accepted, in bytes; the full stop list is the large one.
pub const RESPONSE_LIMIT: u64 = 8 * 1024 * 1024;

/// One SWU departure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Passage {
    /// The line, as DING writes it (`"2"`, `"12"`).
    pub line: String,
    /// The platform letter (`"C"`).
    pub platform: String,
    /// Departure in the timetable.
    pub scheduled: Time,
    /// Departure as SWU expects or saw it.
    pub actual: Time,
}

/// The stop's ID in DING's form (`de:08421:1350`) from a platform code
/// (`de:08421:1350:1:C`).
fn stop_of(code: &str) -> Option<String> {
    let mut parts = code.splitn(4, ':');
    let (country, area, stop) = (parts.next()?, parts.next()?, parts.next()?);
    (!stop.is_empty()).then(|| format!("{country}:{area}:{stop}"))
}

/// SWU stop numbers by DING stop ID, from the full stop list.
pub fn stop_index(payload: &Value) -> BTreeMap<String, u32> {
    let data = &payload["StopAttributes"]["StopData"];
    let stops = data
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_else(|| std::slice::from_ref(data));
    let mut index = BTreeMap::new();
    for stop in stops {
        let Some(number) = stop["StopNumber"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
        else {
            continue;
        };
        // Only platform codes in DING's form (`de:08421:1350:1:C`) map a
        // stop; numeric codes are left to the DING-number fallback.
        for point in stop["StopPoints"].as_array().into_iter().flatten() {
            if let Some(id) = point["StopPointCode"]
                .as_str()
                .filter(|code| code.starts_with("de:"))
                .and_then(stop_of)
            {
                index.entry(id).or_insert(number);
            }
        }
    }
    index
}

/// SWU's number for a DING stop: from the stop list when there is one,
/// otherwise the DING number itself for stops in Ulm and Neu-Ulm, which SWU
/// shares. Answers are checked against the stop (see `passages`), so a
/// wrong guess only means no SWU times.
pub fn stop_number(id: &str, index: Option<&BTreeMap<String, u32>>) -> Option<u32> {
    // From the stop list if it has the stop; else the DING number, since a
    // list in another form must not hide every stop.
    if let Some(number) = index.and_then(|index| index.get(id)) {
        return Some(*number);
    }
    let number = id
        .strip_prefix("de:08421:")
        .or_else(|| id.strip_prefix("de:09775:"))?;
    (number.len() <= 5 && number.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| number.parse().ok())
        .flatten()
}

/// The departures in an SWU answer that belong to DING stop `id`; none if
/// the answer is for another stop or not usable.
pub fn passages(payload: &Value, id: &str) -> Vec<Passage> {
    let passage = &payload["StopPassage"];
    if passage["State"].as_str().is_some_and(|state| state != "ok") {
        return Vec::new();
    }
    passage["DepartureData"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| {
            row["StopPointCode"]
                .as_str()
                .and_then(stop_of)
                .is_some_and(|stop| stop == id)
        })
        .filter_map(|row| {
            let time = |key: &str| {
                DateTime::parse_from_rfc3339(row[key].as_str()?)
                    .ok()
                    .map(|time| time.to_utc())
            };
            let line = match &row["RouteName"] {
                Value::String(name) if !name.trim().is_empty() => name.trim().to_owned(),
                _ => row["RouteNumber"].as_u64()?.to_string(),
            };
            Some(Passage {
                line,
                platform: row["PlatformName"].as_str().unwrap_or("").trim().to_owned(),
                scheduled: time("DepartureTimeScheduled")?,
                actual: time("DepartureTimeActual")?,
            })
        })
        .collect()
}

/// Whether SWU's and DING's line names mean the same line (`"2"`, `"N1"`;
/// case and spaces aside).
fn same_line(swu: &str, ding: &str) -> bool {
    let key = |line: &str| line.split_whitespace().collect::<String>().to_uppercase();
    key(swu) == key(ding)
}

/// The platform letter of a DING platform text (`"C"`, `"Steig C"`).
fn platform_key(platform: &str) -> String {
    platform
        .split_whitespace()
        .last()
        .unwrap_or("")
        .to_uppercase()
}

/// Puts SWU's actual times on the DING departures they match: same line and
/// scheduled time. DING and SWU name platforms differently, so the platform
/// only decides between two SWU rows of the same line and minute (both
/// directions at once, say); if it cannot, DING's time stays. Cancelled
/// rows are left alone; SWU does not report cancellations. Returns how many
/// rows took SWU's time.
pub fn merge(departures: &mut [Departure], passages: &[Passage]) -> usize {
    let mut merged = 0;
    for row in departures.iter_mut().filter(|row| !row.cancelled) {
        let candidates: Vec<&Passage> = passages
            .iter()
            .filter(|passage| {
                same_line(&passage.line, &row.line) && passage.scheduled == row.planned_at
            })
            .collect();
        let chosen = match candidates.as_slice() {
            [one] => Some(*one),
            [] => None,
            several => {
                let platform = platform_key(&row.platform);
                let mut same = several
                    .iter()
                    .filter(|passage| platform_key(&passage.platform) == platform);
                match (same.next(), same.next()) {
                    (Some(one), None) => Some(*one),
                    _ => None,
                }
            }
        };
        if let Some(passage) = chosen {
            row.predicted_at = Some(passage.actual);
            merged += 1;
        }
    }
    if merged > 0 {
        departures.sort_by(Departure::chronological);
    }
    merged
}

/// How long after DING's time a departure is kept for SWU: SWU lists
/// vehicles until they actually leave, often after DING dropped them.
pub const GRACE: chrono::TimeDelta = chrono::TimeDelta::minutes(5);

/// Lays SWU's times over departures parsed with `GRACE` (see
/// `feed::parse_from`), then drops those gone by `now`: a late tram that
/// DING already sent on comes back while SWU still sees it at the stop.
/// Returns how many rows took SWU's time.
pub fn sharpen(departures: &mut Vec<Departure>, passages: &[Passage], now: Time) -> usize {
    let merged = merge(departures, passages);
    departures.retain(|row| row.effective() > now);
    merged
}

/// The earliest actual departure after `now` in an SWU answer.
pub fn next_departure(payload: &Value, now: Time) -> Option<Time> {
    payload["StopPassage"]["DepartureData"]
        .as_array()?
        .iter()
        .filter_map(|row| DateTime::parse_from_rfc3339(row["DepartureTimeActual"].as_str()?).ok())
        .map(|time| time.to_utc())
        .filter(|time| *time > now)
        .min()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Trimmed from a real answer for Ehinger Tor.
    const SAMPLE: &str = r#"{"StopPassage":{"ServiceCategory":"Departures","StopNumber":1350,"State":"ok",
        "DepartureData":[
        {"StopPointCode":"de:08421:1350:1:E_Bau","PlatformName":"E","RouteNumber":12,"RouteName":"12","Status":1,
         "DepartureDirectionText":"Unterweiler","DepartureTimeScheduled":"2026-12-14T15:09:00+01:00",
         "DepartureTimeActual":"2026-12-14T15:13:01+01:00","DepartureDeviation":241},
        {"StopPointCode":"de:08421:1350:1:C","PlatformName":"C","RouteNumber":2,"RouteName":"2","Status":1,
         "DepartureDirectionText":"Science Park II","DepartureTimeScheduled":"2026-12-14T15:12:00+01:00",
         "DepartureTimeActual":"2026-12-14T15:11:20+01:00","DepartureDeviation":-40},
        {"StopPointCode":"de:08421:1350:1:D","PlatformName":"D","RouteNumber":4,"RouteName":"4","Status":1,
         "DepartureDirectionText":"Wiblingen","DepartureTimeScheduled":"2026-12-14T15:14:00+01:00",
         "DepartureTimeActual":"2026-12-14T15:14:00+01:00","DepartureDeviation":0},
        {"StopPointCode":"de:08421:9999:1:A","PlatformName":"A","RouteNumber":3,"RouteName":"3",
         "DepartureTimeScheduled":"2026-12-14T15:14:00+01:00","DepartureTimeActual":"2026-12-14T15:15:00+01:00"}
        ]}}"#;

    fn at(time: &str) -> Time {
        DateTime::parse_from_rfc3339(time).unwrap().to_utc()
    }

    fn row(line: &str, platform: &str, planned: &str, predicted: Option<&str>) -> Departure {
        Departure {
            line: line.into(),
            destination: "Ziel".into(),
            platform: platform.into(),
            vehicle: None,
            planned_at: at(planned),
            predicted_at: predicted.map(at),
            cancelled: false,
        }
    }

    #[test]
    fn passages_keep_only_the_stop_and_read_offsets() {
        let payload: Value = serde_json::from_str(SAMPLE).unwrap();
        let rows = passages(&payload, "de:08421:1350");
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].line, "12");
        assert_eq!(rows[0].platform, "E");
        assert_eq!(rows[0].scheduled, at("2026-12-14T14:09:00Z"));
        assert_eq!(rows[0].actual, at("2026-12-14T14:13:01Z"));
        // An answer for another stop gives nothing.
        assert!(passages(&payload, "de:08421:1240").is_empty());
        let failed: Value = serde_json::from_str(r#"{"StopPassage":{"State":"error"}}"#).unwrap();
        assert!(passages(&failed, "de:08421:1350").is_empty());
    }

    #[test]
    fn merge_takes_swu_times_including_early_running() {
        let payload: Value = serde_json::from_str(SAMPLE).unwrap();
        let swu = passages(&payload, "de:08421:1350");
        // DING's platform texts differ from SWU's: they do not stop a match.
        let mut rows = vec![
            row(
                "12",
                "4",
                "2026-12-14T15:09:00+01:00",
                Some("2026-12-14T15:12:00+01:00"),
            ),
            row("2", "Steig C", "2026-12-14T15:12:00+01:00", None),
            row("4", "B", "2026-12-14T15:15:00+01:00", None),
            row("5", "A", "2026-12-14T15:14:00+01:00", None),
        ];
        let mut cancelled = row("4", "D", "2026-12-14T15:14:00+01:00", None);
        cancelled.cancelled = true;
        rows.push(cancelled);
        assert_eq!(merge(&mut rows, &swu), 2);
        let line = |name: &str| {
            rows.iter()
                .find(|row| row.line == name && !row.cancelled)
                .unwrap()
        };
        // Late to the second, and early: 40 seconds ahead of schedule.
        assert_eq!(
            line("12").predicted_at,
            Some(at("2026-12-14T15:13:01+01:00"))
        );
        assert_eq!(
            line("2").predicted_at,
            Some(at("2026-12-14T15:11:20+01:00"))
        );
        // Another minute, another line, a cancellation: unchanged.
        assert_eq!(line("4").predicted_at, None);
        assert_eq!(line("5").predicted_at, None);
        assert!(
            rows.iter()
                .any(|row| row.cancelled && row.predicted_at.is_none())
        );
        // Sorted by the new times: line 2 now leaves before line 12.
        let order: Vec<_> = rows.iter().map(|row| row.line.as_str()).collect();
        assert_eq!(order[..2], ["2", "12"]);
    }

    #[test]
    fn ambiguous_matches_keep_ding_times() {
        let passage = |platform: &str| Passage {
            line: "7".into(),
            platform: platform.into(),
            scheduled: at("2026-12-14T15:11:00+01:00"),
            actual: at("2026-12-14T15:13:00+01:00"),
        };
        let mut rows = vec![row("7", "–", "2026-12-14T15:11:00+01:00", None)];
        assert_eq!(merge(&mut rows, &[passage("B"), passage("E")]), 0);
        // With DING's platform the match is clear again.
        let mut rows = vec![row("7", "E", "2026-12-14T15:11:00+01:00", None)];
        assert_eq!(merge(&mut rows, &[passage("B"), passage("E")]), 1);
        // One SWU row: taken whatever DING calls the platform.
        let mut rows = vec![row("7", "3", "2026-12-14T15:11:00+01:00", None)];
        assert_eq!(merge(&mut rows, &[passage("E")]), 1);
    }

    #[test]
    fn stop_numbers_from_the_index_or_the_ding_id() {
        let payload: Value = serde_json::from_str(
            r#"{"StopAttributes":{"StopData":[
                {"StopNumber":1350,"StopPoints":[{"StopPointCode":"de:08421:1350:1:C"},{"StopPointCode":"de:08421:1350:2:F"}]},
                {"StopNumber":5011,"StopPoints":[{"StopPointCode":"de:09775:11011:1:1"}]}
            ]}}"#,
        )
        .unwrap();
        let index = stop_index(&payload);
        assert_eq!(stop_number("de:08421:1350", Some(&index)), Some(1350));
        assert_eq!(stop_number("de:09775:11011", Some(&index)), Some(5011));
        assert_eq!(stop_number("de:08425:1", Some(&index)), None);
        // Not in the list: the DING number is tried; the answer is checked.
        assert_eq!(stop_number("de:08421:1240", Some(&index)), Some(1240));
        // Numeric platform codes do not map stops.
        let numeric: Value = serde_json::from_str(
            r#"{"StopAttributes":{"StopData":[{"StopNumber":1350,"StopPoints":[{"StopPointCode":135001}]}]}}"#,
        )
        .unwrap();
        assert!(stop_index(&numeric).is_empty());
        // A single stop's answer has one object instead of a list.
        let single: Value = serde_json::from_str(
            r#"{"StopAttributes":{"StopData":{"StopNumber":1350,"StopPoints":[{"StopPointCode":"de:08421:1350:1:C"}]}}}"#,
        )
        .unwrap();
        assert_eq!(stop_index(&single).get("de:08421:1350"), Some(&1350));
        // Without an index: the DING number in Ulm and Neu-Ulm only.
        assert_eq!(stop_number("de:08421:1350", None), Some(1350));
        assert_eq!(stop_number("de:09775:1350", None), Some(1350));
        assert_eq!(stop_number("de:08425:1350", None), None);
        assert_eq!(stop_number("de:08421:13x0", None), None);
    }

    #[test]
    fn the_stop_list_maps_stops_whose_numbers_differ() {
        // From SWU's list: Science Park II and III carry each other's DING
        // numbers; a stop outside Ulm and Neu-Ulm; numeric codes.
        let payload: Value = serde_json::from_str(
            r#"{"StopAttributes":{"StopData":[
                {"StopNumber":1249,"StopName":"Science Park II","StopPoints":[{"StopPointCode":"de:08421:1250:0:11"},{"StopPointCode":"de:08421:1250:0:1"}]},
                {"StopNumber":1250,"StopName":"Science Park III","StopPoints":[{"StopPointCode":"de:08421:1249:0:2"}]},
                {"StopNumber":3676,"StopName":"Hirsch Dellmensingen","StopPoints":[{"StopPointCode":"de:08425:3676:0:1"}]},
                {"StopNumber":1701,"StopPoints":[{"StopPointCode":"de:09775:1701:1:1"},{"StopPointCode":"170192"}]},
                {"StopNumber":1099,"StopPoints":[{"StopPointCode":"de:08421:1099:96"}]}
            ]}}"#,
        )
        .unwrap();
        let index = stop_index(&payload);
        assert_eq!(stop_number("de:08421:1250", Some(&index)), Some(1249));
        assert_eq!(stop_number("de:08421:1249", Some(&index)), Some(1250));
        assert_eq!(stop_number("de:08425:3676", Some(&index)), Some(3676));
        assert_eq!(stop_number("de:09775:1701", Some(&index)), Some(1701));
        assert_eq!(stop_number("de:08421:1099", Some(&index)), Some(1099));
        assert_eq!(index.len(), 5);
    }

    #[test]
    fn next_departure_ignores_the_past() {
        let payload: Value = serde_json::from_str(SAMPLE).unwrap();
        assert_eq!(
            next_departure(&payload, at("2026-12-14T15:13:30+01:00")),
            Some(at("2026-12-14T15:14:00+01:00"))
        );
    }
}

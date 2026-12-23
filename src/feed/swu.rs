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
/// SWU's vehicle list, with `ContentScope=extended`.
pub const VEHICLES_PATH: &str = "/vehicle/attributes/BaseData";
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
    /// Where the vehicle goes, as SWU writes it (`"Science Park II"`).
    pub direction: String,
    /// Departure in the timetable.
    pub scheduled: Time,
    /// Departure as SWU expects or saw it.
    pub actual: Time,
    /// SWU's number of the vehicle on the trip.
    pub vehicle: Option<u32>,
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

pub use crate::model::Drive;

/// The drive of a vehicle. SWU's list has no field for it, so this reads
/// the vehicle category (1: tram) and the model name (`eCitaro`, `Hybrid`);
/// a vehicle with a model that does not read electric or hybrid has a
/// combustion engine, one without a model is left out.
pub fn drive(category: Option<u64>, model: &str) -> Option<Drive> {
    let lower = model.to_lowercase();
    if lower.contains("hybrid") {
        return Some(Drive::Hybrid);
    }
    let electric_name = lower.contains("electric")
        || lower.contains("elektro")
        || lower.contains("ecitaro")
        || (model.starts_with('e') && model.chars().nth(1).is_some_and(char::is_uppercase));
    if category == Some(1) || electric_name {
        Some(Drive::Electric)
    } else if model.is_empty() {
        None
    } else {
        Some(Drive::Combustion)
    }
}

/// The vehicles of SWU's vehicle list, by number.
pub fn fleet(payload: &Value) -> BTreeMap<u32, Drive> {
    let data = &payload["VehicleAttributes"]["VehicleData"];
    let vehicles = data
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_else(|| std::slice::from_ref(data));
    vehicles
        .iter()
        .filter_map(|vehicle| {
            let number = u32::try_from(vehicle["VehicleNumber"].as_u64()?).ok()?;
            let model = vehicle["ModelData"]["Model"].as_str().unwrap_or("").trim();
            Some((number, drive(vehicle["VehicleCategory"].as_u64(), model)?))
        })
        .collect()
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
        // Platform codes in DING's form must name this stop; other codes
        // (some stops have numeric ones) belong to the stop asked for.
        .filter(|row| match row["StopPointCode"].as_str() {
            Some(code) if code.starts_with("de:") => stop_of(code).is_some_and(|stop| stop == id),
            _ => true,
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
                direction: row["DepartureDirectionText"]
                    .as_str()
                    .unwrap_or("")
                    .trim()
                    .to_owned(),
                scheduled: time("DepartureTimeScheduled")?,
                actual: time("DepartureTimeActual")?,
                vehicle: row["VehicleNumber"]
                    .as_u64()
                    .and_then(|number| u32::try_from(number).ok()),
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

/// Whether SWU's and DING's directions share a name (`"Science Park II"`
/// and `"Ulm Science Park II"`): a word of four letters or more in both.
fn same_direction(swu: &str, ding: &str) -> bool {
    let words = |text: &str| -> Vec<String> {
        text.split(|c: char| !c.is_alphanumeric())
            .filter(|word| word.chars().count() >= 4)
            .map(str::to_lowercase)
            .collect()
    };
    let ding = words(ding);
    words(swu).iter().any(|word| ding.contains(word))
}

/// The one passage `keep` leaves, if exactly one.
fn only<'a>(passages: &[&'a Passage], keep: impl Fn(&Passage) -> bool) -> Option<&'a Passage> {
    let mut kept = passages.iter().filter(|passage| keep(passage));
    match (kept.next(), kept.next()) {
        (Some(one), None) => Some(*one),
        _ => None,
    }
}

/// Puts SWU's actual times on the DING departures they match: same line and
/// scheduled minute (SWU sometimes adds seconds, DING never does). DING and
/// SWU name platforms and directions differently, so they only decide
/// between several SWU rows of the same line and minute (both directions at
/// once, say): the platform first, then the direction; if neither does,
/// DING's time stays. Cancelled rows are left alone; SWU does not report
/// cancellations. A passage serves one departure only, and one whose actual
/// time is [`MAX_DEVIATION`] or more from its schedule is not believed.
/// Returns how many rows took SWU's time.
pub fn merge(departures: &mut [Departure], passages: &[Passage]) -> usize {
    let mut merged = 0;
    let mut taken = vec![false; passages.len()];
    for row in departures.iter_mut().filter(|row| !row.cancelled) {
        let candidates: Vec<&Passage> = passages
            .iter()
            .enumerate()
            .filter(|(index, passage)| {
                !taken[*index]
                    && same_line(&passage.line, &row.line)
                    && (passage.scheduled - row.planned_at).num_seconds().abs() < 60
                    && (passage.actual - passage.scheduled).abs() < MAX_DEVIATION
            })
            .map(|(_, passage)| passage)
            .collect();
        let chosen = match candidates.as_slice() {
            [one] => Some(*one),
            [] => None,
            several => {
                let platform = platform_key(&row.platform);
                only(several, |passage| {
                    platform_key(&passage.platform) == platform
                })
                .or_else(|| {
                    only(several, |passage| {
                        same_direction(&passage.direction, &row.destination)
                    })
                })
            }
        };
        if let Some(passage) = chosen {
            if let Some(index) = passages
                .iter()
                .position(|other| std::ptr::eq(other, passage))
            {
                taken[index] = true;
            }
            row.predicted_at = Some(passage.actual);
            row.fleet = passage.vehicle;
            merged += 1;
        }
    }
    if merged > 0 {
        departures.sort_by(Departure::chronological);
    }
    merged
}

/// SWU times further from the timetable than this are not believed.
pub const MAX_DEVIATION: chrono::TimeDelta = chrono::TimeDelta::hours(3);

/// How long after DING's time a departure is kept for SWU: SWU lists
/// vehicles until they actually leave, often after DING dropped them.
pub const GRACE: chrono::TimeDelta = chrono::TimeDelta::minutes(10);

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
            fleet: None,
            drive: None,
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

    /// Ehinger Tor on 16 December 2026 at 08:28:33: SWU's answer and DING's
    /// departures for the same minute.
    #[test]
    fn wednesday_morning_at_ehinger_tor() {
        let entry = |code: &str,
                     platform: &str,
                     line: &str,
                     direction: &str,
                     scheduled: &str,
                     actual: &str| {
            serde_json::json!({
                "StopPointCode": code, "PlatformName": platform, "RouteNumber": line.parse::<u32>().unwrap(),
                "RouteName": line, "Status": 1, "DepartureDirectionText": direction,
                "DepartureTimeScheduled": format!("2026-12-16T{scheduled}+01:00"),
                "DepartureTimeActual": format!("2026-12-16T{actual}+01:00"),
            })
        };
        let payload = serde_json::json!({"StopPassage": {"StopNumber": 1350, "State": "ok", "DepartureData": [
            entry("de:08421:1350:1:B", "B", "11", "Schulungsfahrt", "08:24:18", "08:27:59"),
            entry("de:08421:1350:1:C", "C", "2", "Science Park II", "08:27:00", "08:28:01"),
            entry("de:08421:1350:1:E_Bau", "E", "7", "Kasernstraße", "08:31:00", "08:31:00"),
            entry("de:08421:1350:1:C", "C", "2", "Science Park II", "08:32:00", "08:32:12"),
            entry("de:08421:1350:1:B", "B", "7", "Jungingen", "08:31:00", "08:32:40"),
            entry("de:08421:1350:1:E_Bau", "E", "11", "Ringverkehr", "08:33:00", "08:33:00"),
            entry("de:08421:1350:1:B", "B", "12", "ZOB", "08:33:00", "08:33:09"),
            entry("de:08421:1350:1:D", "D", "2", "Kuhberg", "08:30:00", "08:33:37"),
            entry("de:08421:1350:1:D", "D", "4", "Wiblingen", "08:34:00", "08:34:00"),
            entry("de:08421:1350:1:C", "C", "1", "Böfingen", "08:35:00", "08:35:16"),
        ]}});
        let passages = passages(&payload, "de:08421:1350");
        assert_eq!(passages.len(), 10);
        let local = |time: &str| at(&format!("2026-12-16T{time}+01:00"));
        // DING's departures (with DING's own minute-precise live times).
        let ding = [
            (
                "37",
                "Bermaringen Bockgasse",
                "Bstg. E",
                "08:25:00",
                "08:30:00",
            ),
            ("2", "Kuhberg", "Bstg. D", "08:30:00", "08:33:00"),
            ("7", "Kasernstraße", "Bstg. E", "08:31:00", "08:31:00"),
            ("7", "Jungingen", "Bstg. B", "08:31:00", "08:32:00"),
            ("2", "Science Park II", "Bstg. C", "08:32:00", "08:32:00"),
            ("12", "ZOB", "Bstg. B", "08:33:00", "08:33:00"),
            ("11", "Eggingen", "Bstg. E", "08:33:00", "08:33:00"),
            ("4", "Wiblingen", "Bstg. D", "08:34:00", "08:34:00"),
            ("1", "Böfingen", "Bstg. C", "08:35:00", "08:35:00"),
            ("2", "Kuhberg", "Bstg. D", "08:35:00", "08:35:00"),
        ];
        let mut rows: Vec<Departure> = ding
            .iter()
            .map(
                |(line, destination, platform, planned, predicted)| Departure {
                    destination: (*destination).into(),
                    ..row(
                        line,
                        platform,
                        &format!("2026-12-16T{planned}+01:00"),
                        Some(&format!("2026-12-16T{predicted}+01:00")),
                    )
                },
            )
            .collect();
        let merged = sharpen(&mut rows, &passages, local("08:28:33"));
        assert_eq!(merged, 8);
        let shown: Vec<(&str, &str, Time)> = rows
            .iter()
            .map(|row| (row.line.as_str(), row.destination.as_str(), row.effective()))
            .collect();
        assert_eq!(
            shown,
            [
                ("37", "Bermaringen Bockgasse", local("08:30:00")),
                ("7", "Kasernstraße", local("08:31:00")),
                ("2", "Science Park II", local("08:32:12")),
                ("7", "Jungingen", local("08:32:40")),
                ("11", "Eggingen", local("08:33:00")),
                ("12", "ZOB", local("08:33:09")),
                ("2", "Kuhberg", local("08:33:37")),
                ("4", "Wiblingen", local("08:34:00")),
                ("2", "Kuhberg", local("08:35:00")),
                ("1", "Böfingen", local("08:35:16")),
            ]
        );
        // Delays as the board shows them: 3:37 late is 4 minutes, 1:40 is 2.
        let delay = |line: &str, destination: &str| {
            rows.iter()
                .find(|row| row.line == line && row.destination == destination)
                .and_then(Departure::delay_minutes)
        };
        assert_eq!(delay("2", "Kuhberg"), Some(4));
        assert_eq!(delay("7", "Jungingen"), Some(2));
        assert_eq!(delay("7", "Kasernstraße"), Some(0));
    }

    #[test]
    fn swu_seconds_numeric_codes_and_directions_still_match() {
        // Scheduled with seconds, on a platform with a numeric code.
        let payload = serde_json::json!({"StopPassage": {"State": "ok", "DepartureData": [
            {"StopPointCode": "170192", "PlatformName": "1", "RouteNumber": 5, "RouteName": "5",
             "DepartureDirectionText": "Wiblingen", "DepartureTimeScheduled": "2026-12-16T08:24:18+01:00",
             "DepartureTimeActual": "2026-12-16T08:26:00+01:00"},
            {"StopPointCode": "de:08421:9999:1:A", "PlatformName": "A", "RouteNumber": 5, "RouteName": "5",
             "DepartureDirectionText": "Wiblingen", "DepartureTimeScheduled": "2026-12-16T08:24:00+01:00",
             "DepartureTimeActual": "2026-12-16T08:29:00+01:00"}
        ]}});
        let found = passages(&payload, "de:08421:1350");
        assert_eq!(found.len(), 1);
        let mut rows = vec![row("5", "Bstg. 1", "2026-12-16T08:24:00+01:00", None)];
        assert_eq!(merge(&mut rows, &found), 1);
        assert_eq!(rows[0].predicted_at, Some(at("2026-12-16T08:26:00+01:00")));
        // Two rows of a line and minute, platforms unknown to DING: the
        // direction decides.
        let passage = |direction: &str, actual: &str| Passage {
            line: "7".into(),
            platform: "?".into(),
            direction: direction.into(),
            scheduled: at("2026-12-16T08:31:00+01:00"),
            actual: at(actual),
            vehicle: None,
        };
        let both = [
            passage("Kasernstraße", "2026-12-16T08:31:30+01:00"),
            passage("Jungingen", "2026-12-16T08:32:40+01:00"),
        ];
        let mut rows = vec![Departure {
            destination: "Ulm Jungingen".into(),
            ..row("7", "", "2026-12-16T08:31:00+01:00", None)
        }];
        assert_eq!(merge(&mut rows, &both), 1);
        assert_eq!(rows[0].predicted_at, Some(at("2026-12-16T08:32:40+01:00")));
    }

    #[test]
    fn ambiguous_matches_keep_ding_times() {
        let passage = |platform: &str| Passage {
            line: "7".into(),
            platform: platform.into(),
            direction: String::new(),
            scheduled: at("2026-12-14T15:11:00+01:00"),
            actual: at("2026-12-14T15:13:00+01:00"),
            vehicle: None,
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

    #[test]
    fn a_passage_serves_one_departure_and_absurd_times_are_ignored() {
        let passage = |actual: &str| Passage {
            line: "2".into(),
            platform: "C".into(),
            direction: "Ziel".into(),
            scheduled: at("2026-12-14T15:12:00+01:00"),
            actual: at(actual),
            vehicle: None,
        };
        // Two DING rows, one SWU row: the first row takes it, the other keeps DING's.
        let mut rows = [
            row("2", "C", "2026-12-14T15:12:00+01:00", None),
            row("2", "D", "2026-12-14T15:12:00+01:00", None),
        ];
        let one = [passage("2026-12-14T15:14:00+01:00")];
        assert_eq!(merge(&mut rows, &one), 1);
        assert_eq!(
            rows.iter().filter(|row| row.predicted_at.is_some()).count(),
            1
        );
        // A time a day off is no time.
        let mut rows = [row("2", "C", "2026-12-14T15:12:00+01:00", None)];
        assert_eq!(merge(&mut rows, &[passage("2026-12-15T15:14:00+01:00")]), 0);
        assert_eq!(rows[0].predicted_at, None);
    }

    #[test]
    fn vehicles_are_matched_to_their_trips_and_classified_by_drive() {
        let payload: Value = serde_json::from_str(SAMPLE).unwrap();
        let mut payload = payload;
        payload["StopPassage"]["DepartureData"][1]["VehicleNumber"] = 53.into();
        let passages = passages(&payload, "de:08421:1350");
        let mut rows = [row("2", "C", "2026-12-14T15:12:00+01:00", None)];
        assert_eq!(merge(&mut rows, &passages), 1);
        assert_eq!(rows[0].fleet, Some(53));

        let list = serde_json::json!({"VehicleAttributes": {"VehicleData": [
            {"VehicleNumber": 41, "VehicleCategory": 1, "ModelData": {"Model": "Combino NGT 6 UL"}},
            {"VehicleNumber": 101, "VehicleCategory": 5, "ModelData": {"Model": "O530G Hybrid"}},
            {"VehicleNumber": 301, "VehicleCategory": 5, "ModelData": {"Model": "eCitaro"}},
            {"VehicleNumber": 909, "VehicleCategory": 5, "ModelData": {"Model": "Daily 70C"}},
            {"VehicleNumber": 312, "VehicleCategory": null, "ModelData": {"Model": null}}
        ]}});
        let fleet = fleet(&list);
        assert_eq!(fleet.get(&41), Some(&Drive::Electric));
        assert_eq!(fleet.get(&101), Some(&Drive::Hybrid));
        assert_eq!(fleet.get(&301), Some(&Drive::Electric));
        assert_eq!(fleet.get(&909), Some(&Drive::Combustion));
        assert_eq!(fleet.get(&312), None);
    }
}

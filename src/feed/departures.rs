// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! The departure monitor and serving lines in EFA's documented `rapidJSON`
//! format (`outputFormat=rapidJSON`): typed, with UTC times and a status
//! list per departure.
//!
//! Every field is optional: a missing or unexpected field costs the one
//! departure that needs it, never the whole answer. Departures that fail the
//! plausibility checks below are rejected and counted in [`Quality`].

use super::{Live, Quality, push_notice};
use crate::{
    config::Station,
    model::{Departure, Time, Vehicle, sorted_lines},
};
use anyhow::{Result, ensure};
use chrono::TimeDelta;
use serde::{Deserialize, Deserializer};
use std::collections::BTreeMap;

/// Departures further ahead than this are not believed.
const MAX_AHEAD: TimeDelta = TimeDelta::days(3);
/// A prediction further from the timetable than this is not believed.
const MAX_DEVIATION: TimeDelta = TimeDelta::hours(3);
/// Longest line label and destination kept.
const MAX_LINE: usize = 16;
const MAX_DESTINATION: usize = 80;
/// An answer with at least this many departures that all fail the checks is
/// refused as a whole.
const SUSPICIOUS_FROM: usize = 3;

#[derive(Deserialize)]
struct Answer {
    #[serde(default)]
    locations: Vec<Location>,
    #[serde(default, rename = "stopEvents")]
    stop_events: Vec<Event>,
}

#[derive(Deserialize)]
struct Location {
    id: Option<String>,
    #[serde(rename = "disassembledName")]
    short_name: Option<String>,
    name: Option<String>,
}

#[derive(Deserialize)]
struct Event {
    #[serde(default, rename = "realtimeStatus")]
    status: Vec<String>,
    #[serde(rename = "isRealtimeControlled")]
    realtime_controlled: Option<bool>,
    location: Option<Place>,
    #[serde(rename = "departureTimePlanned")]
    planned: Option<Time>,
    #[serde(rename = "departureTimeEstimated")]
    estimated: Option<Time>,
    transportation: Option<Transportation>,
    #[serde(default)]
    infos: Vec<Info>,
}

#[derive(Deserialize)]
struct Place {
    properties: Option<PlaceProperties>,
}

#[derive(Deserialize)]
struct PlaceProperties {
    platform: Option<String>,
    #[serde(rename = "platformName")]
    platform_name: Option<String>,
}

#[derive(Deserialize)]
struct Transportation {
    number: Option<String>,
    #[serde(rename = "disassembledName")]
    short_name: Option<String>,
    destination: Option<Named>,
    product: Option<Product>,
}

#[derive(Deserialize)]
struct Named {
    name: Option<String>,
}

#[derive(Deserialize)]
struct Product {
    #[serde(default, deserialize_with = "lenient_number")]
    class: Option<u64>,
}

#[derive(Deserialize)]
struct Info {
    #[serde(default, rename = "infoLinks")]
    links: Vec<InfoLink>,
}

#[derive(Deserialize)]
struct InfoLink {
    #[serde(rename = "urlText")]
    url_text: Option<String>,
    title: Option<String>,
    content: Option<String>,
    #[serde(rename = "htmlText")]
    html_text: Option<String>,
}

/// A number given as a JSON number or as text.
fn lenient_number<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<u64>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Value {
        Number(u64),
        Text(String),
        Other(serde::de::IgnoredAny),
    }
    Ok(match Value::deserialize(deserializer)? {
        Value::Number(number) => Some(number),
        Value::Text(text) => text.trim().parse().ok(),
        Value::Other(_) => None,
    })
}

fn answer(payload: &serde_json::Value) -> Result<Answer> {
    Ok(Answer::deserialize(payload)?)
}

fn text(value: &Option<String>) -> Option<&str> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

impl Event {
    fn line(&self) -> Option<&str> {
        let transportation = self.transportation.as_ref()?;
        text(&transportation.number).or_else(|| text(&transportation.short_name))
    }

    fn destination(&self) -> &str {
        self.transportation
            .as_ref()
            .and_then(|transportation| transportation.destination.as_ref())
            .and_then(|destination| text(&destination.name))
            .unwrap_or("–")
    }

    fn has(&self, wanted: &[&str]) -> bool {
        self.status
            .iter()
            .any(|status| wanted.contains(&status.as_str()))
    }

    fn cancelled(&self) -> bool {
        self.has(&["TRIP_CANCELLED", "CANCELLED", "CANCELED", "DELETED"])
    }

    /// The live prediction, if DING has one for this departure.
    fn predicted(&self) -> Option<Time> {
        let real = self.has(&["MONITORED"]) || self.realtime_controlled == Some(true);
        let unusable = self.has(&["PROGNOSIS_IMPOSSIBLE", "OUTSIDE_REALTIME_WINDOW"]);
        self.estimated.filter(|_| real && !unusable)
    }

    fn platform(&self) -> &str {
        self.location
            .as_ref()
            .and_then(|place| place.properties.as_ref())
            .and_then(|properties| {
                text(&properties.platform).or_else(|| text(&properties.platform_name))
            })
            .unwrap_or("–")
    }

    fn vehicle(&self) -> Option<Vehicle> {
        match self.transportation.as_ref()?.product.as_ref()?.class? {
            0..=2 => Some(Vehicle::Train),
            3 | 4 => Some(Vehicle::Tram),
            5..=7 | 10 => Some(Vehicle::Bus),
            _ => None,
        }
    }
}

/// See [`super::parse_from`].
pub fn parse_from(
    payload: &serde_json::Value,
    station: &Station,
    now: Time,
    keep_after: Time,
) -> Result<Live> {
    let answer = answer(payload)?;
    let stop = answer
        .locations
        .iter()
        .find(|location| text(&location.id) == Some(station.id.as_str()));
    ensure!(stop.is_some(), "DING returned a different or unknown stop");
    let mut live = Live {
        name: stop
            .and_then(|stop| text(&stop.short_name).or_else(|| text(&stop.name)))
            .map(str::to_owned),
        lines: Vec::new(),
        departures: Vec::new(),
        notices: Vec::new(),
        quality: Quality::default(),
    };
    for event in answer.stop_events.iter().take(60) {
        live.quality.events += 1;
        let Some(line) = event.line().filter(|line| line.chars().count() <= MAX_LINE) else {
            live.quality.rejected += 1;
            continue;
        };
        let destination: String = event.destination().chars().take(MAX_DESTINATION).collect();
        if !station.matches(line, &destination) {
            live.quality.filtered += 1;
            continue;
        }
        for link in event.infos.iter().flat_map(|info| &info.links) {
            push_notice(
                &mut live.notices,
                text(&link.url_text).or_else(|| text(&link.title)),
                text(&link.content).or_else(|| text(&link.html_text)),
            );
        }
        let planned_at = match event.planned {
            Some(at) if at <= now + MAX_AHEAD => at,
            _ => {
                live.quality.rejected += 1;
                continue;
            }
        };
        let mut predicted_at = event.predicted();
        if predicted_at.is_some_and(|at| (at - planned_at).abs() > MAX_DEVIATION) {
            predicted_at = None;
            live.quality.ignored_predictions += 1;
        }
        let departure = Departure {
            line: line.to_owned(),
            destination,
            platform: event.platform().to_owned(),
            vehicle: event.vehicle(),
            planned_at,
            predicted_at,
            cancelled: event.cancelled(),
            fleet: None,
            drive: None,
        };
        if live.departures.iter().any(|known| {
            (
                &known.line,
                &known.destination,
                &known.platform,
                known.planned_at,
            ) == (
                &departure.line,
                &departure.destination,
                &departure.platform,
                departure.planned_at,
            )
        }) {
            live.quality.duplicates += 1;
            continue;
        }
        if departure.effective() <= keep_after {
            continue;
        }
        live.lines.push(departure.line.clone());
        live.departures.push(departure);
    }
    ensure!(
        live.quality.events < SUSPICIOUS_FROM || live.quality.rejected < live.quality.events,
        "DING's answer failed its plausibility checks ({} of {} departures)",
        live.quality.rejected,
        live.quality.events
    );
    live.departures.sort_by(Departure::chronological);
    live.lines = sorted_lines(live.lines);
    Ok(live)
}

/// The lines of a serving lines answer (`XML_SERVINGLINES_REQUEST`) with
/// their destinations. The answer's exact shape is not documented, so any
/// object with a line `number` and a `destination` name counts, wherever it
/// sits; an answer without any gives an empty list, never an error.
pub fn serving_lines(payload: &serde_json::Value) -> BTreeMap<String, Vec<String>> {
    fn walk(
        node: &serde_json::Value,
        found: &mut BTreeMap<String, Vec<String>>,
        budget: &mut usize,
    ) {
        if *budget == 0 {
            return;
        }
        *budget -= 1;
        match node {
            serde_json::Value::Object(object) => {
                let number = object
                    .get("number")
                    .or_else(|| object.get("disassembledName"))
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|number| !number.is_empty() && number.chars().count() <= MAX_LINE);
                let destination = object
                    .get("destination")
                    .and_then(|destination| destination.get("name"))
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|name| !name.is_empty());
                if let (Some(number), Some(destination)) = (number, destination) {
                    let directions = found.entry(number.to_owned()).or_default();
                    if !directions.iter().any(|known| known == destination) {
                        directions.push(destination.to_owned());
                    }
                }
                for value in object.values() {
                    walk(value, found, budget);
                }
            }
            serde_json::Value::Array(values) => {
                for value in values {
                    walk(value, found, budget);
                }
            }
            _ => {}
        }
    }
    let mut found = BTreeMap::new();
    walk(payload, &mut found, &mut 20_000);
    for directions in found.values_mut() {
        directions.sort();
    }
    found
}

/// See [`super::next_departure`].
pub fn next_departure(payload: &serde_json::Value, now: Time) -> Option<Time> {
    answer(payload)
        .ok()?
        .stop_events
        .iter()
        .filter(|event| !event.cancelled())
        .filter_map(|event| event.predicted().or(event.planned))
        .filter(|at| *at > now)
        .min()
}

/// See [`super::service_catalog`]. A departure monitor answer lists no
/// services beyond its departures, so only lines with a departure in the
/// answer appear; [`serving_lines`] knows the rest.
pub fn service_catalog(payload: &serde_json::Value) -> BTreeMap<String, Vec<String>> {
    let mut catalog = BTreeMap::<String, Vec<String>>::new();
    let Ok(answer) = answer(payload) else {
        return catalog;
    };
    for event in answer.stop_events.iter().take(512) {
        let Some(line) = event.line() else { continue };
        let directions = catalog.entry(line.to_owned()).or_default();
        let direction = event.destination();
        if direction != "–" && !directions.iter().any(|known| known == direction) {
            directions.push(direction.to_owned());
        }
    }
    for directions in catalog.values_mut() {
        directions.sort();
    }
    catalog
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};

    /// A real answer for Ulm Ehinger Tor, shortened to four departures; the
    /// last is a cancelled copy of the third.
    fn sample() -> serde_json::Value {
        serde_json::from_str(include_str!("../../tests/data/rapid_departures.json")).unwrap()
    }

    fn station(filter: &str) -> Station {
        let raw = format!(
            r#"{{"schema":"ding-departures.stations","version":2,"stations":[{{"id":"de:08421:1350"{filter}}}]}}"#
        );
        crate::config::Settings::parse(raw.as_bytes())
            .unwrap()
            .stations
            .remove(0)
    }

    fn at(hour: u32, minute: u32) -> Time {
        Utc.with_ymd_and_hms(2026, 12, 23, hour, minute, 0).unwrap()
    }

    #[test]
    fn departures_are_read_from_a_real_answer() {
        let now = at(0, 0);
        let live = parse_from(&sample(), &station(""), now, now).unwrap();
        assert_eq!(live.name.as_deref(), Some("Ehinger Tor"));
        assert_eq!(live.lines, ["1", "2"]);
        assert_eq!(live.departures.len(), 4);
        let first = &live.departures[0];
        assert_eq!(first.line, "1");
        assert_eq!(first.destination, "Theodor-Heuss-Platz");
        assert_eq!(first.platform, "D");
        assert_eq!(first.vehicle, Some(Vehicle::Tram));
        assert_eq!(first.planned_at, at(0, 10));
        assert_eq!(first.predicted_at, Some(at(0, 10)), "monitored");
        assert!(!first.cancelled);
        let second = &live.departures[1];
        assert_eq!(second.platform, "C");
        assert_eq!(second.predicted_at, None, "no prediction yet");
        assert!(live.departures[3].cancelled);
    }

    #[test]
    fn notices_are_shared_between_departures_and_become_plain_text() {
        let live = parse_from(&sample(), &station(""), at(0, 0), at(0, 0)).unwrap();
        assert_eq!(live.notices.len(), 1, "the same notice on every departure");
        assert_eq!(
            live.notices[0].title,
            "Ehinger Tor: Einschränkungen ab 01.08.2026"
        );
        assert!(live.notices[0].body.starts_with("An der Haltestelle Ulm"));
        assert!(!live.notices[0].body.contains('<'));
    }

    #[test]
    fn past_departures_are_dropped_and_filters_apply() {
        let live = parse_from(&sample(), &station(""), at(3, 20), at(3, 20)).unwrap();
        assert_eq!(live.departures.len(), 2, "only the two after 03:20");
        let only_two = station(r#","lines":{"2":["Botanischer Garten"]}"#);
        let live = parse_from(&sample(), &only_two, at(0, 0), at(0, 0)).unwrap();
        assert_eq!(live.lines, ["2"]);
    }

    #[test]
    fn another_stop_is_refused() {
        let other = station("").id.replace("1350", "1019");
        let mut payload = sample();
        payload["locations"][0]["id"] = other.into();
        assert!(parse_from(&payload, &station(""), at(0, 0), at(0, 0)).is_err());
        assert!(
            parse_from(
                &serde_json::json!({"stopEvents": []}),
                &station(""),
                at(0, 0),
                at(0, 0)
            )
            .is_err()
        );
    }

    #[test]
    fn the_next_departure_skips_cancelled_trips_and_the_past() {
        let payload = sample();
        assert_eq!(next_departure(&payload, at(0, 0)), Some(at(0, 10)));
        assert_eq!(next_departure(&payload, at(0, 10)), Some(at(3, 13)));
        assert_eq!(
            next_departure(&payload, at(3, 30)),
            None,
            "only the cancelled one is left"
        );
        assert_eq!(next_departure(&serde_json::json!({}), at(0, 0)), None);
    }

    #[test]
    fn the_catalog_lists_lines_with_their_directions() {
        let catalog = service_catalog(&sample());
        assert_eq!(catalog["1"], ["Böfingen", "Theodor-Heuss-Platz"]);
        assert_eq!(catalog["2"], ["Botanischer Garten"]);
    }

    #[test]
    fn odd_fields_cost_only_their_departure() {
        let mut payload = sample();
        payload["stopEvents"][0]["transportation"]["product"]["class"] = "4".into();
        payload["stopEvents"][1]["departureTimePlanned"] = "garbage".into();
        // A malformed time fails the answer as a whole: it is reported, not guessed.
        assert!(parse_from(&payload, &station(""), at(0, 0), at(0, 0)).is_err());
        payload["stopEvents"][1]["departureTimePlanned"] = serde_json::Value::Null;
        let live = parse_from(&payload, &station(""), at(0, 0), at(0, 0)).unwrap();
        assert_eq!(
            live.departures.len(),
            3,
            "the departure without a time is skipped"
        );
        assert_eq!(
            live.departures[0].vehicle,
            Some(Vehicle::Tram),
            "class as text"
        );
    }

    #[test]
    fn implausible_rows_are_counted_and_dropped() {
        let mut payload = sample();
        let event = payload["stopEvents"][0].clone();
        let mut far = event.clone();
        far["departureTimePlanned"] = "2031-01-01T00:00:00Z".into();
        let mut twin = event.clone();
        twin["isRealtimeControlled"] = false.into();
        let mut off = event.clone();
        off["departureTimeEstimated"] = "2026-12-01T00:00:00Z".into();
        let mut long = event;
        long["transportation"]["number"] = "X".repeat(40).into();
        payload["stopEvents"] = serde_json::json!([far, twin.clone(), twin, off, long]);
        let live = parse_from(&payload, &station(""), at(0, 0), at(0, 0)).unwrap();
        assert_eq!(live.quality.events, 5);
        assert_eq!(live.quality.rejected, 2, "{:?}", live.quality);
        assert_eq!(live.quality.duplicates, 2, "{:?}", live.quality);
        assert_eq!(live.quality.ignored_predictions, 1);
        assert_eq!(live.departures.len(), 1);
    }

    #[test]
    fn an_answer_of_only_implausible_rows_is_a_failure() {
        let mut payload = sample();
        let mut event = payload["stopEvents"][0].clone();
        event["departureTimePlanned"] = "2031-01-01T00:00:00Z".into();
        payload["stopEvents"] = serde_json::json!([event.clone(), event.clone(), event]);
        assert!(parse_from(&payload, &station(""), at(0, 0), at(0, 0)).is_err());
    }

    #[test]
    fn serving_lines_are_found_wherever_the_answer_keeps_them() {
        let payload = serde_json::json!({"lines": [
            {"number": "2", "destination": {"name": "Kuhberg"}},
            {"number": "2", "destination": {"name": "Science Park II"}},
            {"nested": {"number": "RE5", "destination": {"name": "Stuttgart"}}},
            {"number": "", "destination": {"name": "ignored"}}
        ]});
        let found = serving_lines(&payload);
        assert_eq!(found["2"], ["Kuhberg", "Science Park II"]);
        assert_eq!(found["RE5"], ["Stuttgart"]);
        assert_eq!(found.len(), 2);
        assert!(serving_lines(&serde_json::json!({"unknown": 1})).is_empty());
    }
}

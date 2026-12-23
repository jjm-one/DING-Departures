// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! The departure monitor in EFA's documented `rapidJSON` format
//! (`outputFormat=rapidJSON`): typed, with UTC times and a status list per
//! departure. The older `JSON` format mirrors EFA's XML and is read in the
//! parent module.
//!
//! Every field is optional: a missing or unexpected field costs the one
//! departure that needs it, never the whole answer.

use super::{Live, push_notice};
use crate::{
    config::Station,
    model::{Departure, Time, Vehicle, sorted_lines},
};
use anyhow::{Result, ensure};
use serde::{Deserialize, Deserializer};
use std::collections::BTreeMap;

/// Whether `payload` is a `rapidJSON` departure monitor answer.
pub fn is_rapid(payload: &serde_json::Value) -> bool {
    payload.get("stopEvents").is_some()
}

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
    };
    for event in answer.stop_events.iter().take(60) {
        let Some(line) = event.line() else { continue };
        let destination = event.destination();
        if !station.matches(line, destination) {
            continue;
        }
        for link in event.infos.iter().flat_map(|info| &info.links) {
            push_notice(
                &mut live.notices,
                text(&link.url_text).or_else(|| text(&link.title)),
                text(&link.content).or_else(|| text(&link.html_text)),
            );
        }
        let Some(planned_at) = event.planned else {
            continue;
        };
        let predicted_at = event.predicted();
        if predicted_at.unwrap_or(planned_at) <= keep_after {
            continue;
        }
        live.lines.push(line.to_owned());
        live.departures.push(Departure {
            line: line.to_owned(),
            destination: destination.to_owned(),
            platform: event.platform().to_owned(),
            vehicle: event.vehicle(),
            planned_at,
            predicted_at,
            cancelled: event.cancelled(),
        });
    }
    live.departures.sort_by(Departure::chronological);
    live.lines = sorted_lines(live.lines);
    Ok(live)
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

/// See [`super::service_catalog`]. A `rapidJSON` answer lists no services
/// beyond its departures, so only lines with a departure in the answer appear.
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
            r#"{{"schema":"ding-departures.stations","version":1,"stations":[{{"id":"de:08421:1350"{filter}}}]}}"#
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
        let live = parse_from(&sample(), &station(""), now).unwrap();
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
        let live = parse_from(&sample(), &station(""), at(0, 0)).unwrap();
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
        let live = parse_from(&sample(), &station(""), at(3, 20)).unwrap();
        assert_eq!(live.departures.len(), 2, "only the two after 03:20");
        let only_two = station(r#","lines":{"2":["Botanischer Garten"]}"#);
        let live = parse_from(&sample(), &only_two, at(0, 0)).unwrap();
        assert_eq!(live.lines, ["2"]);
    }

    #[test]
    fn another_stop_is_refused() {
        let other = station("").id.replace("1350", "1019");
        let mut payload = sample();
        payload["locations"][0]["id"] = other.into();
        assert!(parse_from(&payload, &station(""), at(0, 0)).is_err());
        assert!(
            parse_from(
                &serde_json::json!({"stopEvents": []}),
                &station(""),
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
        assert!(parse_from(&payload, &station(""), at(0, 0)).is_err());
        payload["stopEvents"][1]["departureTimePlanned"] = serde_json::Value::Null;
        let live = parse_from(&payload, &station(""), at(0, 0)).unwrap();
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
}

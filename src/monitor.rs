// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! Whether DING and SWU are up: each request and each periodic check
//! counts, outages are kept with their start, end, and reason, and
//! availability is reported over the last 24 hours.

use crate::model::Time;
use chrono::TimeDelta;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

/// Failed requests in a row before a source counts as down.
pub const DOWN_AFTER: u32 = 3;
/// Outages kept for the diagnostics.
const OUTAGES: usize = 10;
/// Results kept for the availability, over this long.
const WINDOW: TimeDelta = TimeDelta::hours(24);
/// At most this many results are kept for it.
const RESULTS: usize = 2_000;

/// A source's state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// Nothing known yet.
    #[default]
    Unknown,
    /// Answering.
    Up,
    /// Answering, but without live data (SWU with no vehicle on a trip).
    NoLiveData,
    /// Not answering: `DOWN_AFTER` failures in a row.
    Down,
}

/// One outage or spell without live data.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outage {
    /// `down` or `no_live_data`.
    pub state: State,
    /// When it began.
    pub from: Time,
    /// When it ended; `None` while it lasts.
    pub until: Option<Time>,
    /// The first error or reason.
    pub reason: String,
}

/// Health of one source.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Source {
    /// Current state.
    pub state: State,
    /// Since when.
    pub since: Option<Time>,
    /// Last good answer.
    pub last_ok: Option<Time>,
    /// Last failure.
    pub last_failure: Option<Time>,
    /// Its error.
    pub last_error: Option<String>,
    /// Failures since the last good answer.
    pub consecutive_failures: u32,
    /// Requests and failures since start.
    #[serde(default)]
    pub requests: u64,
    /// Failed requests since start.
    #[serde(default)]
    pub failures: u64,
    /// Share of good answers over the last 24 hours, 0–100.
    pub availability: Option<f64>,
    /// The latest outages, newest first.
    pub outages: VecDeque<Outage>,
    #[serde(skip)]
    results: VecDeque<(Time, bool)>,
}

impl Source {
    /// A good answer with live data.
    pub fn success(&mut self, now: Time) {
        self.last_ok = Some(now);
        self.consecutive_failures = 0;
        self.result(now, true);
        self.enter(State::Up, now, "");
    }

    /// A good answer without live data.
    pub fn no_live_data(&mut self, now: Time, reason: &str) {
        self.last_ok = Some(now);
        self.consecutive_failures = 0;
        self.result(now, true);
        self.enter(State::NoLiveData, now, reason);
    }

    /// A failed request; down after `DOWN_AFTER` in a row.
    pub fn failure(&mut self, now: Time, error: &str) {
        self.last_failure = Some(now);
        self.last_error = Some(error.to_owned());
        self.consecutive_failures += 1;
        self.result(now, false);
        if self.consecutive_failures >= DOWN_AFTER {
            self.enter(State::Down, now, error);
        }
    }

    /// Whether requests are worth making: not down and with live data.
    pub fn usable(&self) -> bool {
        !matches!(self.state, State::Down | State::NoLiveData)
    }

    fn result(&mut self, now: Time, ok: bool) {
        self.requests += 1;
        self.failures += u64::from(!ok);
        self.results.push_back((now, ok));
        while self.results.len() > RESULTS
            || self
                .results
                .front()
                .is_some_and(|(at, _)| now - *at > WINDOW)
        {
            self.results.pop_front();
        }
        let good = self.results.iter().filter(|(_, ok)| *ok).count();
        self.availability = Some((good as f64 * 1000.0 / self.results.len() as f64).round() / 10.0);
    }

    fn enter(&mut self, state: State, now: Time, reason: &str) {
        if self.state == state {
            return;
        }
        if let Some(open) = self
            .outages
            .front_mut()
            .filter(|outage| outage.until.is_none())
        {
            open.until = Some(now);
        }
        if matches!(state, State::Down | State::NoLiveData) {
            self.outages.push_front(Outage {
                state,
                from: now,
                until: None,
                reason: reason.to_owned(),
            });
            self.outages.truncate(OUTAGES);
        }
        self.state = state;
        self.since = Some(now);
    }
}

/// Health of both sources.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Sources {
    /// DING's departure monitor and stop search.
    pub ding: Source,
    /// SWU's live data.
    pub swu: Source,
    /// SWU stop requests are skipped until then, while it has no live data.
    #[serde(default)]
    pub swu_paused_until: Option<Time>,
    /// Since when every SWU stop answer has been empty.
    #[serde(skip)]
    swu_empty_since: Option<Time>,
}

/// Without live data for this long in service hours, SWU counts as having
/// none, and stop requests pause.
pub const SWU_EMPTY_AFTER: TimeDelta = TimeDelta::minutes(10);
/// How long SWU stop requests pause then, before one is tried again.
pub const SWU_PAUSE: TimeDelta = TimeDelta::minutes(5);

impl Sources {
    /// A good SWU stop answer with `rows` departures. Empty answers for
    /// [`SWU_EMPTY_AFTER`] in service hours mean SWU has no live data:
    /// stop requests then pause for [`SWU_PAUSE`].
    pub fn swu_answer(&mut self, rows: usize, now: Time) {
        if rows > 0 || !swu_service_hours(now) {
            self.swu_empty_since = None;
            self.swu_paused_until = None;
            self.swu.success(now);
        } else {
            let since = *self.swu_empty_since.get_or_insert(now);
            if now - since >= SWU_EMPTY_AFTER {
                self.swu
                    .no_live_data(now, "SWU lists no departures at any stop asked for");
                self.swu_paused_until = Some(now + SWU_PAUSE);
            }
        }
    }

    /// Whether SWU stop requests pause now, and for how many seconds.
    pub fn swu_pause(&self, now: Time) -> Option<u64> {
        self.swu_paused_until
            .filter(|until| *until > now)
            .map(|until| (until - now).num_seconds().max(1) as u64)
    }
}

/// What SWU's vehicle list (`vehicle/trip/Trip`) says: how many vehicles
/// are on a trip, and so whether SWU has live data at all.
pub fn swu_vehicles_on_trips(payload: &serde_json::Value) -> Option<usize> {
    let vehicles = payload["VehicleTrip"]["TripData"].as_array()?;
    Some(
        vehicles
            .iter()
            .filter(|vehicle| vehicle["IsActive"].as_bool() == Some(true))
            .filter(|vehicle| !vehicle["JourneyData"]["RouteNumber"].is_null())
            .count(),
    )
}

/// Whether SWU runs services at `now`: roughly 05:00 to 01:00 in Ulm. An
/// empty vehicle list at night is no outage.
pub fn swu_service_hours(now: Time) -> bool {
    use chrono::Timelike;
    let hour = now.with_timezone(&chrono_tz::Europe::Berlin).hour();
    !(1..5).contains(&hour)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(minute: i64) -> Time {
        "2026-12-15T15:00:00Z".parse::<Time>().unwrap() + TimeDelta::minutes(minute)
    }

    #[test]
    fn a_source_goes_down_after_failures_and_comes_back() {
        let mut source = Source::default();
        assert_eq!(source.state, State::Unknown);
        source.success(at(0));
        assert_eq!(source.state, State::Up);
        source.failure(at(1), "DING request timed out");
        source.failure(at(2), "DING request timed out");
        // Two failures are a hiccup, not an outage.
        assert_eq!(source.state, State::Up);
        assert!(source.usable());
        source.failure(at(3), "DING answered HTTP 503");
        assert_eq!(source.state, State::Down);
        assert_eq!(source.since, Some(at(3)));
        assert!(!source.usable());
        assert_eq!(source.outages[0].reason, "DING answered HTTP 503");
        assert_eq!(source.outages[0].until, None);
        source.success(at(10));
        assert_eq!(source.state, State::Up);
        assert_eq!(source.outages[0].until, Some(at(10)));
        assert_eq!(source.availability, Some(40.0));
    }

    #[test]
    fn no_live_data_is_its_own_state() {
        let mut source = Source::default();
        source.no_live_data(at(0), "no vehicle on a trip");
        assert_eq!(source.state, State::NoLiveData);
        assert!(!source.usable());
        assert_eq!(source.outages.len(), 1);
        // Again: still the same spell.
        source.no_live_data(at(5), "no vehicle on a trip");
        assert_eq!(source.outages.len(), 1);
        source.success(at(9));
        assert_eq!(source.outages[0].until, Some(at(9)));
        assert_eq!(source.availability, Some(100.0));
    }

    #[test]
    fn swu_vehicle_list() {
        let payload = serde_json::json!({"VehicleTrip": {"TripData": [
            {"VehicleNumber": 1, "IsActive": false},
            {"VehicleNumber": 41, "IsActive": true, "JourneyData": {"RouteNumber": null}},
            {"VehicleNumber": 60, "IsActive": true, "JourneyData": {"RouteNumber": 2}}
        ]}});
        assert_eq!(swu_vehicles_on_trips(&payload), Some(1));
        assert_eq!(swu_vehicles_on_trips(&serde_json::json!({})), None);
        // 16:20 in Ulm: service; 02:30: night.
        assert!(swu_service_hours("2026-12-15T15:20:00Z".parse().unwrap()));
        assert!(!swu_service_hours("2026-12-15T01:30:00Z".parse().unwrap()));
    }
}

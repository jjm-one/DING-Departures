// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! Departures per stop: turning DING's answers into boards, and when to ask
//! again.

use crate::settings::SavedStop;
use chrono::TimeDelta;
use ding_departures::{
    config::{Language, Palette, Station},
    feed,
    model::{Board, DATA_SCHEMA, DATA_VERSION, Pull, Snapshot, Source, Time},
};
use serde_json::Value;

/// Data older than this shows as stale on the board.
pub const STALE_AFTER: TimeDelta = TimeDelta::minutes(3);

/// What the app knows about one stop.
#[derive(Clone, Debug, Default)]
pub struct StopState {
    /// The last good board.
    pub board: Option<Board>,
    /// Unfiltered services and directions advertised by the last valid answer.
    pub services: Option<std::collections::BTreeMap<String, Vec<String>>>,
    /// A small last answer for applying filters without another request.
    pub last_payload: Option<Value>,
    /// Requests and their outcome.
    pub pull: Pull,
    /// Whether a request is running.
    pub loading: bool,
    /// Size of the last answer, in bytes.
    pub bytes: usize,
    /// The relay served an older answer because DING could not be asked.
    pub relayed_stale: bool,
    /// Not before this time, as the relay asked.
    pub retry_at: Option<Time>,
}

/// Builds the board for `stop` from DING's departure monitor answer,
/// fetched by the relay at `fetched_at`.
pub fn board(
    stop: &SavedStop,
    payload: &Value,
    fetched_at: Time,
    now: Time,
) -> anyhow::Result<Board> {
    let station = Station {
        id: stop.id.clone(),
        name: Some(stop.title()),
        lines: stop
            .lines
            .iter()
            .map(|(line, directions)| {
                (
                    ding_departures::config::service_key(line),
                    directions
                        .iter()
                        .map(|direction| ding_departures::config::service_key(direction))
                        .collect(),
                )
            })
            .collect(),
        leave_in: stop
            .walk_minutes
            .map(|minutes| ding_departures::config::LeaveIn {
                minutes,
                walk_lead_minutes: stop.walk_lead_minutes,
                enabled: stop.show_leave_in.unwrap_or(true),
                too_late: stop.too_late,
            }),
        default: false,
    };
    let live = feed::parse(payload, &station, now)?;
    Ok(Board {
        id: stop.id.clone(),
        name: stop.title(),
        walk_minutes: stop.effective_walk_minutes(),
        walk_lead_minutes: stop.walk_lead_minutes,
        too_late: stop.too_late,
        source: Source::Ding,
        stale_at: fetched_at + STALE_AFTER,
        timetable_through: None,
        lines: live.lines,
        departures: live.departures,
        notices: live.notices,
        pull: Pull::default(),
    })
}

/// A dataset with one board, as the renderer expects it.
pub fn snapshot(board: &Board, language: Language, now: Time) -> Snapshot {
    Snapshot {
        schema: DATA_SCHEMA.into(),
        version: DATA_VERSION,
        language,
        palette: Palette::Tricolor,
        rotation_seconds: 20,
        panel: Default::default(),
        default_board: 0,
        started_at: now,
        updated_at: board.pull.succeeded_at.unwrap_or(now),
        timetable: Default::default(),
        boards: vec![board.clone()],
        requests: Default::default(),
    }
}

/// Seconds until the next departure to leave for, or to catch without a
/// walk.
fn lead(board: &Board, now: Time) -> Option<i64> {
    let walk = TimeDelta::minutes(i64::from(board.walk_minutes.unwrap_or(0)));
    board
        .departures
        .iter()
        .filter(|row| !row.cancelled && row.effective() > now)
        .map(|row| (row.effective() - walk - now).num_seconds())
        .find(|seconds| *seconds > -60)
}

impl StopState {
    /// How often to ask while the stop is on screen: every 30 seconds when
    /// leaving soon (the relay shares answers for 20), otherwise every
    /// minute, and every two minutes when nothing is due within 35 minutes;
    /// longer after failures.
    pub fn interval(&self, now: Time, on_board: bool) -> TimeDelta {
        let base = match self.board.as_ref().and_then(|board| lead(board, now)) {
            Some(seconds) if on_board && seconds < 20 * 60 => 30,
            Some(seconds) if seconds > 35 * 60 => 120,
            _ => 60,
        };
        let failures = self.pull.consecutive_failures.min(4);
        TimeDelta::seconds((base << failures).min(300))
    }

    /// Whether to ask now.
    pub fn due(&self, now: Time, on_board: bool) -> bool {
        if self.loading || self.retry_at.is_some_and(|at| at > now) {
            return false;
        }
        self.pull
            .attempted_at
            .is_none_or(|last| now - last >= self.interval(now, on_board))
    }

    /// Notes the start of a request.
    pub fn started(&mut self, now: Time) {
        self.loading = true;
        self.pull.attempted_at = Some(now);
        self.pull.attempts += 1;
    }

    /// Notes a good answer.
    pub fn succeeded(
        &mut self,
        mut board: Board,
        fetched_at: Time,
        elapsed_ms: u64,
        bytes: usize,
        stale: bool,
    ) {
        self.loading = false;
        self.retry_at = None;
        self.bytes = bytes;
        self.relayed_stale = stale;
        self.pull.succeeded_at = Some(fetched_at);
        self.pull.elapsed_ms = Some(elapsed_ms);
        self.pull.successes += 1;
        self.pull.consecutive_failures = 0;
        self.pull.error = None;
        board.pull = self.pull.clone();
        self.board = Some(board);
    }

    /// Notes a failure; `retry` is the relay's wish when to ask again.
    pub fn failed(&mut self, error: String, elapsed_ms: u64, retry: Option<Time>) {
        self.loading = false;
        self.retry_at = retry;
        self.pull.elapsed_ms = Some(elapsed_ms);
        self.pull.consecutive_failures = self.pull.consecutive_failures.saturating_add(1);
        self.pull.error = Some(error);
        if let Some(board) = &mut self.board {
            board.pull = self.pull.clone();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stop() -> SavedStop {
        SavedStop {
            id: "de:08421:1350".into(),
            name: "Ehinger Tor".into(),
            place: Some("Ulm".into()),
            walk_minutes: Some(5),
            walk_lead_minutes: ding_departures::config::DEFAULT_WALK_LEAD_MINUTES,
            vehicles: Vec::new(),
            too_late: Default::default(),
            lines: Default::default(),
            show_leave_in: None,
        }
    }

    fn payload(minutes: &[u32]) -> Value {
        let rows: Vec<Value> = minutes
            .iter()
            .map(|minute| {
                serde_json::json!({
                    "servingLine": {"number": "2", "direction": "Kuhberg", "motType": "4"},
                    "dateTime": {"year": 2026, "month": 12, "day": 13, "hour": 13, "minute": minute}
                })
            })
            .collect();
        serde_json::json!({
            "dm": {"points": {"point": {"name": "Ehinger Tor", "ref": {"gid": "de:08421:1350"}}}},
            "departureList": rows
        })
    }

    #[test]
    fn answers_become_boards_with_the_chosen_walk() {
        // 13:00 local is 12:00 UTC in December.
        let now: Time = "2026-12-13T12:00:00Z".parse().unwrap();
        let board = board(&stop(), &payload(&[4, 30]), now, now).unwrap();
        assert_eq!(board.name, "Ulm · Ehinger Tor");
        assert_eq!(board.walk_minutes, Some(5));
        assert_eq!(board.departures.len(), 2);
        assert_eq!(board.stale_at, now + STALE_AFTER);
        let data = snapshot(&board, Language::En, now);
        data.validate().unwrap();
        // A different stop in the answer is refused.
        let other = SavedStop {
            id: "de:08421:1202".into(),
            ..stop()
        };
        assert!(super::board(&other, &payload(&[4]), now, now).is_err());
    }

    #[test]
    fn direction_filters_keep_only_matching_departures_and_disable_walk() {
        let now: Time = "2026-12-13T12:00:00Z".parse().unwrap();
        let mut stop = stop();
        stop.show_leave_in = Some(false);
        stop.lines.insert("2".into(), vec!["Kuhberg".into()]);
        let mut answer = payload(&[4, 30, 45]);
        answer["departureList"][1]["servingLine"]["direction"] = "Böfingen".into();
        answer["departureList"][2]["servingLine"]["number"] = "5".into();
        answer["servingLines"]["lines"] = serde_json::json!({
            "mode": {"line": {"number": "RE5", "destination": "Stuttgart"}}
        });
        let result = board(&stop, &answer, now, now).unwrap();
        assert_eq!(stop.walk_minutes, Some(5));
        assert_eq!(result.walk_minutes, None);
        assert_eq!(result.departures.len(), 1);
        assert_eq!(result.departures[0].destination, "Kuhberg");
        let catalog = feed::service_catalog(&answer);
        assert_eq!(catalog["2"], ["Böfingen", "Kuhberg"]);
        assert_eq!(catalog["5"], ["Kuhberg"]);
        assert_eq!(catalog["RE5"], ["Stuttgart"]);
    }

    #[test]
    fn requests_follow_the_next_departure_and_back_off() {
        let now: Time = "2026-12-13T12:00:00Z".parse().unwrap();
        let mut state = StopState::default();
        assert!(state.due(now, true));
        state.started(now);
        assert!(!state.due(now + TimeDelta::minutes(5), true));
        // Leaving in 9 minutes: every 30 s on the board, every minute on the
        // overview.
        let soon = board(&stop(), &payload(&[14]), now, now).unwrap();
        state.succeeded(soon, now, 120, 2048, false);
        assert_eq!(state.interval(now, true), TimeDelta::seconds(30));
        assert_eq!(state.interval(now, false), TimeDelta::seconds(60));
        assert!(state.due(now + TimeDelta::seconds(30), true));
        assert_eq!(state.board.as_ref().unwrap().pull.successes, 1);
        // Nothing within 35 minutes: every two minutes.
        let later = board(&stop(), &payload(&[50]), now, now).unwrap();
        state.succeeded(later, now, 120, 2048, false);
        assert_eq!(state.interval(now, true), TimeDelta::seconds(120));
        // Failures double the interval, up to five minutes, and the relay's
        // wish to wait is kept.
        state.started(now);
        state.failed("HTTP 503".into(), 30, Some(now + TimeDelta::seconds(90)));
        assert_eq!(state.interval(now, true), TimeDelta::seconds(240));
        assert!(!state.due(now + TimeDelta::seconds(60), true));
        for _ in 0..5 {
            state.failed("HTTP 503".into(), 30, None);
        }
        assert_eq!(state.interval(now, true), TimeDelta::seconds(300));
        assert_eq!(state.board.as_ref().unwrap().pull.consecutive_failures, 6);
    }
}

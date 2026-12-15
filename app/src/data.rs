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
    /// SWU's live times for this stop, from the last answer.
    pub swu: Vec<ding_departures::feed::swu::Passage>,
    /// SWU does not serve this stop: not asked again.
    pub no_swu: bool,
    /// Why the last SWU request failed.
    pub swu_error: Option<String>,
    /// Departures that took SWU's time on the last board.
    pub swu_matched: usize,
}

impl StopState {
    /// Lays SWU's live times over the board's DING departures.
    pub fn sharpen(&mut self, board: &mut Board) {
        self.swu_matched = ding_departures::feed::swu::merge(&mut board.departures, &self.swu);
    }
}

/// Builds the board for `stop` from DING's departure monitor answer,
/// fetched by the relay at `fetched_at`.
pub fn board(
    stop: &SavedStop,
    walk_lead_minutes: u16,
    run_minutes: u16,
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
                walk_lead_minutes: Some(walk_lead_minutes),
                enabled: stop.show_leave_in.unwrap_or(true),
                too_late: stop.too_late,
            }),
        default: false,
        walk_lead: walk_lead_minutes,
        run: run_minutes,
    };
    let live = feed::parse(payload, &station, now)?;
    Ok(Board {
        id: stop.id.clone(),
        name: stop.title(),
        walk_minutes: stop.effective_walk_minutes(),
        walk_lead_minutes,
        run_minutes,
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
    /// How often to ask while the stop is on screen, by the time until
    /// leaving: within 20 minutes every minute on the board (two on the
    /// overview), then 2, 5 and 15 minutes as departures move further away
    /// or there are none. A wait never runs past the moment the next
    /// departure comes within 20 minutes. Failures double the wait, up to
    /// 15 minutes. The relay's own wait (`retry_at`) comes on top.
    pub fn interval(&self, now: Time, on_board: bool) -> TimeDelta {
        let lead = self.board.as_ref().and_then(|board| lead(board, now));
        let tier: i64 = match lead {
            None => 15 * 60,
            Some(seconds) if seconds < 20 * 60 => {
                if on_board {
                    60
                } else {
                    2 * 60
                }
            }
            Some(seconds) if seconds < 45 * 60 => 2 * 60,
            Some(seconds) if seconds < 90 * 60 => 5 * 60,
            Some(_) => 15 * 60,
        };
        let base = match lead {
            Some(seconds) if seconds >= 20 * 60 => tier.min((seconds - 20 * 60).max(60)),
            _ => tier,
        };
        let failures = self.pull.consecutive_failures.min(4);
        TimeDelta::seconds((base << failures).min(15 * 60))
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

    /// Notes a good answer; `refresh_at` is when the relay's copy goes stale.
    pub fn succeeded(
        &mut self,
        mut board: Board,
        fetched_at: Time,
        elapsed_ms: u64,
        bytes: usize,
        stale: bool,
        refresh_at: Option<Time>,
    ) {
        self.loading = false;
        self.retry_at = refresh_at;
        self.bytes = bytes;
        self.relayed_stale = stale;
        self.pull.succeeded_at = Some(fetched_at);
        self.pull.elapsed_ms = Some(elapsed_ms);
        self.pull.successes += 1;
        self.pull.consecutive_failures = 0;
        self.pull.error = None;
        board.pull = self.pull.clone();
        self.board = Some(board);
        // Stale once the next answer is overdue by STALE_AFTER, so quiet
        // stops polled every 15 minutes do not read stale in between.
        let next = refresh_at
            .unwrap_or(fetched_at)
            .max(fetched_at + self.interval(fetched_at, false));
        if let Some(board) = &mut self.board {
            board.stale_at = board.stale_at.max(next + STALE_AFTER);
        }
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

    const LEAD: u16 = ding_departures::config::DEFAULT_WALK_LEAD_MINUTES;
    const RUN: u16 = ding_departures::config::DEFAULT_RUN_MINUTES;

    fn stop() -> SavedStop {
        SavedStop {
            id: "de:08421:1350".into(),
            name: "Ehinger Tor".into(),
            place: Some("Ulm".into()),
            walk_minutes: Some(5),
            walk_lead_minutes: None,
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
        let board = board(&stop(), LEAD, RUN, &payload(&[4, 30]), now, now).unwrap();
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
        assert!(super::board(&other, LEAD, RUN, &payload(&[4]), now, now).is_err());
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
        let result = board(&stop, LEAD, RUN, &answer, now, now).unwrap();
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
        // Leaving in 9 minutes: every minute on the board, every two on the
        // overview.
        let soon = board(&stop(), LEAD, RUN, &payload(&[14]), now, now).unwrap();
        state.succeeded(soon.clone(), now, 120, 2048, false, None);
        assert_eq!(state.interval(now, true), TimeDelta::seconds(60));
        assert_eq!(state.interval(now, false), TimeDelta::seconds(120));
        assert!(state.due(now + TimeDelta::seconds(60), true));
        assert_eq!(state.board.as_ref().unwrap().pull.successes, 1);
        // The relay's wait until its copy goes stale is kept.
        state.succeeded(
            soon,
            now,
            120,
            2048,
            false,
            Some(now + TimeDelta::seconds(90)),
        );
        assert!(!state.due(now + TimeDelta::seconds(60), true));
        assert!(state.due(now + TimeDelta::seconds(90), true));
        // The walk is 5 minutes. Leaving in 30 minutes: every two minutes,
        // but never past 20 minutes before leaving; in 50, every five;
        // nothing to leave for: 15 minutes.
        let tier = |minute: u32| {
            let mut state = StopState::default();
            state.succeeded(
                board(&stop(), LEAD, RUN, &payload(&[minute]), now, now).unwrap(),
                now,
                1,
                1,
                false,
                None,
            );
            state.interval(now, true).num_seconds()
        };
        assert_eq!(tier(35), 2 * 60);
        assert_eq!(tier(26), 60);
        assert_eq!(tier(55), 5 * 60);
        assert_eq!(
            StopState::default().interval(now, true).num_seconds(),
            15 * 60
        );
        // Failures double the interval, up to 15 minutes, and the relay's
        // wish to wait is kept.
        let later = board(&stop(), LEAD, RUN, &payload(&[40]), now, now).unwrap();
        state.succeeded(later, now, 120, 2048, false, None);
        assert_eq!(state.interval(now, true), TimeDelta::seconds(120));
        state.started(now);
        state.failed("HTTP 503".into(), 30, Some(now + TimeDelta::seconds(90)));
        assert_eq!(state.interval(now, true), TimeDelta::seconds(240));
        assert!(!state.due(now + TimeDelta::seconds(60), true));
        for _ in 0..5 {
            state.failed("HTTP 503".into(), 30, None);
        }
        assert_eq!(state.interval(now, true), TimeDelta::seconds(15 * 60));
        assert_eq!(state.board.as_ref().unwrap().pull.consecutive_failures, 6);
        // A quiet stop polled every 15 minutes does not read stale between
        // polls: stale only once the next answer is 3 minutes overdue.
        let mut quiet = StopState::default();
        quiet.succeeded(
            board(&stop(), LEAD, RUN, &payload(&[]), now, now).unwrap(),
            now,
            1,
            1,
            false,
            None,
        );
        assert_eq!(
            quiet.board.as_ref().unwrap().stale_at,
            now + TimeDelta::minutes(15) + STALE_AFTER
        );
    }
}

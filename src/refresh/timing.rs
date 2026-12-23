// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! When the panel refreshes: minimum intervals, the pace that follows the
//! next departure to leave for, and slots aligned to the minute.

use crate::model::{Board, Time};
use chrono::TimeDelta;
use std::time::Duration;

/// Minimum seconds between full refreshes, as Waveshare recommends.
pub const FULL_MINIMUM: u64 = 180;

/// Minimum seconds between partial refreshes.
pub const PARTIAL_MINIMUM: u64 = 30;

/// Leaving within this time: the panel refreshes every minute and shows the
/// clock and the minutes until leaving.
pub const SOON: TimeDelta = TimeDelta::minutes(15);

/// Leaving within this time (but not soon): every two and a half minutes...
pub const LATER: TimeDelta = TimeDelta::minutes(25);

/// Seconds between refreshes when leaving within 25 minutes.
pub const LATER_INTERVAL: u64 = 150;

/// ...and otherwise every five minutes.
pub const CALM_INTERVAL: u64 = 300;

/// Whether a full-refresh cooldown has passed; a second's slack lets
/// refreshes that start on the minute keep that rhythm.
pub fn cooled_down(elapsed: Duration) -> bool {
    elapsed.as_secs() + 2 >= FULL_MINIMUM
}

/// Seconds until the next refresh may start: no sooner than `minimum` after
/// the last one started, and one second after a minute (or half-minute)
/// begins, so the clock and the countdowns are right for the whole minute.
pub fn next_slot(now: Time, started: Time, minimum: u64) -> u64 {
    // Slots on the minute (or half or quarter minute) that the interval
    // allows: 2:30 alternates between :01 and :31.
    let period = [60, 30, 20, 15, 10, 5, 1]
        .into_iter()
        .find(|period| minimum.is_multiple_of(*period))
        .unwrap_or(1) as i64;
    let earliest = started.timestamp() + minimum as i64;
    let slot = (earliest - 1 + period - 1).div_euclid(period) * period + 1;
    (slot - now.timestamp()).max(0) as u64
}

/// While waiting: seconds until one second after the next minute, so every
/// refresh, new data included, starts on the minute.
pub fn poll_seconds(now: Time) -> u64 {
    let into_minute = now.timestamp().rem_euclid(60) as u64;
    if into_minute < 1 {
        1 - into_minute
    } else {
        61 - into_minute
    }
}

/// Time until the next departure to leave for (departure minus the walk);
/// negative while a late one has not gone yet.
pub fn next_leave(board: &Board, now: Time) -> Option<TimeDelta> {
    let walk = TimeDelta::minutes(i64::from(board.walk_minutes.unwrap_or(0)));
    board
        .departures
        .iter()
        .filter(|row| !row.cancelled && row.effective() > now)
        .map(|row| row.effective() - walk - now)
        .min()
}

/// Seconds between refreshes for `board`: every minute from 15 minutes
/// before leaving, every 2:30 from 25 minutes, otherwise every 5 minutes.
pub fn pace(board: &Board, now: Time) -> u64 {
    match next_leave(board, now) {
        Some(left) if left <= SOON => 60,
        Some(left) if left <= LATER => LATER_INTERVAL,
        _ => CALM_INTERVAL,
    }
}

/// Least time between two refreshes within a minute: changes in between
/// go together with the next one.
pub const WITHIN_MINUTE_GAP: TimeDelta = TimeDelta::seconds(15);

/// When `board` next changes by itself: a departure's countdown, its "too
/// late" and its leaving all change at the departure's own second within a
/// minute; the stale mark at `stale_at`.
pub fn next_change(board: &Board, now: Time) -> Option<Time> {
    board
        .departures
        .iter()
        .map(|row| row.effective())
        .filter(|&at| at > now)
        .map(|at| {
            let minutes = ((at - now).num_milliseconds() - 1) / 60_000;
            at - TimeDelta::minutes(minutes)
        })
        .chain((board.stale_at > now).then_some(board.stale_at))
        .min()
}

/// When the pace next speeds up, as the next departure to leave for comes
/// within 25 or 15 minutes.
pub fn pace_change(board: &Board, now: Time) -> Option<Time> {
    let left = next_leave(board, now)?;
    [LATER, SOON]
        .into_iter()
        .find(|&threshold| left > threshold)
        .map(|threshold| now + left - threshold)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        model::{Departure, Source},
        refresh::content,
    };

    #[test]
    fn the_pace_follows_the_next_departure_to_leave_for() {
        let now: Time = "2026-12-12T14:00:00Z".parse().unwrap();
        let departure = |minutes, cancelled| Departure {
            line: "2".into(),
            destination: "Kuhberg".into(),
            platform: "A".into(),
            vehicle: None,
            planned_at: now + TimeDelta::minutes(minutes),
            predicted_at: None,
            cancelled,
            fleet: None,
            drive: None,
        };
        let board = |walk, rows| Board {
            id: "de:08421:1350".into(),
            name: "Ulm".into(),
            walk_minutes: walk,
            walk_lead_minutes: crate::config::DEFAULT_WALK_LEAD_MINUTES,
            run_minutes: crate::config::DEFAULT_RUN_MINUTES,
            too_late: Default::default(),
            source: Source::Ding,
            stale_at: now,
            timetable_through: None,
            lines: Vec::new(),
            departures: rows,
            notices: Vec::new(),
            pull: Default::default(),
            live_missing: Vec::new(),
        };
        // From 15 minutes before leaving: every minute; from 25: every 2:30.
        assert_eq!(pace(&board(None, vec![departure(14, false)]), now), 60);
        assert_eq!(pace(&board(None, vec![departure(15, false)]), now), 60);
        assert_eq!(pace(&board(None, vec![departure(16, false)]), now), 150);
        assert_eq!(pace(&board(None, vec![departure(25, false)]), now), 150);
        assert_eq!(pace(&board(None, vec![departure(26, false)]), now), 300);
        // The walk counts: a departure in 29 minutes means leaving in 24.
        assert_eq!(pace(&board(Some(5), vec![departure(29, false)]), now), 150);
        assert_eq!(pace(&board(Some(5), vec![departure(20, false)]), now), 60);
        // Cancelled and departed services do not count; none at all is calm.
        let gone = vec![departure(3, true), departure(-1, false)];
        assert_eq!(pace(&board(None, gone), now), 300);
        assert_eq!(pace(&board(None, Vec::new()), now), 300);
        // A late row (leave time passed, not departed) keeps the minute pace.
        assert_eq!(pace(&board(Some(5), vec![departure(3, false)]), now), 60);

        // The pace speeds up exactly 25, then 15 minutes before leaving:
        // leaving at 14:35 means every 2:30 from 14:10, every minute from 14:20.
        let rows = board(Some(5), vec![departure(40, false)]);
        let at = |minutes| now + TimeDelta::minutes(minutes);
        assert_eq!(pace_change(&rows, now), Some(at(10)));
        assert_eq!(pace(&rows, at(10)), 150);
        assert_eq!(pace_change(&rows, at(10)), Some(at(20)));
        assert_eq!(pace(&rows, at(20)), 60);
        assert_eq!(pace_change(&rows, at(20)), None);

        // New data is what matters, not the time of the last fetch.
        let mut fetched = board(Some(5), vec![departure(40, false)]);
        let before = content(&fetched, now);
        fetched.pull.succeeded_at = Some(now);
        assert_eq!(content(&fetched, now), before);
        fetched.departures[0].predicted_at = Some(at(43));
        assert_ne!(content(&fetched, now), before);
    }

    #[test]
    fn refreshes_start_just_after_the_minute() {
        let at = |text: &str| -> Time { text.parse().unwrap() };
        // A partial refresh every minute, started at :01.
        let started = at("2026-12-12T10:00:01Z");
        assert_eq!(next_slot(at("2026-12-12T10:00:04Z"), started, 60), 57);
        // A late start still lands on the next :01.
        let late = at("2026-12-12T10:00:20Z");
        assert_eq!(next_slot(at("2026-12-12T10:00:47Z"), late, 60), 74);
        // Full refreshes every three minutes keep the same rhythm.
        assert_eq!(next_slot(at("2026-12-12T10:00:30Z"), started, 180), 151);
        // Half-minute intervals use :01 and :31.
        assert_eq!(next_slot(at("2026-12-12T10:00:05Z"), started, 30), 26);
        // Every 2:30 alternates :01 and :31; every 5 minutes stays on :01.
        assert_eq!(next_slot(at("2026-12-12T10:00:20Z"), started, 150), 131);
        assert_eq!(next_slot(at("2026-12-12T10:00:20Z"), started, 300), 281);
        // Waiting ends one second after the next minute.
        assert_eq!(poll_seconds(at("2026-12-12T10:00:58Z")), 3);
        assert_eq!(poll_seconds(at("2026-12-12T10:00:10Z")), 51);
        assert_eq!(poll_seconds(at("2026-12-12T10:00:00Z")), 1);
        assert_eq!(poll_seconds(at("2026-12-12T10:00:01Z")), 60);
        assert!(cooled_down(Duration::from_secs(178)));
        assert!(!cooled_down(Duration::from_secs(170)));
    }
}

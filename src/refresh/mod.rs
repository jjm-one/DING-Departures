// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! Refresh planning for the e-paper panel, independent of the hardware:
//! what to draw ([`board_frame`]), how ([`plan()`]), and when ([`timing`]).

pub mod plan;
pub mod simulate;
pub mod state;
pub mod timing;
pub mod windows;

pub use plan::{MAX_WINDOWS, RedChange, Situation, Step, plan, red_differs};
pub use state::{Decision, Planner, Setup};
pub use windows::windows;

use crate::{
    config::{Language, Palette, TooLate},
    model::{Board, Departure, Snapshot, Time},
    render::{self, ListLayout, Options, Resolution},
};
use std::{collections::HashSet, time::Duration};
use timing::pace;

/// Partial refreshes can leave faint ghosts; a full refresh clears them at
/// the latest after this many partial ones (`EPD_MAX_PARTIALS`), and a
/// thorough one comes every hour anyway. Red changes bring full refreshes
/// far more often than this.
pub const MAX_PARTIALS: u8 = 60;

/// Fast full refreshes clean up less thoroughly than the normal one, which
/// therefore runs at least this often (and first after start).
pub const CLEAN_INTERVAL: Duration = Duration::from_secs(3600);

/// How far ahead to look for red that will change.
pub const LOOKAHEAD_MINUTES: i64 = 3;

/// Red that only goes away waits at most this long for a full refresh,
/// one panel rest.
pub const REMOVAL_GRACE: Duration = Duration::from_secs(180);

/// Red that new data brings (a delay, a cancellation) waits at most this
/// long for a full refresh that happens anyway: a minute, so changes in
/// consecutive answers share one.
pub const DATA_GRACE: Duration = Duration::from_secs(60);

/// Stops and notice pages turn with full refreshes the panel makes anyway,
/// or on their own when red is not about to change. After this long on one
/// page they turn on their own regardless.
pub const ROTATION_LIMIT: Duration = Duration::from_secs(360);

/// A departure on a board: stop, line, destination and timetable time.
pub type RowId = (String, String, String, Time);

fn row_id(stop: &str, row: &Departure) -> RowId {
    (
        stop.to_owned(),
        row.line.clone(),
        row.destination.clone(),
        row.planned_at,
    )
}

/// The rows of `board` that read "too late" at `now`, where the stop removes
/// them early ([`TooLate::Remove`]). A full refresh drops them: removing a
/// row moves the rows below, which only a full refresh can show, so they
/// stay until one happens anyway.
pub fn late_rows(board: &Board, now: Time) -> Vec<RowId> {
    match board.walk_minutes {
        Some(minutes) if now < board.stale_at && board.too_late == TooLate::Remove => board
            .departures
            .iter()
            .filter(|row| render::too_late(row, now, minutes, board.run_minutes))
            .map(|row| row_id(&board.id, row))
            .collect(),
        _ => Vec::new(),
    }
}

/// `snapshot` without the rows in `hidden`.
pub fn without(snapshot: &Snapshot, hidden: &HashSet<RowId>) -> Snapshot {
    let mut snapshot = snapshot.clone();
    if !hidden.is_empty() {
        for board in &mut snapshot.boards {
            let stop = &board.id;
            board
                .departures
                .retain(|row| !hidden.contains(&row_id(stop, row)));
        }
    }
    snapshot
}

/// Keeps only the rows of `hidden` still in `snapshot`.
pub fn prune(hidden: &mut HashSet<RowId>, snapshot: &Snapshot) {
    let present: HashSet<RowId> = snapshot
        .boards
        .iter()
        .flat_map(|board| board.departures.iter().map(|row| row_id(&board.id, row)))
        .collect();
    hidden.retain(|id| present.contains(id));
}

/// What a board shows apart from the time of the last fetch: departures,
/// notices, the data source and whether the data is stale.
pub fn content(board: &Board, now: Time) -> Vec<u8> {
    serde_json::to_vec(&(
        &board.departures,
        &board.notices,
        board.source,
        now >= board.stale_at,
    ))
    .unwrap_or_default()
}

/// Whether urgent red changes come from time (a countdown reaching its last
/// minutes, a row leaving) or from new data (a delay, a cancellation), given
/// the data and frame of the last full refresh: that data drawn for now
/// differs from its frame by time, and from `target` by the new data.
#[allow(clippy::too_many_arguments)]
pub fn red_sources(
    (previous, then): &(Snapshot, Vec<u8>),
    target: &[u8],
    view: usize,
    page: u64,
    now: Time,
    resolution: Resolution,
    palette: Palette,
    list: ListLayout,
    minutely: bool,
) -> (bool, bool) {
    if view >= previous.boards.len() {
        return (false, false);
    }
    let before = board_frame(previous, view, page, now, resolution, palette, minutely);
    (
        RedChange::between(then, &before, resolution, list).urgent(list),
        RedChange::between(&before, target, resolution, list).urgent(list),
    )
}

/// Draws `view` of `snapshot` at `at` for the panel: no clock and leave
/// times while it is not refreshing every minute. `minutely`: the panel
/// refreshes every minute whatever the departures (with partial refresh).
pub fn board_frame(
    snapshot: &Snapshot,
    view: usize,
    page: u64,
    at: Time,
    resolution: Resolution,
    palette: Palette,
    minutely: bool,
) -> Vec<u8> {
    use std::{
        collections::VecDeque,
        hash::{DefaultHasher, Hash, Hasher},
        sync::Mutex,
    };
    type Key = (u64, usize, u64, Time, (usize, usize), Palette, bool);
    /// Frames drawn lately: the planner draws the same moments again and
    /// again (each step looks a few minutes ahead, the next step draws those
    /// minutes once more), and drawing is most of its work.
    static DRAWN: Mutex<VecDeque<(Key, Vec<u8>)>> = Mutex::new(VecDeque::new());
    const KEPT: usize = 24;
    let mut hasher = DefaultHasher::new();
    serde_json::to_vec(snapshot)
        .unwrap_or_default()
        .hash(&mut hasher);
    let key: Key = (
        hasher.finish(),
        view,
        page,
        at,
        (resolution.width, resolution.height),
        palette,
        minutely,
    );
    let drawn = |cache: &VecDeque<(Key, Vec<u8>)>| {
        cache
            .iter()
            .find(|(seen, _)| *seen == key)
            .map(|(_, pixels)| pixels.clone())
    };
    if let Some(pixels) = drawn(&DRAWN.lock().unwrap_or_else(|error| error.into_inner())) {
        return pixels;
    }
    let pixels = draw_frame(snapshot, view, page, at, resolution, palette, minutely);
    let mut cache = DRAWN.lock().unwrap_or_else(|error| error.into_inner());
    if drawn(&cache).is_none() {
        if cache.len() == KEPT {
            cache.pop_front();
        }
        cache.push_back((key, pixels.clone()));
    }
    pixels
}

fn draw_frame(
    snapshot: &Snapshot,
    view: usize,
    page: u64,
    at: Time,
    resolution: Resolution,
    palette: Palette,
    minutely: bool,
) -> Vec<u8> {
    let options = Options {
        resolution,
        palette: Some(palette),
        page: Some(page),
        calm: !minutely && pace(&snapshot.boards[view], at) > 60,
        // The planner removes "too late" rows itself, with a full refresh.
        keep_too_late: true,
        ..Options::default()
    };
    let fallback = (Language::De, Palette::Tricolor);
    render::render_with(Some(snapshot), at, Some(view), fallback, options).pixels
}

/// A one-stop snapshot at `now` with departures `minutes` ahead and a
/// five-minute walk, for tests.
#[cfg(test)]
pub(crate) fn sample(now: Time, minutes: &[i64]) -> Snapshot {
    use crate::model::{DATA_SCHEMA, DATA_VERSION, Source};
    let departures = minutes
        .iter()
        .enumerate()
        .map(|(index, &minutes)| Departure {
            line: (index + 1).to_string(),
            destination: format!("Ziel {index}"),
            platform: "A".into(),
            vehicle: None,
            planned_at: now + chrono::TimeDelta::minutes(minutes),
            predicted_at: None,
            cancelled: false,
        })
        .collect();
    Snapshot {
        schema: DATA_SCHEMA.into(),
        version: DATA_VERSION,
        language: Language::De,
        palette: Palette::Tricolor,
        rotation_seconds: 20,
        panel: Default::default(),
        default_board: 0,
        started_at: now,
        updated_at: now,
        timetable: Default::default(),
        boards: vec![Board {
            id: "de:08421:1350".into(),
            name: "Ulm".into(),
            walk_minutes: Some(5),
            walk_lead_minutes: crate::config::DEFAULT_WALK_LEAD_MINUTES,
            run_minutes: crate::config::DEFAULT_RUN_MINUTES,
            too_late: Default::default(),
            source: Source::Ding,
            stale_at: now + chrono::TimeDelta::hours(1),
            timetable_through: None,
            lines: Vec::new(),
            departures,
            notices: Vec::new(),
            pull: Default::default(),
            live_missing: Vec::new(),
        }],
        requests: Default::default(),
        sources: Default::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{DATA_SCHEMA, DATA_VERSION, Source};

    const PANEL: Resolution = Resolution {
        width: 800,
        height: 480,
    };

    #[test]
    fn red_is_told_apart_by_its_source() {
        let now: Time = "2026-12-12T14:00:00Z".parse().unwrap();
        let departure = Departure {
            line: "2".into(),
            destination: "Kuhberg".into(),
            platform: "A".into(),
            vehicle: None,
            planned_at: now + chrono::TimeDelta::minutes(9),
            predicted_at: Some(now + chrono::TimeDelta::minutes(9)),
            cancelled: false,
        };
        let snapshot = Snapshot {
            schema: DATA_SCHEMA.into(),
            version: DATA_VERSION,
            language: Language::De,
            palette: Palette::Tricolor,
            rotation_seconds: 20,
            panel: Default::default(),
            default_board: 0,
            started_at: now,
            updated_at: now,
            timetable: Default::default(),
            boards: vec![Board {
                id: "de:08421:1350".into(),
                name: "Ulm".into(),
                walk_minutes: Some(5),
                walk_lead_minutes: crate::config::DEFAULT_WALK_LEAD_MINUTES,
                run_minutes: crate::config::DEFAULT_RUN_MINUTES,
                too_late: Default::default(),
                source: Source::Ding,
                stale_at: now + chrono::TimeDelta::hours(1),
                timetable_through: None,
                lines: vec!["2".into()],
                departures: vec![departure],
                notices: Vec::new(),
                pull: Default::default(),
                live_missing: Vec::new(),
            }],
            requests: Default::default(),
            sources: Default::default(),
        };
        let list = render::list_layout(PANEL);
        let frame = |snapshot: &Snapshot, at| {
            board_frame(snapshot, 0, 0, at, PANEL, Palette::Tricolor, false)
        };
        let basis = (snapshot.clone(), frame(&snapshot, now));
        let sources = |target: &[u8], at| {
            red_sources(
                &basis,
                target,
                0,
                0,
                at,
                PANEL,
                Palette::Tricolor,
                list,
                false,
            )
        };
        // Leaving at 14:04: at 14:01 the red bars ("2 min") appear: time.
        let later = now + chrono::TimeDelta::minutes(1);
        assert_eq!(sources(&frame(&snapshot, later), later), (true, false));
        // New data at 14:00 says it comes three minutes early: leave within
        // a minute, red bars now, from the data.
        let mut early = snapshot.clone();
        early.boards[0].departures[0].predicted_at = Some(now + chrono::TimeDelta::minutes(6));
        assert_eq!(sources(&frame(&early, now), now), (false, true));
        // A delay alone brings no red: it is black.
        let mut delayed = snapshot.clone();
        delayed.boards[0].departures[0].predicted_at = Some(now + chrono::TimeDelta::minutes(12));
        assert_eq!(sources(&frame(&delayed, now), now), (false, false));
        // Nothing new: nothing urgent.
        assert_eq!(sources(&frame(&snapshot, now), now), (false, false));
    }

    #[test]
    fn late_rows_are_dropped_and_forgotten() {
        let now: Time = "2026-12-12T14:00:00Z".parse().unwrap();
        let row = |line: &str, minutes| Departure {
            line: line.into(),
            destination: "Kuhberg".into(),
            platform: "A".into(),
            vehicle: None,
            planned_at: now + chrono::TimeDelta::minutes(minutes),
            predicted_at: None,
            cancelled: false,
        };
        let mut cancelled = row("3", 1);
        cancelled.cancelled = true;
        let mut snapshot = Snapshot {
            schema: DATA_SCHEMA.into(),
            version: DATA_VERSION,
            language: Language::De,
            palette: Palette::Tricolor,
            rotation_seconds: 20,
            panel: Default::default(),
            default_board: 0,
            started_at: now,
            updated_at: now,
            timetable: Default::default(),
            boards: Vec::new(),
            requests: Default::default(),
            sources: Default::default(),
        };
        snapshot.boards.push(Board {
            id: "stop".into(),
            name: "Ulm".into(),
            walk_minutes: Some(5),
            walk_lead_minutes: crate::config::DEFAULT_WALK_LEAD_MINUTES,
            run_minutes: crate::config::DEFAULT_RUN_MINUTES,
            too_late: Default::default(),
            source: Source::Ding,
            stale_at: now + chrono::TimeDelta::hours(1),
            timetable_through: None,
            lines: Vec::new(),
            // Leave at 13:58 (too late), 14:00 (RUN), cancelled, 14:05.
            departures: vec![row("1", 3), row("2", 5), cancelled, row("4", 10)],
            notices: Vec::new(),
            pull: Default::default(),
            live_missing: Vec::new(),
        });
        let board = &snapshot.boards[0];
        let late = late_rows(board, now);
        assert_eq!(late.len(), 1);
        let mut kept = board.clone();
        kept.too_late = TooLate::Keep;
        assert!(late_rows(&kept, now).is_empty());
        assert_eq!(late[0].1, "1");
        // Stale data shows no leave states, so nothing reads too late.
        let mut stale = board.clone();
        stale.stale_at = now;
        assert!(late_rows(&stale, now).is_empty());
        let mut hidden: HashSet<RowId> = late.into_iter().collect();
        let lines: Vec<_> = without(&snapshot, &hidden).boards[0]
            .departures
            .iter()
            .map(|row| row.line.clone())
            .collect();
        assert_eq!(lines, ["2", "3", "4"]);
        prune(&mut hidden, &snapshot);
        assert_eq!(hidden.len(), 1);
        snapshot.boards[0].departures.remove(0);
        prune(&mut hidden, &snapshot);
        assert!(hidden.is_empty());
    }
}

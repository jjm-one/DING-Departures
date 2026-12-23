// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! The panel's refresh state machine: what is on the panel, when it last
//! refreshed, and what to do next. The panel service drives it in real time;
//! the web service's simulation drives it on a virtual clock.

use super::{
    CLEAN_INTERVAL, DATA_GRACE, LOOKAHEAD_MINUTES, MAX_PARTIALS, RED_LAG, REMOVAL_GRACE,
    ROTATION_LIMIT, RedChange, RowId, Situation, Step, board_frame, late_rows, plan, red_differs,
    red_sources, row_id,
    timing::{
        WITHIN_MINUTE_GAP, cooled_down, next_change, next_slot, pace, pace_change, poll_seconds,
    },
    without,
};
use crate::{
    config::Palette,
    model::{Snapshot, Time},
    panel::Model,
    render::{self, ListLayout},
};
use chrono::TimeDelta;
use std::{collections::HashSet, time::Duration};

/// How the panel is set up: the model, whether partial refresh is used, and
/// the shortest interval between refreshes in seconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Setup {
    /// The panel.
    pub model: Model,
    /// Partial refresh is available and switched on.
    pub partial: bool,
    /// Shortest interval between refreshes, in seconds.
    pub minimum: u64,
    /// Partial refreshes before a full one clears ghosting.
    pub max_partials: u8,
}

impl Setup {
    /// The panel's defaults: partial refresh where it has one, every minute
    /// at most with it and every three minutes without.
    pub fn new(model: Model) -> Self {
        let partial = model.partial();
        Self {
            model,
            partial,
            minimum: if partial {
                60
            } else {
                super::timing::FULL_MINIMUM
            },
            max_partials: MAX_PARTIALS,
        }
    }

    /// Seconds between refreshes of `board` at `now`: with partial refresh
    /// a fixed minute, so the clock, the departure times and the leave
    /// times are always current; without it the pace of the departures
    /// (one, 2:30 or five minutes), at least `minimum`.
    pub fn interval(self, board: &crate::model::Board, now: Time) -> u64 {
        if self.partial {
            self.minimum.max(60)
        } else {
            pace(board, now).max(self.minimum)
        }
    }
}

/// Time from `since` to `now`; zero if `since` lies ahead.
fn elapsed(since: Time, now: Time) -> Duration {
    (now - since).to_std().unwrap_or_default()
}

/// What the panel service remembers between refreshes to plan the next
/// one.
#[derive(Clone, Default)]
pub struct Planner {
    /// What is physically on the panel. It differs from the board while red
    /// or deferred rows wait for a full refresh.
    shown: Option<Vec<u8>>,
    last_full: Option<Time>,
    last_clean: Option<Time>,
    partials: u8,
    /// Stop and notice page shown; both change only with full refreshes.
    station: usize,
    page: u64,
    rotated: Option<Time>,
    /// Since when red has been missing from, or left over on, the panel.
    red_added: Option<Time>,
    red_left: Option<Time>,
    /// The data and frame of the last full refresh, and since when red from
    /// newer data has been waiting for a full refresh.
    basis: Option<(Snapshot, Vec<u8>)>,
    data_red: Option<Time>,
    /// Rows the panel leaves out because they read "too late".
    dropped: HashSet<RowId>,
    /// When the last refresh started.
    last_started: Option<Time>,
    /// When the panel last switched stops, and whether a stop was chosen
    /// (by the timer or a button) rather than the default.
    switched: Option<Time>,
    chosen: bool,
    /// A button asked for the next stop.
    pressed: bool,
    /// A full refresh was asked for by hand.
    forced: bool,
}

/// The next refresh: how, of what, and which stop and page it shows.
pub struct Decision {
    /// How to refresh, or to wait.
    pub step: Step,
    /// The frame for a full refresh; empty when unchanged.
    pub target: Vec<u8>,
    /// The data drawn: the snapshot without the dropped rows.
    pub data: Snapshot,
    /// Rows left out because they read "too late" (on stops that remove
    /// them), as in the browser.
    pub drop: HashSet<RowId>,
    /// The stop shown.
    pub view: usize,
    /// The notice page shown.
    pub page: u64,
    /// Whether this refresh turns to the next stop or page.
    pub rotate: bool,
    /// Whether it turns to another stop.
    pub switch: bool,
}

impl Planner {
    /// Plans the next refresh of `snapshot` at `now`.
    pub fn decide(
        &mut self,
        snapshot: &Snapshot,
        now: Time,
        palette: Palette,
        setup: Setup,
    ) -> Decision {
        let resolution = setup.model.resolution();
        let list: ListLayout = render::list_layout(resolution);
        // Rows that read "too late" go with whichever refresh comes next.
        let late: HashSet<RowId> = snapshot
            .boards
            .iter()
            .flat_map(|board| late_rows(board, now))
            .collect();
        let actual = without(snapshot, &late);
        let boards = actual.boards.len();
        // Without a timer or a press, the panel stays on the default stop.
        if !self.chosen && self.station != actual.default_board.min(boards - 1) {
            self.station = actual.default_board.min(boards - 1);
            self.page = 0;
            self.rotated = None;
        }
        // With sorting off, rows keep the places of the last full refresh
        // until the next one; with it on, a new order is shown at once.
        let kept = self
            .basis
            .as_ref()
            .filter(|_| !actual.panel.sort)
            .map(|(basis, _)| keep_order(&actual, basis));
        let reordered = actual.panel.sort
            && self.basis.as_ref().is_some_and(|(basis, _)| {
                let kept = keep_order(&actual, basis);
                kept.boards.iter().zip(&actual.boards).any(|(a, b)| {
                    a.departures
                        .iter()
                        .zip(&b.departures)
                        .any(|(x, y)| row_id(&a.id, x) != row_id(&b.id, y))
                })
            });
        let snapshot = kept.as_ref().unwrap_or(&actual);
        let draw = |view: usize, page: u64, at: Time| {
            board_frame(snapshot, view, page, at, resolution, palette, setup.partial)
        };
        let (mut view, mut page) = (self.station % boards, self.page);
        let mut target = draw(view, page, now);
        // Look ahead: red that will change soon (a countdown reaching its
        // last minutes, a row leaving) needs the next full refresh. Drawn
        // only when a decision needs it: most refreshes are partial ones.
        let ahead = std::cell::OnceCell::new();
        let first = (view, page, target.clone());
        let ahead = || {
            ahead.get_or_init(|| {
                let (view, page, _) = first;
                if setup.partial {
                    (1..=LOOKAHEAD_MINUTES)
                        .map(|minutes| draw(view, page, now + TimeDelta::minutes(minutes)))
                        .collect()
                } else {
                    Vec::new()
                }
            })
        };
        let red_soon = || ahead().iter().any(|later| red_differs(&first.2, later));
        let full_allowed = self
            .last_full
            .is_none_or(|last| cooled_down(elapsed(last, now)));
        // Stops and notice pages turn with a full refresh: on their own when
        // red is not about to change (or a page has stood too long), and
        // otherwise with the next full refresh made for other reasons.
        // A button press or the timer switch stops at once (the timer
        // waits for the panel's rest between full refreshes). Notice pages
        // turn on their own.
        let switch_now = boards > 1
            && self.shown.is_some()
            && (self.pressed
                || full_allowed
                    && snapshot.panel.switch_seconds.is_some_and(|seconds| {
                        self.switched.is_none_or(|last| {
                            elapsed(last, now) >= Duration::from_secs(u64::from(seconds))
                        })
                    }));
        let rotating = render::notice_page_count(&snapshot.boards[view].notices) > 1;
        let due = self.shown.is_some()
            && rotating
            && self
                .rotated
                .is_none_or(|last| cooled_down(elapsed(last, now)));
        let overdue = self
            .rotated
            .is_some_and(|last| elapsed(last, now) >= ROTATION_LIMIT);
        let mut rotate = switch_now || due && full_allowed && (overdue || !red_soon());
        let turn = |view: &mut usize, page: &mut u64| {
            if switch_now {
                *view = (self.station + 1) % boards;
                *page = 0;
            } else {
                *page = self.page + 1;
            }
        };
        if rotate {
            turn(&mut view, &mut page);
            target = draw(view, page, now);
        }
        // A full refresh asked for by hand, once the panel has rested.
        let forced = self.forced && full_allowed && self.shown.is_some();
        if self.shown.as_deref() == Some(target.as_slice()) && !switch_now && !forced {
            return Decision {
                step: Step::Wait,
                target: Vec::new(),
                data: snapshot.clone(),
                drop: late,
                view,
                page,
                rotate,
                switch: false,
            };
        }
        let (adds, removes) = self.shown.as_deref().map_or((false, false), |shown| {
            let change = RedChange::between(shown, &target, resolution, list);
            (change.added, change.removed.is_some())
        });
        let batch = adds
            && self.red_added.is_none()
            && ahead().first().is_some_and(|next| {
                RedChange::between(&target, next, resolution, list).urgent(list)
            });
        // Red waits for content: black changes go first as partial refreshes,
        // the red follows with a full refresh once nothing else is pending,
        // or after [`RED_LAG`].
        let red_waited = [self.red_added, self.red_left]
            .into_iter()
            .flatten()
            .min()
            .is_some_and(|since| elapsed(since, now) >= RED_LAG);
        let removal_overdue = self
            .red_left
            .is_some_and(|since| elapsed(since, now) >= REMOVAL_GRACE);
        let (time_urgent, data_urgent) =
            self.basis
                .as_ref()
                .filter(|_| !rotate)
                .map_or((false, false), |basis| {
                    red_sources(
                        basis,
                        &target,
                        view,
                        page,
                        now,
                        resolution,
                        palette,
                        list,
                        setup.partial,
                    )
                });
        let data_due = self
            .data_red
            .is_some_and(|since| elapsed(since, now) >= DATA_GRACE);
        let cleanup_due = self.partials >= setup.max_partials
            || self
                .last_full
                .is_some_and(|last| elapsed(last, now) >= CLEAN_INTERVAL);
        let situation = Situation {
            resolution,
            list,
            partial: setup.partial,
            full_allowed,
            cleanup_due,
            // Only asked for with a clean-up due (see [`plan`]).
            red_soon: cleanup_due && red_soon(),
            batch,
            red_waited,
            removal_overdue,
            data_wait: data_urgent && !data_due && !time_urgent && !reordered,
        };
        let since = |flag: bool, since: Option<Time>| flag.then(|| since.unwrap_or(now));
        self.data_red = since(data_urgent, self.data_red);
        self.red_added = since(adds, self.red_added);
        self.red_left = since(removes, self.red_left);
        let step = if rotate || forced {
            Step::Full
        } else {
            plan(self.shown.as_deref(), &target, situation)
        };
        if step == Step::Full && due && !rotate {
            rotate = true;
            turn(&mut view, &mut page);
            target = draw(view, page, now);
        }
        // A full refresh shows the true order.
        let snapshot = if step == Step::Full {
            &actual
        } else {
            snapshot
        };
        if step == Step::Full && kept.is_some() {
            target = board_frame(
                snapshot,
                view,
                page,
                now,
                resolution,
                palette,
                setup.partial,
            );
        }
        Decision {
            step,
            target,
            data: snapshot.clone(),
            drop: late,
            view,
            page,
            rotate,
            switch: switch_now,
        }
    }

    /// Whether the next full refresh should be the thorough one: after start
    /// and every hour, or always on panels without a fast one.
    pub fn clean(&self, model: Model, now: Time) -> bool {
        !model.fast()
            || self
                .last_clean
                .is_none_or(|last| elapsed(last, now) >= CLEAN_INTERVAL)
    }

    /// Remembers a refresh that `started` and succeeded; returns what it was.
    pub fn record(&mut self, decision: Decision, started: Time, clean: bool) -> String {
        self.last_started = Some(started);
        self.dropped = decision.drop;
        match decision.step {
            Step::Partial { frame, regions } => {
                self.partials += 1;
                self.shown = Some(frame);
                format!("Partial refresh ({} windows)", regions.len())
            }
            _ => {
                // Cooldowns count from the start of a refresh, so the next one
                // can start on the minute again.
                self.last_full = Some(started);
                if clean {
                    self.last_clean = Some(started);
                }
                self.partials = 0;
                self.forced = false;
                self.basis = Some((decision.data, decision.target.clone()));
                self.data_red = None;
                self.shown = Some(decision.target);
                if decision.rotate {
                    self.station = decision.view;
                    self.page = decision.page;
                }
                if decision.switch {
                    self.switched = Some(started);
                    self.chosen = true;
                    self.pressed = false;
                }
                if self.switched.is_none() {
                    self.switched = Some(started);
                }
                if decision.rotate || self.rotated.is_none() {
                    self.rotated = Some(started);
                }
                if clean {
                    "Full refresh"
                } else {
                    "Fast full refresh"
                }
                .to_owned()
            }
        }
    }
}

/// `snapshot` with each board's rows in the order of `basis` where both
/// have them; new rows keep their own places.
fn keep_order(snapshot: &Snapshot, basis: &Snapshot) -> Snapshot {
    let mut kept = snapshot.clone();
    for board in &mut kept.boards {
        let Some(before) = basis.boards.iter().find(|old| old.id == board.id) else {
            continue;
        };
        let place = |row: &crate::model::Departure| {
            before
                .departures
                .iter()
                .position(|old| row_id(&board.id, old) == row_id(&board.id, row))
        };
        let slots: Vec<usize> = (0..board.departures.len())
            .filter(|&index| place(&board.departures[index]).is_some())
            .collect();
        let mut known: Vec<_> = slots
            .iter()
            .map(|&index| board.departures[index].clone())
            .collect();
        known.sort_by_key(|row| place(row));
        for (slot, row) in slots.into_iter().zip(known) {
            board.departures[slot] = row;
        }
    }
    kept
}

impl Planner {
    /// Asks for the next stop: a button was pressed. The next plan switches,
    /// with a full refresh.
    pub fn press(&mut self) {
        self.pressed = true;
    }

    /// Asks for a full refresh of the current board, made as soon as the
    /// panel has rested since the last one.
    pub fn force_full(&mut self) {
        self.forced = true;
    }

    /// The panel was wiped white at `at`: it shows `frame` now, rested from
    /// then, and the board returns with the next full refresh allowed.
    pub fn cleared(&mut self, frame: Vec<u8>, at: Time) {
        self.shown = Some(frame);
        self.last_full = Some(at);
        self.last_clean = Some(at);
        self.partials = 0;
        self.basis = None;
        self.forced = true;
    }

    /// When the last thorough full refresh started.
    pub fn last_clean(&self) -> Option<Time> {
        self.last_clean
    }

    /// Whether a full refresh asked for by hand is waiting.
    pub fn forced(&self) -> bool {
        self.forced
    }

    /// Partial refreshes since the last full one.
    pub fn partials(&self) -> u8 {
        self.partials
    }

    /// A refresh before the next minute for what `snapshot` shows of stop
    /// `view` changing by itself (a countdown, a row leaving), as the
    /// browser shows it: with partial refresh only, [`WITHIN_MINUTE_GAP`]
    /// after the last refresh at the earliest, and not right before the
    /// minute, whose refresh brings it anyway.
    pub fn within_minute(
        &self,
        setup: Setup,
        snapshot: &Snapshot,
        view: usize,
        now: Time,
    ) -> Option<Time> {
        if !setup.partial {
            return None;
        }
        let change = next_change(snapshot.boards.get(view)?, now)?;
        let earliest = self
            .last_started
            .map_or(now, |last| last + WITHIN_MINUTE_GAP)
            .max(now);
        // On the next whole second after the change.
        let at = change.max(earliest);
        let at = Time::from_timestamp(at.timestamp() + 1, 0)?;
        let minute =
            Time::from_timestamp(now.timestamp() - now.timestamp().rem_euclid(60) + 60, 0)?;
        (at <= minute - WITHIN_MINUTE_GAP).then_some(at)
    }

    /// Rows the panel leaves out because they read "too late".
    pub fn dropped(&self) -> &HashSet<RowId> {
        &self.dropped
    }

    /// When the panel may make its next full refresh.
    pub fn full_allowed_at(&self) -> Option<Time> {
        self.last_full
            .map(|last| last + TimeDelta::seconds(super::timing::FULL_MINIMUM as i64 - 2))
    }

    /// What is physically on the panel, once it has been drawn.
    pub fn shown(&self) -> Option<&[u8]> {
        self.shown.as_deref()
    }

    /// `snapshot` as the panel shows it: without the rows dropped early.
    pub fn visible(&self, snapshot: &Snapshot) -> Snapshot {
        without(snapshot, &self.dropped)
    }

    /// When to plan again after a refresh that started at `started` and
    /// ended at `now`, if no new data arrives: at the next slot of the pace
    /// (every minute, 2:30 or 5 minutes), brought forward when the pace
    /// speeds up or red from new data has waited long enough. `shown` is
    /// the data drawn ([`Decision::data`]).
    pub fn next_wake(
        &self,
        setup: Setup,
        shown: &Snapshot,
        view: usize,
        started: Time,
        now: Time,
    ) -> Time {
        let board = &shown.boards[view];
        let interval = setup.interval(board, now);
        // With partial refresh every minute gets its refresh, however
        // recently one ran within the minute before.
        let mut wait = if setup.partial {
            poll_seconds(now)
        } else {
            next_slot(now, started, interval)
        };
        if let (Some(seconds), Some(last), true) = (
            shown.panel.switch_seconds,
            self.switched,
            shown.boards.len() > 1,
        ) {
            let due = last + TimeDelta::seconds(i64::from(seconds));
            wait = wait.min((due - now).num_seconds().max(0) as u64);
        }
        if let Some(change) = pace_change(board, now) {
            wait = wait.min((change - now).num_seconds().max(0) as u64 + 1);
        }
        if let Some(at) = self.within_minute(setup, shown, view, now) {
            wait = wait.min((at - now).num_seconds().max(0) as u64);
        }
        if let Some(since) = self.data_red {
            let left = DATA_GRACE.saturating_sub(elapsed(since, now)).as_secs();
            wait = wait.min(left + poll_seconds(now + TimeDelta::seconds(left as i64)));
        }
        now + TimeDelta::seconds(wait as i64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::refresh::sample;

    #[test]
    fn rows_that_are_too_late_leave_with_the_next_refresh() {
        let setup = Setup::new(Model::ColorV2);
        let now: Time = "2026-12-12T14:00:00Z".parse().unwrap();
        // Walking 5 minutes: line 1 (leave 13:57) is too late, line 2
        // (leave 14:00) reads RUN and turns too late at 14:01.
        let snapshot = sample(now, &[2, 5, 9, 12, 20]);
        let lines = |data: &Snapshot| -> Vec<String> {
            data.boards[0]
                .departures
                .iter()
                .map(|row| row.line.clone())
                .collect()
        };
        let mut panel = Planner::default();
        let first = panel.decide(&snapshot, now, Palette::Tricolor, setup);
        assert_eq!(first.step, Step::Full);
        assert_eq!(lines(&first.data), ["2", "3", "4", "5"]);
        assert_eq!(first.drop.len(), 1);
        panel.record(first, now, true);
        // A minute later line 2 is too late too: it goes with the partial
        // refresh, as in the browser.
        let later = now + TimeDelta::minutes(1);
        let next = panel.decide(&snapshot, later, Palette::Tricolor, setup);
        assert!(matches!(next.step, Step::Partial { .. }));
        assert_eq!(next.drop.len(), 2);
        assert_eq!(lines(&next.data), ["3", "4", "5"]);
        panel.record(next, later, false);
        // Rows leave the list of dropped ones once they leave the data.
        let gone = sample(now, &[9, 12, 20]);
        let after = panel.decide(&gone, later, Palette::Tricolor, setup);
        assert!(after.drop.is_empty());
    }

    #[test]
    fn changes_within_the_minute_get_their_own_refresh() {
        let setup = Setup::new(Model::ColorV2);
        let now: Time = "2026-12-12T14:00:01Z".parse().unwrap();
        // Leaving at 14:08:38: the countdown changes at :38 of every minute.
        let mut snapshot = sample(now, &[8]);
        snapshot.boards[0].departures[0].planned_at += TimeDelta::seconds(37);
        let mut panel = Planner::default();
        let first = panel.decide(&snapshot, now, Palette::Tricolor, setup);
        panel.record(first, now, true);
        let done = now + TimeDelta::seconds(20);
        let wake = panel.next_wake(setup, &snapshot, 0, now, done);
        assert_eq!(wake.format("%H:%M:%S").to_string(), "14:00:39");
        // That refresh does not push the next minute's out.
        let second = panel.decide(&snapshot, wake, Palette::Tricolor, setup);
        assert!(matches!(second.step, Step::Partial { .. }));
        panel.record(second, wake, true);
        let after = wake + TimeDelta::seconds(4);
        let next = panel.next_wake(setup, &snapshot, 0, wake, after);
        assert_eq!(next.format("%H:%M:%S").to_string(), "14:01:01");
        // Nothing right before the minute: its refresh brings the change.
        snapshot.boards[0].departures[0].planned_at += TimeDelta::seconds(12);
        assert!(panel.within_minute(setup, &snapshot, 0, after).is_none());
        // Without partial refresh only the pace counts.
        let full = Setup {
            partial: false,
            ..setup
        };
        assert!(panel.within_minute(full, &snapshot, 0, now).is_none());
    }

    #[test]
    fn the_next_wake_follows_the_pace() {
        // With partial refresh: every minute, whatever the departures.
        let partial = Setup::new(Model::ColorV2);
        let now: Time = "2026-12-12T14:00:01Z".parse().unwrap();
        let calm = sample(now, &[45]);
        let wake =
            Planner::default().next_wake(partial, &calm, 0, now, now + TimeDelta::seconds(20));
        assert_eq!(wake, now + TimeDelta::minutes(1));
        // Without it, the pace of the departures.
        let setup = Setup {
            partial: false,
            minimum: 60,
            ..partial
        };
        let now: Time = "2026-12-12T14:00:01Z".parse().unwrap();
        let planner = Planner::default();
        // Leaving in 5 minutes: the next minute.
        let soon = sample(now, &[10]);
        let wake = planner.next_wake(setup, &soon, 0, now, now + TimeDelta::seconds(20));
        assert_eq!(wake, now + TimeDelta::minutes(1));
        // Leaving in 40 minutes: five minutes, unless the pace speeds up
        // first (leaving within 25 minutes from 14:15).
        let calm = sample(now, &[45]);
        let wake = planner.next_wake(setup, &calm, 0, now, now + TimeDelta::seconds(20));
        assert_eq!(wake, now + TimeDelta::minutes(5));
    }

    /// Two stops: the sample and a copy with another ID.
    fn two_stops(now: Time) -> Snapshot {
        let mut snapshot = sample(now, &[8, 12, 20]);
        let mut other = snapshot.boards[0].clone();
        other.id = "de:08421:1008".into();
        other.name = "Hauptbahnhof".into();
        snapshot.boards.push(other);
        snapshot
    }

    fn step(panel: &mut Planner, snapshot: &Snapshot, at: Time) -> Decision {
        let setup = Setup::new(Model::ColorV2);
        panel.decide(snapshot, at, Palette::Tricolor, setup)
    }

    #[test]
    fn the_panel_stays_on_the_default_stop_unless_switched() {
        let now: Time = "2026-12-12T14:00:00Z".parse().unwrap();
        let mut snapshot = two_stops(now);
        snapshot.default_board = 1;
        let mut panel = Planner::default();
        let first = step(&mut panel, &snapshot, now);
        assert_eq!(first.view, 1);
        panel.record(first, now, true);
        // No timer, no button: still the default an hour later.
        let later = now + TimeDelta::hours(1);
        let decision = step(&mut panel, &snapshot, later);
        assert_eq!(decision.view, 1);
        assert!(!decision.switch);

        // A press switches at once, with a full refresh.
        panel.press();
        let pressed = step(&mut panel, &snapshot, later + TimeDelta::seconds(5));
        assert_eq!((pressed.view, pressed.switch), (0, true));
        assert_eq!(pressed.step, Step::Full);
        panel.record(pressed, later + TimeDelta::seconds(5), false);
        assert!(!step(&mut panel, &snapshot, later + TimeDelta::seconds(70)).switch);
    }

    #[test]
    fn a_full_refresh_asked_for_by_hand_waits_for_the_rest() {
        let now: Time = "2026-12-12T14:00:00Z".parse().unwrap();
        let snapshot = two_stops(now);
        let mut panel = Planner::default();
        let first = step(&mut panel, &snapshot, now);
        panel.record(first, now, true);
        // Nothing changed, but a full refresh was asked for: only after the
        // panel has rested.
        panel.force_full();
        let soon = now + TimeDelta::seconds(60);
        assert!(step(&mut panel, &snapshot, soon).step != Step::Full);
        assert!(panel.forced());
        assert_eq!(panel.full_allowed_at(), Some(now + TimeDelta::seconds(178)));
        let rested = now + TimeDelta::seconds(180);
        let forced = step(&mut panel, &snapshot, rested);
        assert_eq!((&forced.step, forced.view), (&Step::Full, 0));
        panel.record(forced, rested, true);
        assert!(!panel.forced());
    }

    #[test]
    fn a_timer_switches_stops() {
        let now: Time = "2026-12-12T14:00:00Z".parse().unwrap();
        let mut snapshot = two_stops(now);
        snapshot.panel.switch_seconds = Some(300);
        let mut panel = Planner::default();
        let first = step(&mut panel, &snapshot, now);
        assert_eq!(first.view, 0);
        panel.record(first, now, true);
        assert!(!step(&mut panel, &snapshot, now + TimeDelta::seconds(200)).switch);
        let due = step(&mut panel, &snapshot, now + TimeDelta::seconds(300));
        assert_eq!((due.view, due.switch, due.step), (1, true, Step::Full));
    }

    #[test]
    fn without_sorting_rows_keep_their_places_until_a_full_refresh() {
        let now: Time = "2026-12-12T14:00:00Z".parse().unwrap();
        let before = sample(now, &[8, 12, 20]);
        // Line 1 is delayed behind line 2: the true order is 2, 1, 3.
        let mut after = before.clone();
        after.boards[0].departures.swap(0, 1);
        let lines = |data: &Snapshot| -> Vec<String> {
            data.boards[0]
                .departures
                .iter()
                .map(|row| row.line.clone())
                .collect()
        };
        assert_eq!(lines(&keep_order(&after, &before)), ["1", "2", "3"]);
        // A new row keeps its own place.
        let mut more = after.clone();
        let mut new = more.boards[0].departures[2].clone();
        new.line = "9".into();
        more.boards[0].departures.insert(1, new);
        assert_eq!(lines(&keep_order(&more, &before)), ["1", "9", "2", "3"]);
    }
}

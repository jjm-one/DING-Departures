// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! Runs the panel service's planner on a virtual clock: which refreshes the
//! panel would make over the coming minutes, with the current data and no
//! new data arriving.

use super::{Planner, Setup, Step, timing::poll_seconds};
use crate::{
    config::Palette,
    model::{Snapshot, Time},
    panel::Region,
};
use chrono::TimeDelta;

/// How the panel refreshes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The thorough full refresh (hourly, and on panels without a fast one).
    Full,
    /// Waveshare's fast full refresh.
    Fast,
    /// Black-and-white windows only.
    Partial,
}

/// One refresh the panel would make.
#[derive(Clone, Debug)]
pub struct Event {
    /// When it starts.
    pub at: Time,
    /// How.
    pub kind: Kind,
    /// Typical duration on the panel, in seconds.
    pub seconds: f32,
    /// The windows of a partial refresh.
    pub regions: Vec<Region>,
    /// The panel's pixels afterwards.
    pub frame: Vec<u8>,
    /// The stop shown.
    pub view: usize,
    /// Rows this refresh leaves out because they now read "too late".
    pub dropped: usize,
}

/// The refreshes from `from` (as if the panel service started then) until
/// `until`, for `snapshot` without new data. The collector would keep the
/// data current, so it does not turn stale here.
pub fn simulate(
    snapshot: &Snapshot,
    setup: Setup,
    palette: Palette,
    from: Time,
    until: Time,
) -> Vec<Event> {
    run(
        Planner::default(),
        snapshot,
        setup,
        palette,
        from,
        until,
        |_| false,
    )
}

/// When the panel service, in the state of `planner`, would next make each
/// kind of refresh within `until`, for `snapshot` without new data: the
/// countdowns on the diagnostics page. Stops once every kind is known.
pub fn upcoming(
    planner: &Planner,
    snapshot: &Snapshot,
    setup: Setup,
    palette: Palette,
    from: Time,
    until: Time,
) -> [Option<Time>; 3] {
    let kinds = [Kind::Partial, Kind::Fast, Kind::Full];
    let events = run(
        planner.clone(),
        snapshot,
        setup,
        palette,
        from,
        until,
        |events| {
            kinds
                .iter()
                .all(|kind| events.iter().any(|event: &Event| event.kind == *kind))
        },
    );
    kinds.map(|kind| {
        events
            .iter()
            .find(|event| event.kind == kind)
            .map(|event| event.at)
    })
}

fn run(
    mut planner: Planner,
    snapshot: &Snapshot,
    setup: Setup,
    palette: Palette,
    from: Time,
    until: Time,
    done: impl Fn(&[Event]) -> bool,
) -> Vec<Event> {
    let mut snapshot = snapshot.clone();
    for board in &mut snapshot.boards {
        board.stale_at = board.stale_at.max(until + TimeDelta::hours(1));
    }
    let (full, partial) = setup.model.refresh_seconds();
    let fast = setup.model.fast_seconds().unwrap_or(full);
    let mut events = Vec::new();
    let mut now = from;
    while now < until && !snapshot.boards.is_empty() && !done(&events) {
        let decision = planner.decide(&snapshot, now, palette, setup);
        let (kind, seconds, regions, frame) = match &decision.step {
            Step::Wait => {
                let minute = now + TimeDelta::seconds(poll_seconds(now) as i64);
                let view = decision.view;
                now = planner
                    .within_minute(setup, &decision.data, view, now)
                    .map_or(minute, |at| at.min(minute))
                    .max(now + TimeDelta::seconds(1));
                continue;
            }
            Step::Partial { frame, regions } => (
                Kind::Partial,
                partial.unwrap_or(full),
                regions.clone(),
                frame.clone(),
            ),
            Step::Full if planner.clean(setup.model, now) => {
                (Kind::Full, full, Vec::new(), decision.target.clone())
            }
            Step::Full => (Kind::Fast, fast, Vec::new(), decision.target.clone()),
        };
        let (view, data) = (decision.view, decision.data.clone());
        events.push(Event {
            at: now,
            kind,
            seconds,
            regions,
            frame,
            view,
            dropped: decision.drop.difference(planner.dropped()).count(),
        });
        planner.record(decision, now, kind == Kind::Full);
        let done = now + TimeDelta::milliseconds((seconds * 1000.0) as i64);
        now = planner
            .next_wake(setup, &data, view, now, done)
            .max(now + TimeDelta::seconds(1));
    }
    events
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{panel::Model, refresh::sample};

    #[test]
    fn the_next_refresh_of_each_kind_is_known_ahead() {
        let now: Time = "2026-12-12T14:00:01Z".parse().unwrap();
        let snapshot = sample(now, &[9, 14, 35]);
        let setup = Setup::new(Model::ColorV2);
        let mut planner = Planner::default();
        let first = planner.decide(&snapshot, now, Palette::Tricolor, setup);
        planner.record(first, now, true);
        let [partial, fast, full] = upcoming(
            &planner,
            &snapshot,
            setup,
            Palette::Tricolor,
            now + TimeDelta::minutes(1),
            now + TimeDelta::hours(1),
        );
        // The next minute changes in black only; the red needs a fast full
        // refresh after the rest; the thorough one comes after an hour.
        assert_eq!(partial, Some(now + TimeDelta::minutes(1)));
        assert!(fast.is_some_and(|at| at >= now + TimeDelta::minutes(3)));
        assert!(full.is_none_or(|at| at >= now + TimeDelta::minutes(59)));
    }

    #[test]
    fn the_simulation_follows_the_planner() {
        let now: Time = "2026-12-12T14:00:01Z".parse().unwrap();
        // Leaving in 4, 9 and 30 minutes (five minutes' walk).
        let snapshot = sample(now, &[9, 14, 35]);
        let setup = Setup::new(Model::ColorV2);
        let events = simulate(
            &snapshot,
            setup,
            Palette::Tricolor,
            now,
            now + TimeDelta::minutes(20),
        );
        // It starts with the thorough full refresh, then mostly partial ones.
        assert_eq!(events[0].kind, Kind::Full);
        assert_eq!(events[0].at, now);
        assert!(events.iter().any(|event| event.kind == Kind::Partial));
        // Never two full refreshes within three minutes.
        let fulls: Vec<Time> = events
            .iter()
            .filter(|event| event.kind != Kind::Partial)
            .map(|event| event.at)
            .collect();
        assert!(
            fulls
                .windows(2)
                .all(|pair| pair[1] - pair[0] >= TimeDelta::seconds(178))
        );
        // Refreshes start on :01 after the first, at most once a minute.
        for pair in events.windows(2) {
            assert!(
                pair[1].at - pair[0].at >= TimeDelta::seconds(59),
                "{pair:?}"
            );
        }
        assert!(
            events
                .iter()
                .skip(1)
                .all(|event| event.at.timestamp() % 60 == 1)
        );

        // A panel without partial refresh only refreshes fully.
        let v1 = Setup::new(Model::ColorV1);
        let events = simulate(
            &snapshot,
            v1,
            Palette::Tricolor,
            now,
            now + TimeDelta::minutes(20),
        );
        assert!(events.iter().all(|event| event.kind == Kind::Full));
        assert!(events.len() >= 2);
    }

    /// The notice page in the panel's bottom rows of each refresh.
    fn pages(events: &[Event]) -> Vec<Vec<u8>> {
        let width = Model::ColorV2.resolution().width;
        events
            .iter()
            .map(|event| event.frame[width * 380..].to_vec())
            .collect()
    }

    #[test]
    fn notice_pages_turn_while_leaving_soon_with_few_full_refreshes() {
        use crate::model::Notice;
        let now: Time = "2026-12-12T14:00:01Z".parse().unwrap();
        // Leaving every few minutes: the panel refreshes every minute.
        let mut snapshot = sample(now, &[7, 9, 12, 14, 17, 19, 22, 24, 27, 30]);
        let setup = Setup::new(Model::ColorV2);
        let until = now + TimeDelta::minutes(20);
        let fulls = |events: &[Event]| events.iter().filter(|e| e.kind != Kind::Partial).count();
        let single = {
            snapshot.boards[0].notices = vec![Notice {
                title: "Aufzug".into(),
                body: "Außer Betrieb.".into(),
            }];
            simulate(&snapshot, setup, Palette::Tricolor, now, until)
        };
        // One page: nothing to turn, so it costs no full refreshes.
        let mut distinct = pages(&single);
        distinct.dedup();
        assert_eq!(distinct.len(), 1);
        snapshot.boards[0].notices = (1..=3)
            .map(|n| Notice {
                title: format!("Meldung {n}"),
                body: "Kurz.".into(),
            })
            .collect();
        let several = simulate(&snapshot, setup, Palette::Tricolor, now, until);
        // Three pages: all shown within 20 minutes, each for at most
        // ROTATION_LIMIT, and at most one more full refresh for each page
        // turned.
        let shown = pages(&several);
        let mut seen = shown.clone();
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), 3);
        let mut since = several[0].at;
        for (pair, event) in shown.windows(2).zip(&several[1..]) {
            if pair[0] != pair[1] {
                since = event.at;
            }
            assert!(
                event.at - since <= TimeDelta::seconds(360 + 60),
                "{:?}",
                event.at
            );
        }
        assert!(
            fulls(&several) <= fulls(&single) + 2,
            "{} vs {}",
            fulls(&several),
            fulls(&single)
        );
    }
}

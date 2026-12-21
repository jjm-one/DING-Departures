// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! The refresh planner: how to bring the panel from what it shows to what it
//! should show with partial refreshes where possible, keeping red.

use super::windows::windows;
use crate::{
    panel::Region,
    render::{ACCENT, BLACK, ListLayout, Resolution},
};

/// Partial windows per refresh; each costs one refresh cycle of its own
/// (about two seconds), so a minute's changes fit well within the minute.
pub const MAX_WINDOWS: usize = 16;

/// Changed areas looked for before they are split and the most important
/// ones chosen.
const SEARCH_WINDOWS: usize = 64;
/// Rows of one partial window at most: larger windows are split into
/// strips, the top ones first. Each window costs a controller cycle of its
/// own (about two seconds, whatever its size), so strips are tall: the
/// departure list fits in three.
pub const STRIP_ROWS: usize = 160;

/// `region` shrunk to the bytes and rows that differ between `before` and
/// `after`; `None` when nothing in it does.
pub fn tighten(region: Region, before: &[u8], after: &[u8], width: usize) -> Option<Region> {
    let mut bounds: Option<(usize, usize, usize, usize)> = None;
    for y in region.top..region.bottom {
        for left in (region.left..region.right).step_by(8) {
            let at = y * width + left;
            if before[at..at + 8] != after[at..at + 8] {
                bounds = Some(match bounds {
                    None => (left, y, left + 8, y + 1),
                    Some((l, t, r, _)) => (l.min(left), t, r.max(left + 8), y + 1),
                });
            }
        }
    }
    bounds.map(|(left, top, right, bottom)| Region {
        left,
        top,
        right,
        bottom,
    })
}

/// `regions` split into strips of at most [`STRIP_ROWS`] rows, top first:
/// the clock and the next departures before later rows.
pub fn strips(regions: &[Region]) -> Vec<Region> {
    let mut strips: Vec<Region> = regions
        .iter()
        .flat_map(|region| {
            (region.top..region.bottom)
                .step_by(STRIP_ROWS)
                .map(move |top| Region {
                    top,
                    bottom: (top + STRIP_ROWS).min(region.bottom),
                    ..*region
                })
        })
        .collect();
    strips.sort_by_key(|region| (region.top, region.left));
    strips
}

/// How the next refresh brings the panel closer to the board.
#[derive(Debug, PartialEq)]
pub enum Step {
    /// Nothing the panel may do now.
    Wait,
    /// Refresh the whole panel.
    Full,
    /// Change these black-and-white windows to `frame`.
    Partial {
        /// The frame to show.
        frame: Vec<u8>,
        /// The windows that change.
        regions: Vec<Region>,
    },
}

/// How red differs between what the panel shows and what it should show.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RedChange {
    /// Red to draw where there is none.
    pub added: bool,
    /// Red on the panel that should go, and the rows it spans.
    pub removed: Option<(usize, usize)>,
    /// Rows of the departure list moved or changed beyond the "leave in"
    /// column (departures leaving, delays changing).
    pub moved: bool,
}

impl RedChange {
    /// Compares the panel (`shown`) with the board to show (`target`).
    pub fn between(shown: &[u8], target: &[u8], resolution: Resolution, list: ListLayout) -> Self {
        let width = resolution.width;
        let mut change = Self::default();
        let (mut top, mut bottom) = (usize::MAX, 0);
        for (index, (&old, &new)) in shown.iter().zip(target).enumerate() {
            if old == new {
                continue;
            }
            let (x, y) = (index % width, index / width);
            change.added |= new == ACCENT;
            if old == ACCENT {
                top = top.min(y);
                bottom = bottom.max(y);
            }
            change.moved |= y >= list.top && x < list.walk_left;
        }
        change.removed = (top <= bottom).then_some((top, bottom));
        change
    }

    /// Needs a full refresh soon: new red, or red that goes away where the
    /// rest cannot update without it (moving rows, the header). Red that
    /// only goes away in the "leave in" column (a row turning "too late")
    /// can wait for a full refresh that happens anyway.
    pub fn urgent(self, list: ListLayout) -> bool {
        self.added
            || self
                .removed
                .is_some_and(|(top, _)| self.moved || top < list.top)
    }
}

/// What the planner knows besides the two frames.
#[derive(Clone, Copy)]
pub struct Situation {
    /// Panel size.
    pub resolution: Resolution,
    /// Where the departure list sits.
    pub list: ListLayout,
    /// The panel has partial refresh and it is switched on.
    pub partial: bool,
    /// The full-refresh cooldown has passed.
    pub full_allowed: bool,
    /// Ghosting is due for a clean-up by a full refresh.
    pub cleanup_due: bool,
    /// Red on the board will change within the next minutes.
    pub red_soon: bool,
    /// Another urgent red change comes next minute, and the red to add now
    /// has not waited yet: one full refresh can show both.
    pub batch: bool,
    /// A red change has waited [`RED_LAG`](super::RED_LAG) for content to go
    /// first.
    pub red_waited: bool,
    /// Red that went away has waited long enough for a full refresh.
    pub removal_overdue: bool,
    /// The red changes come from new data and may still wait for a full
    /// refresh that happens anyway ([`DATA_GRACE`](super::DATA_GRACE)).
    pub data_wait: bool,
}

/// Plans the refresh from `shown` (on the panel) towards `target` with as
/// few full refreshes as possible, keeping red:
///
/// - Black-and-white changes are partial refreshes (about 1.5 s) in windows
///   clear of red, so red elsewhere stays. Large changes too.
/// - Urgent red changes (see [`RedChange::urgent`]) take a full refresh once
///   the black-and-white changes are on the panel (or after
///   [`RED_LAG`](super::RED_LAG)), unless another one follows next minute:
///   then both share one.
/// - Red that only goes away in the "leave in" column waits for a full
///   refresh that happens anyway, at most [`REMOVAL_GRACE`](super::REMOVAL_GRACE); so does red
///   that new data brings, at most [`DATA_GRACE`](super::DATA_GRACE).
/// - Until a full refresh, new red is drawn black and red that goes away
///   stays while the black around it updates. Rows that move update too:
///   only their red marks (the bars of urgent rows) stay behind until the
///   full refresh.
/// - A clean-up of ghosting waits for the next red change when one is
///   coming, so one full refresh does both.
pub fn plan(shown: Option<&[u8]>, target: &[u8], situation: Situation) -> Step {
    let Situation {
        resolution,
        list,
        partial,
        full_allowed,
        cleanup_due,
        red_soon,
        batch,
        red_waited,
        removal_overdue,
        data_wait,
    } = situation;
    let full = if full_allowed { Step::Full } else { Step::Wait };
    let Some(shown) = shown else { return full };
    if shown == target {
        return Step::Wait;
    }
    if !partial {
        return full;
    }
    let change = RedChange::between(shown, target, resolution, list);
    let urgent = change.urgent(list) && !data_wait;
    if full_allowed
        && ((urgent && red_waited && !(batch && !change.moved))
            || (cleanup_due && !red_soon)
            || (change.removed.is_some() && removal_overdue))
    {
        return Step::Full;
    }
    // Red on the panel stays until a full refresh, with the byte it is in
    // (partial windows go by whole bytes); everything black and white around
    // it updates, moved rows included, so the content is always current and
    // only the red marks lag. New red is drawn black until then.
    let width = resolution.width;
    let stays = |index: usize| {
        let byte = index - index % width % 8;
        shown[byte..byte + 8].contains(&ACCENT)
    };
    let staged: Vec<u8> = shown
        .iter()
        .zip(target)
        .enumerate()
        .map(|(index, (&old, &new))| match () {
            () if stays(index) => old,
            () if new == ACCENT => BLACK,
            () => new,
        })
        .collect();
    match windows(shown, &staged, resolution, SEARCH_WINDOWS) {
        // Only colours or deferred rows are missing: a full refresh when one
        // is needed, otherwise nothing.
        Some(regions) if regions.is_empty() => {
            if urgent || removal_overdue {
                full
            } else {
                Step::Wait
            }
        }
        // Small strips, the most important first; what does not fit this
        // minute follows in the next.
        Some(regions) => {
            // Each strip only as wide and tall as its changes: less to send
            // and to drive, and strips without changes go.
            let width = resolution.width;
            let regions: Vec<Region> = strips(&regions)
                .into_iter()
                .filter_map(|region| tighten(region, shown, &staged, width))
                .take(MAX_WINDOWS)
                .collect();
            let mut frame = shown.to_vec();
            for region in &regions {
                for y in region.top..region.bottom {
                    let row = y * width;
                    frame[row + region.left..row + region.right]
                        .copy_from_slice(&staged[row + region.left..row + region.right]);
                }
            }
            Step::Partial { frame, regions }
        }
        None => full,
    }
}

/// Whether red differs between two frames.
pub fn red_differs(a: &[u8], b: &[u8]) -> bool {
    a.iter()
        .zip(b)
        .any(|(&x, &y)| (x == ACCENT) != (y == ACCENT))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::{self, WHITE};

    const PANEL: Resolution = Resolution {
        width: 800,
        height: 480,
    };

    const W: usize = 800;

    fn situation(full_allowed: bool) -> Situation {
        Situation {
            resolution: PANEL,
            list: render::list_layout(PANEL),
            partial: true,
            full_allowed,
            cleanup_due: false,
            red_soon: false,
            batch: false,
            red_waited: true,
            removal_overdue: false,
            data_wait: false,
        }
    }

    /// A board with the clock in the header, a red delay in the second row
    /// and a red outline in the "leave in" column of the third.
    fn board() -> Vec<u8> {
        let mut pixels = vec![WHITE; PANEL.pixels()];
        pixels[20 * W + 700] = BLACK;
        pixels[180 * W + 560] = ACCENT;
        // The outline's top and bottom edge, the countdown between them.
        pixels[240 * W + 670] = ACCENT;
        pixels[270 * W + 670] = ACCENT;
        pixels
    }

    #[test]
    fn black_changes_go_partial_around_red() {
        let shown = board();
        let mut target = shown.clone();
        target[20 * W + 708] = BLACK; // the clock ticks
        target[255 * W + 700] = BLACK; // the countdown inside the outline
        let Step::Partial { frame, regions } = plan(Some(&shown), &target, situation(true)) else {
            panic!("expected a partial refresh");
        };
        assert_eq!(frame, target);
        // The changes become strips, and strips shrink to their changes:
        // the clock digit and the countdown digit, a byte and a row each.
        assert_eq!(
            regions,
            [
                Region {
                    left: 704,
                    right: 712,
                    top: 20,
                    bottom: 21
                },
                Region {
                    left: 696,
                    right: 704,
                    top: 255,
                    bottom: 256
                },
            ]
        );
        // Without partial refresh the same change waits for a full one.
        let full_only = Situation {
            partial: false,
            ..situation(true)
        };
        assert_eq!(plan(Some(&shown), &target, full_only), Step::Full);
        assert_eq!(plan(Some(&shown), &shown, situation(true)), Step::Wait);
        assert_eq!(plan(None, &shown, situation(true)), Step::Full);
    }

    #[test]
    fn red_changes_take_the_next_full_refresh() {
        let shown = board();
        let mut target = shown.clone();
        target[300 * W + 700] = ACCENT; // an outline appears
        assert_eq!(plan(Some(&shown), &target, situation(true)), Step::Full);
        // During the cooldown it is drawn black, so the row is current.
        let Step::Partial { frame, .. } = plan(Some(&shown), &target, situation(false)) else {
            panic!("expected a partial refresh");
        };
        assert_eq!(frame[300 * W + 700], BLACK);
        // Then only the colour is missing: the next full refresh adds it.
        assert_eq!(plan(Some(&frame), &target, situation(false)), Step::Wait);
        assert_eq!(plan(Some(&frame), &target, situation(true)), Step::Full);
    }

    #[test]
    fn red_that_leaves_waits_but_the_rest_updates() {
        let shown = board();
        // The outline in the third row goes (that row is late now) while
        // another row's countdown and the clock change.
        let mut target = shown.clone();
        target[240 * W + 670] = WHITE;
        target[270 * W + 670] = WHITE;
        target[255 * W + 700] = BLACK;
        target[350 * W + 700] = BLACK;
        target[20 * W + 708] = BLACK;
        let Step::Partial { frame, .. } = plan(Some(&shown), &target, situation(false)) else {
            panic!("expected a partial refresh");
        };
        assert_eq!(frame[240 * W + 670], ACCENT, "the outline waits");
        assert_eq!(frame[255 * W + 700], BLACK, "what is inside it updates");
        assert_eq!(frame[350 * W + 700], BLACK, "other rows update");
        assert_eq!(frame[20 * W + 708], BLACK, "the clock too");

        // When rows move, they update too; only the red stays behind.
        target[300 * W + 200] = BLACK;
        let Step::Partial { frame, .. } = plan(Some(&shown), &target, situation(false)) else {
            panic!("expected a partial refresh");
        };
        assert_eq!(frame[350 * W + 700], BLACK);
        assert_eq!(frame[300 * W + 200], BLACK);
        assert_eq!(frame[20 * W + 708], BLACK);
        assert_eq!(frame[240 * W + 670], ACCENT);
    }

    #[test]
    fn a_row_turning_late_needs_no_full_refresh_of_its_own() {
        let shown = board();
        // The outline goes, "too late" appears inside it, the clock ticks.
        let mut target = shown.clone();
        target[240 * W + 670] = WHITE;
        target[270 * W + 670] = WHITE;
        target[255 * W + 700] = BLACK;
        target[20 * W + 708] = BLACK;
        let Step::Partial { frame, .. } = plan(Some(&shown), &target, situation(true)) else {
            panic!("a full refresh is allowed but not needed");
        };
        assert_eq!(frame[240 * W + 670], ACCENT);
        // With only the red left over, nothing happens until it is overdue.
        assert_eq!(plan(Some(&frame), &target, situation(true)), Step::Wait);
        let overdue = Situation {
            removal_overdue: true,
            ..situation(true)
        };
        assert_eq!(plan(Some(&frame), &target, overdue), Step::Full);
        // Or until a full refresh happens anyway: here the ghosting clean-up.
        let cleanup = Situation {
            cleanup_due: true,
            ..situation(true)
        };
        assert_eq!(plan(Some(&frame), &target, cleanup), Step::Full);
    }

    #[test]
    fn red_due_next_minute_shares_one_full_refresh() {
        let shown = board();
        let mut target = shown.clone();
        target[300 * W + 670] = ACCENT; // an outline appears now
        target[305 * W + 700] = BLACK;
        let batch = Situation {
            batch: true,
            ..situation(true)
        };
        let Step::Partial { frame, .. } = plan(Some(&shown), &target, batch) else {
            panic!("the full refresh should wait a minute for the next red");
        };
        assert_eq!(frame[300 * W + 670], BLACK, "drawn black for that minute");
        // Moving rows never wait.
        target[180 * W + 560] = WHITE;
        target[180 * W + 200] = BLACK;
        assert_eq!(plan(Some(&shown), &target, batch), Step::Full);
    }

    #[test]
    fn red_from_new_data_waits_for_a_full_refresh_that_happens_anyway() {
        let shown = board();
        // New data: a delay appears in red; the clock ticks.
        let mut target = shown.clone();
        target[350 * W + 560] = ACCENT;
        target[20 * W + 708] = BLACK;
        let waiting = Situation {
            data_wait: true,
            ..situation(true)
        };
        let Step::Partial { frame, .. } = plan(Some(&shown), &target, waiting) else {
            panic!("a full refresh is allowed but the data's red may wait");
        };
        assert_eq!(
            frame[350 * W + 560],
            BLACK,
            "the delay shows at once, in black"
        );
        assert_eq!(frame[20 * W + 708], BLACK);
        // Only its colour missing: nothing until the wait is over.
        assert_eq!(plan(Some(&frame), &target, waiting), Step::Wait);
        assert_eq!(plan(Some(&frame), &target, situation(true)), Step::Full);
        // A ghosting clean-up, a full refresh anyway, takes it along.
        let cleanup = Situation {
            cleanup_due: true,
            ..waiting
        };
        assert_eq!(plan(Some(&frame), &target, cleanup), Step::Full);
    }

    #[test]
    fn large_black_changes_stay_partial() {
        let shown = vec![WHITE; PANEL.pixels()];
        let mut target = shown.clone();
        for y in 100..470 {
            target[y * W + 10] = BLACK;
            target[y * W + 790] = BLACK;
        }
        assert!(matches!(
            plan(Some(&shown), &target, situation(true)),
            Step::Partial { .. }
        ));
    }

    #[test]
    fn a_clean_up_waits_for_the_next_red_change() {
        let shown = board();
        let mut target = shown.clone();
        target[20 * W + 708] = BLACK;
        let due = Situation {
            cleanup_due: true,
            ..situation(true)
        };
        assert_eq!(plan(Some(&shown), &target, due), Step::Full);
        let coming = Situation {
            red_soon: true,
            ..due
        };
        assert!(matches!(
            plan(Some(&shown), &target, coming),
            Step::Partial { .. }
        ));
        assert!(red_differs(&shown, &vec![WHITE; PANEL.pixels()]));
        assert!(!red_differs(&shown, &target));
    }
}

#[cfg(test)]
mod strip_tests {
    use super::*;

    #[test]
    fn large_windows_become_strips_and_the_top_comes_first() {
        let tall = Region {
            left: 0,
            right: 800,
            top: 100,
            bottom: 430,
        };
        let header = Region {
            left: 640,
            right: 784,
            top: 10,
            bottom: 40,
        };
        let parts = strips(&[tall, header]);
        assert_eq!(parts[0], header);
        let rows: Vec<(usize, usize)> = parts[1..].iter().map(|r| (r.top, r.bottom)).collect();
        assert_eq!(rows, [(100, 260), (260, 420), (420, 430)]);
    }

    #[test]
    fn strips_shrink_to_their_changes() {
        let width = 800;
        let before = vec![crate::render::WHITE; width * 100];
        let mut after = before.clone();
        after[10 * width + 403] = crate::render::BLACK;
        after[30 * width + 420] = crate::render::BLACK;
        let strip = Region {
            left: 0,
            right: 800,
            top: 0,
            bottom: 48,
        };
        assert_eq!(
            tighten(strip, &before, &after, width),
            Some(Region {
                left: 400,
                right: 424,
                top: 10,
                bottom: 31
            })
        );
        let empty = Region {
            left: 0,
            right: 800,
            top: 48,
            bottom: 96,
        };
        assert_eq!(tighten(empty, &before, &after, width), None);
    }
}

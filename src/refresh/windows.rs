// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! Partial-refresh windows: byte-aligned rectangles around changed pixels
//! that stay clear of the accent ink.

use crate::{
    panel::Region,
    render::{ACCENT, Resolution},
};

/// Byte-aligned windows covering every pixel that differs between `before`
/// and `after`, none containing the accent ink in either, so each can be
/// changed with a black-and-white partial refresh while red or grey
/// elsewhere stays untouched. Nearby changes share a window, and windows are
/// merged wherever that stays clear of accent ink, since each costs one
/// refresh cycle; changes with red between them stay apart. `None` when a
/// changed byte holds accent ink or more than `limit` windows would be
/// needed; empty when nothing changed.
pub fn windows(
    before: &[u8],
    after: &[u8],
    resolution: Resolution,
    limit: usize,
) -> Option<Vec<Region>> {
    /// Unchanged rows that still join two changes into one window.
    const GAP: usize = 6;
    let (width, height) = (resolution.width, resolution.height);
    if before.len() != resolution.pixels() || after.len() != before.len() {
        return None;
    }
    let bytes = width / 8;
    // Summed-area table of byte cells holding accent ink, so whether a
    // window is clean takes four lookups.
    let stride = bytes + 1;
    let mut accent = vec![0u32; stride * (height + 1)];
    // Boxes in byte columns × rows, ends exclusive: [left, top, right, bottom].
    let mut boxes: Vec<[usize; 4]> = Vec::new();
    let mut active: Vec<usize> = Vec::new();
    for y in 0..height {
        let mut runs: Vec<(usize, usize)> = Vec::new();
        for column in 0..bytes {
            let at = y * width + column * 8;
            let (old, new) = (&before[at..at + 8], &after[at..at + 8]);
            let inked = u32::from(old.contains(&ACCENT) || new.contains(&ACCENT));
            accent[(y + 1) * stride + column + 1] =
                inked + accent[y * stride + column + 1] + accent[(y + 1) * stride + column]
                    - accent[y * stride + column];
            if old != new {
                match runs.last_mut() {
                    // Changes a byte apart belong together.
                    Some(run) if column <= run.1 + 1 => run.1 = column + 1,
                    _ => runs.push((column, column + 1)),
                }
            }
        }
        active.retain(|&index| boxes[index][3] + GAP >= y);
        // Whether a box up to this row holds no accent ink.
        let clean_so_far = |[left, top, right, bottom]: [usize; 4]| {
            accent[bottom * stride + right] + accent[top * stride + left]
                == accent[top * stride + right] + accent[bottom * stride + left]
        };
        for (left, right) in runs {
            let mut merged = [left, y, right, y + 1];
            let mut keep = Vec::with_capacity(active.len() + 1);
            for &index in &active {
                let other = boxes[index];
                // Changes join only where the joint box stays clear of red,
                // so red between two lines of changes splits them.
                if other[0] <= right + 1
                    && left <= other[2] + 1
                    && clean_so_far(union(merged, other))
                {
                    merged = union(merged, other);
                    boxes[index] = [0; 4];
                } else {
                    keep.push(index);
                }
            }
            boxes.push(merged);
            keep.push(boxes.len() - 1);
            active = keep;
        }
    }
    boxes.retain(|bounds| bounds[2] > bounds[0]);
    let clean = |[left, top, right, bottom]: [usize; 4]| {
        accent[bottom * stride + right] + accent[top * stride + left]
            == accent[top * stride + right] + accent[bottom * stride + left]
    };
    if !boxes.iter().all(|&bounds| clean(bounds)) {
        return None;
    }
    // Merge the pair that adds the least area while staying clean, until no
    // pair can be merged.
    let area = |[left, top, right, bottom]: [usize; 4]| (right - left) * (bottom - top);
    loop {
        let mut best: Option<(usize, usize, usize)> = None;
        for i in 0..boxes.len() {
            for j in i + 1..boxes.len() {
                let joined = union(boxes[i], boxes[j]);
                let cost = area(joined).saturating_sub(area(boxes[i]) + area(boxes[j]));
                if best.is_none_or(|(_, _, least)| cost < least) && clean(joined) {
                    best = Some((i, j, cost));
                }
            }
        }
        let Some((i, j, _)) = best else { break };
        boxes[i] = union(boxes[i], boxes[j]);
        boxes.swap_remove(j);
    }
    (boxes.len() <= limit).then(|| {
        boxes
            .into_iter()
            .map(|[left, top, right, bottom]| Region {
                left: left * 8,
                top,
                right: right * 8,
                bottom,
            })
            .collect()
    })
}

fn union(a: [usize; 4], b: [usize; 4]) -> [usize; 4] {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        panel::Model,
        render::{BLACK, WHITE},
    };

    #[test]
    fn windows_join_nearby_changes_and_avoid_accent_ink() {
        let resolution = Model::ColorV2.resolution();
        let width = resolution.width;
        let old = vec![WHITE; resolution.pixels()];
        assert_eq!(windows(&old, &old, resolution, 4), Some(Vec::new()));

        // Two digits of a clock, a few pixels apart, share one window.
        let mut new = old.clone();
        new[20 * width + 700] = BLACK;
        new[24 * width + 730] = BLACK;
        let joined = windows(&old, &new, resolution, 4).unwrap();
        assert_eq!(
            joined,
            [Region {
                left: 696,
                top: 20,
                right: 736,
                bottom: 25
            }]
        );

        // Changes far apart are merged too, as long as no red is in between.
        new[400 * width + 40] = BLACK;
        assert_eq!(windows(&old, &new, resolution, 4).unwrap().len(), 1);
        let mut red = old.clone();
        red[200 * width + 400] = ACCENT;
        let mut red_new = new.clone();
        red_new[200 * width + 400] = ACCENT;
        assert_eq!(windows(&red, &red_new, resolution, 4).unwrap().len(), 2);
        assert_eq!(windows(&red, &red_new, resolution, 1), None);

        // A change in a byte that holds red cannot be a partial refresh.
        let mut touching = red_new.clone();
        touching[200 * width + 401] = BLACK;
        assert_eq!(windows(&red, &touching, resolution, 4), None);
        // Nor can red itself change.
        let mut recolored = red.clone();
        recolored[200 * width + 400] = BLACK;
        assert_eq!(windows(&red, &recolored, resolution, 4), None);
    }
}

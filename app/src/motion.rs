// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! Planning the board's animations from the renderer's layouts: departed
//! rows fade out to the left, the rows below slide up, new rows fade in from
//! below, changed values cross-fade; urgent rows glow red and rows that are
//! too late turn grey, the figure in each "leave" cell sits, walks (faster
//! as leaving nears) or runs, and the live signal sends.

use ding_departures::render::{Gait, Layout, Urgency};
use std::f64::consts::{PI, TAU};

/// Length of a transition between two frames, in milliseconds.
pub const TRANSITION_MS: f64 = 720.0;

/// Smooth start and end.
pub fn ease(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
    }
}

/// Progress within the part of a transition from `start` to `end` (0–1).
pub fn phase(t: f64, start: f64, end: f64) -> f64 {
    ease(((t - start) / (end - start)).clamp(0.0, 1.0))
}

/// What a row does during a transition.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Motion {
    /// In both frames at `from` and `to` (layout units); the frames differ
    /// in place, so the row moves and its content cross-fades.
    Stay {
        /// Index in the old layout.
        old: usize,
        /// Index in the new layout.
        new: usize,
    },
    /// Only in the new frame.
    Enter {
        /// Index in the new layout.
        new: usize,
    },
    /// Only in the old frame: the departure has gone.
    Leave {
        /// Index in the old layout.
        old: usize,
    },
}

/// Pairs the rows of two frames by departure.
pub fn plan(old: &Layout, new: &Layout) -> Vec<Motion> {
    let mut motions = Vec::new();
    for (index, row) in old.rows.iter().enumerate() {
        match new.rows.iter().position(|other| other.key == row.key) {
            Some(new) => motions.push(Motion::Stay { old: index, new }),
            None => motions.push(Motion::Leave { old: index }),
        }
    }
    for (index, row) in new.rows.iter().enumerate() {
        if !old.rows.iter().any(|other| other.key == row.key) {
            motions.push(Motion::Enter { new: index });
        }
    }
    motions
}

/// Where a staying row is at `t`, between its old and new top.
pub fn slide(from: f32, to: f32, t: f64) -> f32 {
    from + (to - from) * phase(t, 0.15, 1.0) as f32
}

/// The opacity of a leaving row at `t`: gone by the middle, so the rows
/// below can take its place.
pub fn leaving(t: f64) -> f64 {
    1.0 - phase(t, 0.0, 0.5)
}

/// The opacity of an entering row at `t`: after the others have moved.
pub fn entering(t: f64) -> f64 {
    phase(t, 0.45, 1.0)
}

/// The bars of the live signal pictogram on its unit square (left, top,
/// right, bottom), as Material Symbols draws them.
pub const BARS: [(f64, f64, f64, f64); 3] = [
    (0.2083, 0.5833, 0.3125, 0.8333),
    (0.4688, 0.3750, 0.5729, 0.8333),
    (0.7292, 0.1667, 0.8333, 0.8333),
];

/// How strongly each signal bar shows at `time_ms` (0.25–1): a wave runs
/// from the shortest bar to the tallest, as if sending.
pub fn bars(time_ms: f64) -> [f64; 3] {
    const PERIOD: f64 = 1800.0;
    let t = time_ms.rem_euclid(PERIOD) / PERIOD;
    std::array::from_fn(|index| {
        let phase = (t - index as f64 * 0.16).rem_euclid(1.0);
        0.25 + 0.75 * (0.5 + 0.5 * (TAU * phase).cos())
    })
}

/// A stick figure on the unit square of a pictogram (y down), drawn with
/// round strokes `width` wide.
#[derive(Clone, Debug, PartialEq)]
pub struct Figure {
    /// Head centre and radius.
    pub head: (f64, f64, f64),
    /// Polylines: the torso, then each leg and arm (far side first).
    pub limbs: Vec<Vec<(f64, f64)>>,
    /// Stroke width.
    pub width: f64,
    /// A seat under a seated figure, drawn thinner.
    pub seat: Vec<Vec<(f64, f64)>>,
}

/// How a gait moves: cycle length, lean and joint ranges (radians).
struct Stride {
    period: f64,
    lean: f64,
    thigh: f64,
    knee: f64,
    arm: f64,
    elbow: f64,
    bob: f64,
}

fn stride(gait: Gait) -> Stride {
    let degrees = |value: f64| value * PI / 180.0;
    match gait {
        // From an easy stroll ten minutes before leaving to a quick walk at
        // one minute: shorter cycles, longer strides, more lean.
        Gait::Walk(minutes) => {
            let pace = f64::from(10 - minutes.clamp(1, 10)) / 9.0;
            Stride {
                period: 1500.0 - 640.0 * pace,
                lean: degrees(3.0 + 5.0 * pace),
                thigh: degrees(20.0 + 8.0 * pace),
                knee: degrees(32.0 + 10.0 * pace),
                arm: degrees(20.0 + 12.0 * pace),
                elbow: degrees(12.0 + 12.0 * pace),
                bob: 0.01 + 0.004 * pace,
            }
        }
        Gait::Sit => unreachable!("seated figures have no stride"),
        Gait::Hurry => Stride {
            period: 760.0,
            lean: degrees(10.0),
            thigh: degrees(30.0),
            knee: degrees(48.0),
            arm: degrees(36.0),
            elbow: degrees(40.0),
            bob: 0.016,
        },
        Gait::Run => Stride {
            period: 520.0,
            lean: degrees(17.0),
            thigh: degrees(40.0),
            knee: degrees(90.0),
            arm: degrees(50.0),
            elbow: degrees(88.0),
            bob: 0.03,
        },
    }
}

/// Seated on a chair, swinging the lower leg now and then.
fn seated(time_ms: f64) -> Figure {
    const PERIOD: f64 = 2800.0;
    let t = time_ms.rem_euclid(PERIOD) / PERIOD;
    // A slow swing, resting half the time.
    let swing = (PI / 9.0) * (TAU * t).sin().max(0.0);
    let hip = (0.36, 0.6);
    let shoulder = (0.40, 0.32);
    let knee = (0.64, 0.6);
    let ankle = (knee.0 + 0.27 * swing.sin(), knee.1 + 0.27 * swing.cos());
    let elbow = (0.47, 0.47);
    Figure {
        head: (0.43, 0.17, 0.095),
        limbs: vec![
            vec![hip, shoulder],
            vec![hip, knee, ankle],
            vec![shoulder, elbow, (0.62, 0.52)],
        ],
        width: 0.12,
        seat: vec![
            vec![(0.2, 0.3), (0.24, 0.72), (0.62, 0.72)],
            vec![(0.24, 0.72), (0.24, 0.92)],
            vec![(0.58, 0.72), (0.58, 0.92)],
        ],
    }
}

/// The figure for `gait` at `time_ms`, facing right like the pictograms.
pub fn figure(gait: Gait, time_ms: f64) -> Figure {
    if gait == Gait::Sit {
        return seated(time_ms);
    }
    let stride = stride(gait);
    let phase = TAU * time_ms.rem_euclid(stride.period) / stride.period;
    // Points along an angle from straight down (positive: forward).
    let along = |(x, y): (f64, f64), angle: f64, length: f64| {
        (x + length * angle.sin(), y + length * angle.cos())
    };
    let hip = (0.47, 0.52 - stride.bob * (2.0 * phase).cos().abs());
    let shoulder = (
        hip.0 + 0.25 * stride.lean.sin(),
        hip.1 - 0.25 * stride.lean.cos(),
    );
    let head = (
        shoulder.0 + 0.15 * stride.lean.sin() + 0.02,
        shoulder.1 - 0.15 * stride.lean.cos(),
        0.095,
    );
    let leg = |phase: f64| {
        let thigh = stride.thigh * phase.sin();
        // The knee bends while the leg swings forward.
        let knee = stride.knee * phase.cos().max(0.0);
        let joint = along(hip, thigh, 0.2);
        vec![hip, joint, along(joint, thigh - knee, 0.2)]
    };
    let arm = |phase: f64| {
        let upper = -stride.arm * phase.sin();
        let joint = along(shoulder, upper, 0.16);
        vec![shoulder, joint, along(joint, upper + stride.elbow, 0.14)]
    };
    Figure {
        head,
        limbs: vec![
            vec![hip, shoulder],
            leg(phase + PI),
            arm(phase),
            leg(phase),
            arm(phase + PI),
        ],
        width: 0.12,
        seat: Vec::new(),
    }
}

/// How long one cycle of `gait` takes, in milliseconds.
pub fn cycle(gait: Gait) -> f64 {
    match gait {
        Gait::Sit => 2800.0,
        gait => stride(gait).period,
    }
}

/// A row's background: red, stronger and faster the more urgent, or grey
/// for "too late". Colours to multiply with (paper becomes them, ink
/// stays), from 0 (white) to 1, and whether the content fades.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tint {
    /// Red, green, blue to multiply with.
    pub color: (f64, f64, f64),
    /// White over the content, to fade it.
    pub wash: f64,
}

/// The tint of a row with `urgency` or `late` at `time_ms`, `since_ms`
/// after it began (it fades in).
pub fn tint(urgency: Option<Urgency>, late: bool, time_ms: f64, since_ms: f64) -> Option<Tint> {
    let fade_in = ease((since_ms / 900.0).clamp(0.0, 1.0));
    let red = |strength: f64| Tint {
        color: (
            1.0,
            1.0 - 0.21 * strength * fade_in,
            1.0 - 0.21 * strength * fade_in,
        ),
        wash: 0.0,
    };
    let breathe = |period: f64, low: f64, high: f64| {
        let t = time_ms.rem_euclid(period) / period;
        low + (high - low) * (0.5 - 0.5 * (TAU * t).cos())
    };
    match urgency {
        _ if late => Some(Tint {
            color: (
                1.0 - 0.075 * fade_in,
                1.0 - 0.075 * fade_in,
                1.0 - 0.07 * fade_in,
            ),
            wash: 0.42 * fade_in,
        }),
        Some(Urgency::Soon) => Some(red(0.45)),
        Some(Urgency::Now) => Some(red(breathe(1500.0, 0.55, 0.95))),
        Some(Urgency::Run) => Some(red(breathe(900.0, 0.75, 1.25))),
        None => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steady_tints_keep_urgency_levels_and_the_grey_of_late_rows() {
        let steady = |urgency, late| tint(urgency, late, 0.0, f64::INFINITY).unwrap();
        let strength = |tint: Tint| 1.0 - tint.color.1;
        let (soon, now, run) = (
            strength(steady(Some(Urgency::Soon), false)),
            strength(steady(Some(Urgency::Now), false)),
            strength(steady(Some(Urgency::Run), false)),
        );
        assert!(0.0 < soon && soon < now && now < run, "{soon} {now} {run}");
        let late = steady(None, true);
        assert!(late.wash > 0.0 && late.color.0 < 1.0);
        assert!(tint(None, false, 0.0, f64::INFINITY).is_none());
    }
    use ding_departures::render::RowBox;

    fn layout(keys: &[&str]) -> Layout {
        Layout {
            rows: keys
                .iter()
                .enumerate()
                .map(|(index, key)| RowBox {
                    key: (*key).into(),
                    top: 104.0 + index as f32 * 54.0,
                    height: 54.0,
                    urgency: None,
                    leave: None,
                    walker: None,
                    late: false,
                })
                .collect(),
            ..Layout::default()
        }
    }

    #[test]
    fn rows_are_paired_by_departure() {
        // Line 2 has gone; 4 and 5 move up; 7 is new.
        let motions = plan(&layout(&["2", "4", "5"]), &layout(&["4", "5", "7"]));
        assert_eq!(
            motions,
            [
                Motion::Leave { old: 0 },
                Motion::Stay { old: 1, new: 0 },
                Motion::Stay { old: 2, new: 1 },
                Motion::Enter { new: 2 },
            ]
        );
        assert!(plan(&layout(&[]), &layout(&[])).is_empty());
    }

    #[test]
    fn transitions_run_in_order() {
        assert_eq!(ease(0.0), 0.0);
        assert_eq!(ease(1.0), 1.0);
        assert!((ease(0.5) - 0.5).abs() < 1e-9);
        // Leaving rows are gone before entering rows appear.
        assert_eq!(leaving(0.5), 0.0);
        assert_eq!(entering(0.45), 0.0);
        assert_eq!(entering(1.0), 1.0);
        assert_eq!(slide(158.0, 104.0, 0.0), 158.0);
        assert_eq!(slide(158.0, 104.0, 1.0), 104.0);
        assert!(slide(158.0, 104.0, 0.6) < 158.0);
    }

    #[test]
    fn figures_stay_in_their_square_and_move() {
        for gait in [
            Gait::Walk(10),
            Gait::Walk(1),
            Gait::Hurry,
            Gait::Run,
            Gait::Sit,
        ] {
            let mut feet = Vec::new();
            for step in 0..40 {
                let figure = figure(gait, f64::from(step) * 31.0);
                let margin = figure.width / 2.0;
                let (x, y, r) = figure.head;
                assert!(x - r >= 0.0 && x + r <= 1.0 && y - r >= 0.0, "{gait:?}");
                for limb in &figure.limbs {
                    for &(x, y) in limb {
                        assert!(
                            (margin..=1.0 - margin).contains(&x)
                                && (margin..=1.0).contains(&(y + margin)),
                            "{gait:?} at step {step}: {x:.3}, {y:.3}"
                        );
                    }
                }
                for seat in &figure.seat {
                    assert!(
                        seat.iter()
                            .all(|&(x, y)| (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y))
                    );
                }
                let leg = if gait == Gait::Sit { 1 } else { 3 };
                feet.push(figure.limbs[leg][2].0);
            }
            let spread = feet.iter().cloned().fold(f64::MIN, f64::max)
                - feet.iter().cloned().fold(f64::MAX, f64::min);
            let least = if gait == Gait::Sit { 0.05 } else { 0.1 };
            assert!(spread > least, "{gait:?} should move its feet");
        }
        // Running leans further forward than walking.
        assert!(figure(Gait::Run, 0.0).head.0 > figure(Gait::Walk(5), 0.0).head.0);
        // Walking quickens minute by minute towards leaving.
        let cycles: Vec<f64> = (1..=10)
            .rev()
            .map(|minutes| cycle(Gait::Walk(minutes)))
            .collect();
        assert!(
            cycles.windows(2).all(|pair| pair[1] < pair[0]),
            "{cycles:?}"
        );
        assert!(cycle(Gait::Hurry) < cycle(Gait::Walk(1)));
        assert!(cycle(Gait::Run) < cycle(Gait::Hurry));
    }

    #[test]
    fn rows_tint_red_by_urgency_and_grey_when_too_late() {
        let green = |tint: Option<Tint>| tint.map_or(1.0, |tint| tint.color.1);
        // Fading in.
        assert_eq!(green(tint(Some(Urgency::Now), false, 0.0, 0.0)), 1.0);
        let settled = |urgency| {
            (0..60)
                .map(|step| green(tint(Some(urgency), false, f64::from(step) * 50.0, 5000.0)))
                .fold(1.0, f64::min)
        };
        assert!(settled(Urgency::Run) < settled(Urgency::Now));
        assert!(settled(Urgency::Now) < settled(Urgency::Soon));
        assert!(settled(Urgency::Soon) < 1.0);
        let late = tint(None, true, 0.0, 5000.0).unwrap();
        assert!(late.wash > 0.3 && (late.color.0 - late.color.1).abs() < 0.01);
        assert_eq!(tint(None, false, 0.0, 5000.0), None);
    }

    #[test]
    fn the_signal_wave_reaches_every_bar() {
        let peaks: Vec<f64> = (0..3)
            .map(|bar| {
                (0..90)
                    .map(|step| bars(f64::from(step) * 20.0)[bar])
                    .fold(0.0, f64::max)
            })
            .collect();
        assert!(peaks.iter().all(|peak| *peak > 0.95));
        let low = (0..90)
            .map(|step| bars(f64::from(step) * 20.0)[0])
            .fold(1.0, f64::min);
        assert!((0.24..0.3).contains(&low));
    }
}

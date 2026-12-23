// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! Pictograms: Material Symbols paths (see `crate::icons`) and the small SVG
//! path parser that turns them into `tiny-skia` paths.

use crate::{icons, model::Vehicle};
use std::sync::LazyLock;
use tiny_skia::{Path, PathBuilder};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Icon {
    Tram,
    Bus,
    Train,
    Walk,
    /// Waiting: more than ten minutes before leaving.
    Sit,
    Run,
    Now,
    Late,
    Notice,
    /// Live data: signal bars.
    Signal,
    Offline,
    Schedule,
    Clock,
    /// A leaf: the drive of a vehicle.
    Leaf,
}

impl Icon {
    pub(super) const ALL: [Self; 14] = [
        Self::Tram,
        Self::Bus,
        Self::Train,
        Self::Walk,
        Self::Sit,
        Self::Run,
        Self::Now,
        Self::Late,
        Self::Notice,
        Self::Signal,
        Self::Offline,
        Self::Schedule,
        Self::Clock,
        Self::Leaf,
    ];

    pub(super) fn data(self) -> &'static str {
        match self {
            Self::Tram => icons::TRAM,
            Self::Bus => icons::BUS,
            Self::Train => icons::TRAIN,
            Self::Walk => icons::WALK,
            Self::Sit => icons::SIT,
            Self::Run => icons::RUN,
            Self::Now => icons::NOW,
            Self::Late => icons::LATE,
            Self::Notice => icons::NOTICE,
            Self::Leaf => icons::LEAF,
            Self::Signal => icons::SIGNAL,
            Self::Offline => icons::OFFLINE,
            Self::Schedule => icons::SCHEDULE,
            Self::Clock => icons::CLOCK,
        }
    }

    pub(super) fn path(self) -> &'static Path {
        static PATHS: LazyLock<Vec<Path>> = LazyLock::new(|| {
            Icon::ALL
                .iter()
                .map(|icon| svg_path(icon.data()).expect("bundled pictogram path"))
                .collect()
        });
        &PATHS[Self::ALL.iter().position(|icon| *icon == self).unwrap()]
    }
}

impl From<Vehicle> for Icon {
    fn from(vehicle: Vehicle) -> Self {
        match vehicle {
            Vehicle::Bus => Self::Bus,
            Vehicle::Tram => Self::Tram,
            Vehicle::Train => Self::Train,
        }
    }
}

pub(super) fn skip_separators(bytes: &[u8], index: &mut usize) {
    while *index < bytes.len() && matches!(bytes[*index], b' ' | b',' | b'\n' | b'\t' | b'\r') {
        *index += 1;
    }
}

pub(super) fn svg_number(data: &str, index: &mut usize) -> Option<f32> {
    let bytes = data.as_bytes();
    skip_separators(bytes, index);
    let start = *index;
    if *index < bytes.len() && matches!(bytes[*index], b'-' | b'+') {
        *index += 1;
    }
    let mut dot = false;
    while *index < bytes.len() {
        match bytes[*index] {
            b'0'..=b'9' => {}
            // A second dot starts the next number: "1.5.5" is 1.5 and .5.
            b'.' if !dot => dot = true,
            b'e' | b'E' => {
                *index += 1;
                if *index < bytes.len() && matches!(bytes[*index], b'-' | b'+') {
                    *index += 1;
                }
                continue;
            }
            _ => break,
        }
        *index += 1;
    }
    data[start..*index].parse().ok()
}

/// Parses SVG path data with the commands Material Symbols uses
/// (M, L, H, V, C, S, Q, T, Z in absolute and relative form).
pub(super) fn svg_path(data: &str) -> Option<Path> {
    let bytes = data.as_bytes();
    let mut index = 0;
    let mut builder = PathBuilder::new();
    let (mut x, mut y, mut start) = (0.0f32, 0.0f32, (0.0f32, 0.0f32));
    let mut last_control: Option<(char, f32, f32)> = None;
    let mut command = ' ';
    loop {
        skip_separators(bytes, &mut index);
        if index >= bytes.len() {
            break;
        }
        if bytes[index].is_ascii_alphabetic() {
            command = bytes[index] as char;
            index += 1;
        } else if command == 'M' {
            command = 'L';
        } else if command == 'm' {
            command = 'l';
        }
        let (ox, oy) = if command.is_ascii_lowercase() {
            (x, y)
        } else {
            (0.0, 0.0)
        };
        let point = |index: &mut usize| -> Option<(f32, f32)> {
            Some((ox + svg_number(data, index)?, oy + svg_number(data, index)?))
        };
        let mut control = None;
        match command.to_ascii_uppercase() {
            'M' => {
                (x, y) = point(&mut index)?;
                start = (x, y);
                builder.move_to(x, y);
            }
            'L' => {
                (x, y) = point(&mut index)?;
                builder.line_to(x, y);
            }
            'H' => {
                x = ox + svg_number(data, &mut index)?;
                builder.line_to(x, y);
            }
            'V' => {
                y = oy + svg_number(data, &mut index)?;
                builder.line_to(x, y);
            }
            'Q' => {
                let (cx, cy) = point(&mut index)?;
                (x, y) = point(&mut index)?;
                builder.quad_to(cx, cy, x, y);
                control = Some(('Q', cx, cy));
            }
            'T' => {
                let (cx, cy) = match last_control {
                    Some(('Q', px, py)) => (2.0 * x - px, 2.0 * y - py),
                    _ => (x, y),
                };
                (x, y) = point(&mut index)?;
                builder.quad_to(cx, cy, x, y);
                control = Some(('Q', cx, cy));
            }
            'C' => {
                let (ax, ay) = point(&mut index)?;
                let (bx, by) = point(&mut index)?;
                (x, y) = point(&mut index)?;
                builder.cubic_to(ax, ay, bx, by, x, y);
                control = Some(('C', bx, by));
            }
            'S' => {
                let (ax, ay) = match last_control {
                    Some(('C', px, py)) => (2.0 * x - px, 2.0 * y - py),
                    _ => (x, y),
                };
                let (bx, by) = point(&mut index)?;
                (x, y) = point(&mut index)?;
                builder.cubic_to(ax, ay, bx, by, x, y);
                control = Some(('C', bx, by));
            }
            'Z' => {
                builder.close();
                (x, y) = start;
            }
            _ => return None,
        }
        last_control = control;
    }
    builder.finish()
}

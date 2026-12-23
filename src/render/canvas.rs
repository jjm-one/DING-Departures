// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! The drawing surface: a frame in the panel's three inks (or RGB for the
//! smooth preview), vector shapes, pictograms and hinted text.

use super::pictogram::Icon;
use crate::{
    config::Palette,
    typeset::{self, Target, Weight},
};
use tiny_skia::{FillRule, LineCap, LineJoin, Mask, Path, PathBuilder, Stroke, Transform};
use unicode_normalization::UnicodeNormalization;

/// Width of the layout in pixels.
pub const WIDTH: usize = 800;
/// Height of the layout in pixels.
pub const HEIGHT: usize = 480;
/// Paper.
pub const WHITE: u8 = 0;
/// Black ink.
pub const BLACK: u8 = 1;
/// The accent ink: red on black/white/red panels, dark grey with the
/// greyscale palette. Monochrome frames draw it in black.
pub const ACCENT: u8 = 2;
/// Green, for early running; only smooth browser frames use it. Greyscale
/// frames draw it in dark grey, monochrome frames in black.
pub const GOOD: u8 = 3;
/// Blue, for hybrid vehicles; smooth browser frames only, like [`GOOD`].
pub const HYBRID: u8 = 4;
/// Brown, for combustion vehicles; smooth browser frames only, like [`GOOD`].
pub const COMBUSTION: u8 = 5;

/// Panel resolution. The layout is designed for 800 × 480 and drawn as
/// vectors at any resolution with the same 5:3 shape, so a 640 × 384 panel
/// gets crisp, hinted text rather than a scaled-down bitmap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Resolution {
    /// Columns.
    pub width: usize,
    /// Rows.
    pub height: usize,
}

impl Resolution {
    /// The 800 × 480 layout size.
    pub const LAYOUT: Self = Self {
        width: WIDTH,
        height: HEIGHT,
    };

    /// Device pixels per layout pixel.
    pub fn factor(self) -> f32 {
        self.width as f32 / WIDTH as f32
    }

    /// Number of pixels.
    pub fn pixels(self) -> usize {
        self.width * self.height
    }
}

impl Default for Resolution {
    fn default() -> Self {
        Self::LAYOUT
    }
}

/// Display colours of the three inks (white, black, accent) per palette.
pub fn colors(palette: Palette) -> [[u8; 3]; 6] {
    let (accent, good, hybrid, combustion) = match palette {
        Palette::Tricolor => ([255, 0, 0], [0, 150, 60], [23, 104, 209], [139, 90, 43]),
        Palette::Grayscale => ([128, 128, 128], [64, 64, 64], [96, 96, 96], [32, 32, 32]),
        Palette::Monochrome => ([0, 0, 0], [0, 0, 0], [0, 0, 0], [0, 0, 0]),
    };
    [[255, 255, 255], [0, 0, 0], accent, good, hybrid, combustion]
}
/// Highest supersampling factor for browser previews (1 = panel resolution).
pub const MAX_SCALE: usize = 3;

/// Corner radius shared by every badge.
pub(super) const RADIUS: f32 = 6.0;
/// Stroke weight shared by outlines, rings and rules.
pub(super) const STROKE: f32 = 2.0;

/// Coverage at which shapes become ink: exactly half keeps geometry true.
const SHAPE_INK: u8 = 128;

/// Coverage at which text becomes ink, by device pixel size. Hinting already
/// snaps stems to whole pixels; a slightly lower cut-off for small text keeps
/// its thinnest strokes (hairlines of "s", "e", diagonals) from breaking up,
/// while large text uses exactly half so its outlines stay true.
pub(super) fn text_ink(device_size: f32) -> u8 {
    let t = ((device_size - 16.0) / (32.0 - 16.0)).clamp(0.0, 1.0);
    (0.40 * 255.0 + t * (0.50 - 0.40) * 255.0).round() as u8
}

/// Weight on Inter's axis. Small regular text stays at 400: with monochrome
/// hinting, heavier weights snap its stems from one to two pixels and it would
/// read as bold.
pub(super) fn weight(bold: bool) -> Weight {
    Weight(if bold { 700 } else { 400 })
}

/// Whether an "i" of `size` at `scale` and `weight` keeps a gap between
/// its dot and its stem once hinted and thresholded for the panel.
pub(super) fn keeps_dot(size: f32, scale: f32, weight: Weight) -> bool {
    let run = typeset::shape("i", size, weight);
    let laid = typeset::lay_out(&run, scale, Target::Mono);
    let Some(path) = typeset::path(&laid, 0.0, 0.0) else {
        return true;
    };
    let bounds = path.bounds();
    let (left, top) = (bounds.left().floor(), bounds.top().floor());
    let (width, height) = (
        (bounds.right().ceil() - left) as u32 + 1,
        (bounds.bottom().ceil() - top) as u32 + 1,
    );
    let Some(mut mask) = Mask::new(width, height) else {
        return true;
    };
    mask.fill_path(
        &path,
        FillRule::Winding,
        true,
        Transform::from_translate(-left, -top),
    );
    let threshold = text_ink(size * scale);
    let ink = |x: u32, y: u32| mask.data()[(y * width + x) as usize] >= threshold;
    // Down any column through the glyph: ink (dot), then paper, then ink (stem).
    (0..width).any(|x| {
        let runs = (0..height)
            .map(|y| ink(x, y))
            .collect::<Vec<_>>()
            .chunk_by(|a, b| a == b)
            .filter(|run| run[0])
            .count();
        runs >= 2
    })
}

/// The weight text of `size` layout pixels is drawn in at `scale`. Small bold
/// panel text may lose the gap above the stem of "i" and "j", so it takes
/// the heaviest bold that keeps it (measured once per size).
pub(super) fn device_weight(bold: bool, size: f32, scale: f32, target: Target) -> Weight {
    thread_local! {
        static BOLD: std::cell::RefCell<std::collections::HashMap<(u32, u32), Weight>> =
            Default::default();
    }
    if !bold || target != Target::Mono {
        return weight(bold);
    }
    BOLD.with(|cache| {
        *cache
            .borrow_mut()
            .entry((size.to_bits(), scale.to_bits()))
            .or_insert_with(|| {
                (500..=700)
                    .rev()
                    .step_by(25)
                    .map(Weight)
                    .find(|&weight| keeps_dot(size, scale, weight))
                    .unwrap_or(weight(true))
            })
    })
}

pub(super) fn rounded_rect(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<Path> {
    let r = r.min(w / 2.0).min(h / 2.0);
    // Distance of the cubic control points from the corner for a quarter circle.
    let k = r * (1.0 - 0.552_284_8);
    let mut builder = PathBuilder::new();
    builder.move_to(x + r, y);
    builder.line_to(x + w - r, y);
    builder.cubic_to(x + w - k, y, x + w, y + k, x + w, y + r);
    builder.line_to(x + w, y + h - r);
    builder.cubic_to(x + w, y + h - k, x + w - k, y + h, x + w - r, y + h);
    builder.line_to(x + r, y + h);
    builder.cubic_to(x + k, y + h, x, y + h - k, x, y + h - r);
    builder.line_to(x, y + r);
    builder.cubic_to(x, y + k, x + k, y, x + r, y);
    builder.close();
    builder.finish()
}

pub(super) fn segment(x: f32, y: f32, x2: f32, y2: f32) -> Option<Path> {
    let mut builder = PathBuilder::new();
    builder.move_to(x, y);
    builder.line_to(x2, y2);
    builder.finish()
}

/// A drawn board: one ink per pixel, optionally with grey levels for browsers.
pub struct Frame {
    /// Inks ([`WHITE`], [`BLACK`], [`ACCENT`], [`GOOD`], [`HYBRID`], [`COMBUSTION`]), row by row.
    pub pixels: Vec<u8>,
    /// Device size in pixels: the logical 800 × 480 layout times `scale`.
    pub width: usize,
    /// Rows in device pixels.
    pub height: usize,
    scale: f32,
    /// Inks the frame is drawn in.
    pub palette: Palette,
    /// RGB pixels of a smooth (grey-level) preview; `None` for panel output.
    pub rgb: Option<Vec<[u8; 3]>>,
}

impl Frame {
    /// A blank frame `scale` device pixels per layout pixel.
    #[cfg(test)]
    pub(super) fn new(palette: Palette, scale: f32) -> Self {
        Self::sized(palette, scale, WIDTH as f32, HEIGHT as f32)
    }

    /// A blank frame of `width` × `height` layout pixels.
    pub(super) fn sized(palette: Palette, scale: f32, width: f32, height: f32) -> Self {
        let (width, height) = (
            (width * scale).round() as usize,
            (height * scale).round() as usize,
        );
        Self {
            pixels: vec![WHITE; width * height],
            width,
            height,
            scale,
            palette,
            rgb: None,
        }
    }

    /// Display colours of this frame's inks.
    pub fn colors(&self) -> [[u8; 3]; 6] {
        colors(self.palette)
    }

    pub(super) fn smooth(mut self) -> Self {
        self.rgb = Some(vec![[255, 255, 255]; self.pixels.len()]);
        self
    }

    /// Rounds a layout coordinate to the device pixel grid.
    fn snap(&self, value: f32) -> f32 {
        (value * self.scale).round() / self.scale
    }

    /// A line weight in layout pixels that is a whole number of device
    /// pixels (at least one), so every line of a weight is equally thick.
    pub(super) fn weight(&self, width: f32) -> f32 {
        (width * self.scale).round().max(1.0) / self.scale
    }

    pub(super) fn target(&self) -> Target {
        if self.rgb.is_some() {
            Target::Smooth
        } else {
            Target::Mono
        }
    }

    /// Applies one device pixel's coverage: thresholded to an ink for the
    /// panel, or blended over what is there for a smooth preview.
    pub(super) fn cover(&mut self, x: i32, y: i32, color: u8, coverage: u8, threshold: u8) {
        if !(0..self.width as i32).contains(&x) || !(0..self.height as i32).contains(&y) {
            return;
        }
        let color = if matches!(color, ACCENT | GOOD | HYBRID | COMBUSTION)
            && self.palette == Palette::Monochrome
        {
            BLACK
        } else {
            color
        };
        let index = y as usize * self.width + x as usize;
        if let Some(rgb) = &mut self.rgb {
            let alpha = u32::from(coverage);
            let ink = colors(self.palette)[color as usize];
            let pixel = &mut rgb[index];
            for channel in 0..3 {
                let blended =
                    u32::from(ink[channel]) * alpha + u32::from(pixel[channel]) * (255 - alpha);
                pixel[channel] = ((blended + 127) / 255) as u8;
            }
        }
        if coverage >= threshold {
            self.pixels[index] = color;
        }
    }

    /// Axis-aligned rectangle in logical pixels. The corner snaps to the
    /// device grid and the size rounds to whole device pixels, at least one,
    /// so a 1-px rule stays one even, unbroken pixel at any resolution.
    pub(super) fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: u8) {
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let s = self.scale;
        let (x0, y0) = ((x * s).round() as i32, (y * s).round() as i32);
        let x1 = x0 + ((w * s).round() as i32).max(1);
        let y1 = y0 + ((h * s).round() as i32).max(1);
        for py in y0..y1 {
            for px in x0..x1 {
                self.cover(px, py, color, 255, SHAPE_INK);
            }
        }
    }

    /// Fills a path given in logical pixels (after `local`), thresholding coverage.
    pub(super) fn fill(&mut self, path: &Path, local: Transform, color: u8) {
        let device = Transform::from_scale(self.scale, self.scale).pre_concat(local);
        if let Some(path) = path.clone().transform(device) {
            self.fill_device(&path, color, SHAPE_INK);
        }
    }

    /// Fills a path given in device pixels.
    pub(super) fn fill_device(&mut self, path: &Path, color: u8, threshold: u8) {
        let bounds = path.bounds();
        let (x0, y0) = (
            bounds.left().floor() as i32 - 1,
            bounds.top().floor() as i32 - 1,
        );
        let (x1, y1) = (
            bounds.right().ceil() as i32 + 1,
            bounds.bottom().ceil() as i32 + 1,
        );
        let Some(mut mask) = Mask::new((x1 - x0).max(1) as u32, (y1 - y0).max(1) as u32) else {
            return;
        };
        let offset = Transform::from_translate(-x0 as f32, -y0 as f32);
        mask.fill_path(path, FillRule::Winding, true, offset);
        let width = mask.width() as usize;
        for (index, &coverage) in mask.data().iter().enumerate() {
            if coverage > 0 {
                let (dx, dy) = ((index % width) as i32, (index / width) as i32);
                self.cover(x0 + dx, y0 + dy, color, coverage, threshold);
            }
        }
    }

    pub(super) fn fill_path(&mut self, path: Option<Path>, color: u8) {
        if let Some(path) = path {
            self.fill(&path, Transform::identity(), color);
        }
    }

    /// Strokes a path with round caps and joins, `width` logical pixels wide
    /// (rounded to whole device pixels).
    pub(super) fn stroke_path(&mut self, path: Option<Path>, width: f32, color: u8) {
        let stroke = Stroke {
            width: self.weight(width),
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Stroke::default()
        };
        if let Some(outline) = path.and_then(|path| path.stroke(&stroke, self.scale)) {
            self.fill(&outline, Transform::identity(), color);
        }
    }

    /// Snaps a badge's box to the device grid, so its straight edges are
    /// crisp at any resolution.
    fn snap_box(&self, x: f32, y: f32, w: f32, h: f32) -> (f32, f32, f32, f32) {
        let (left, top) = (self.snap(x), self.snap(y));
        (left, top, self.snap(x + w) - left, self.snap(y + h) - top)
    }

    /// Solid badge with the shared corner radius.
    pub(super) fn badge(&mut self, x: f32, y: f32, w: f32, h: f32, color: u8) {
        let (x, y, w, h) = self.snap_box(x, y, w, h);
        self.fill_path(rounded_rect(x, y, w, h, RADIUS), color);
    }

    /// Outlined badge: same outer size and radius as a solid one, 2-px line.
    pub(super) fn badge_outline(&mut self, x: f32, y: f32, w: f32, h: f32, color: u8) {
        let (x, y, w, h) = self.snap_box(x, y, w, h);
        let stroke = self.weight(STROKE);
        let half = stroke / 2.0;
        let path = rounded_rect(x + half, y + half, w - stroke, h - stroke, RADIUS - half);
        self.stroke_path(path, stroke, color);
    }

    pub(super) fn circle(&mut self, x: f32, y: f32, r: f32, color: u8) {
        self.fill_path(PathBuilder::from_circle(x, y, r), color);
    }

    /// Ring with the shared 2-px stroke; `r` is the outer radius.
    pub(super) fn ring(&mut self, x: f32, y: f32, r: f32, color: u8) {
        let stroke = self.weight(STROKE);
        let path = PathBuilder::from_circle(x, y, r - stroke / 2.0);
        self.stroke_path(path, stroke, color);
    }

    /// Pictogram with its top-left corner at `x`, `y`, `size` pixels square.
    pub(super) fn icon(&mut self, icon: Icon, x: f32, y: f32, size: f32, color: u8) {
        let k = size / 960.0;
        let local = Transform::from_row(k, 0.0, 0.0, k, x, y + size);
        self.fill(icon.path(), local, color);
    }

    /// Page/rotation dots ending at `right`: the current one solid, others rings.
    /// Returns the left edge of the group.
    pub(super) fn dots(
        &mut self,
        right: f32,
        middle: f32,
        current: usize,
        total: usize,
        color: u8,
    ) -> f32 {
        const R: f32 = 4.5;
        const PITCH: f32 = 14.0;
        let first = right - R - (total as f32 - 1.0) * PITCH;
        for index in 0..total {
            let x = first + index as f32 * PITCH;
            if index == current {
                self.circle(x, middle, R, color);
            } else {
                self.ring(x, middle, R, color);
            }
        }
        first - R
    }

    /// Lays out `value` hinted for this frame's output, in device pixels.
    pub(super) fn lay_out(&self, value: &str, size: f32, bold: bool) -> typeset::Laid {
        let weight = device_weight(bold, size, self.scale, self.target());
        let run = typeset::shape(value, size, weight);
        typeset::lay_out(&run, self.scale, self.target())
    }

    /// Draws laid-out text with its pen at device `x` on device `baseline`.
    pub(super) fn draw_laid(
        &mut self,
        laid: &typeset::Laid,
        x: f32,
        baseline: f32,
        size: f32,
        color: u8,
    ) {
        if let Some(path) = typeset::path(laid, x, baseline) {
            self.fill_device(&path, color, text_ink(size * self.scale));
        }
    }

    /// Text aligned horizontally per `style.align` at `x`, with its cap height
    /// centred on `middle`: every text in a row shares one optical centre line.
    /// Alignment uses the hinted width, so right-aligned text ends exactly at `x`.
    pub(super) fn text(&mut self, value: &str, x: f32, middle: f32, style: Text) {
        let value: String = value.nfc().collect();
        let size = fitting_size(&value, &style);
        let value = fit(&value, size, style.bold, style.width);
        let laid = self.lay_out(&value, size, style.bold);
        let s = self.scale;
        let left = x * s
            - match style.align {
                Align::Left => 0.0,
                Align::Center => (laid.width / 2.0).round(),
                Align::Right => laid.width,
            };
        let baseline = (middle + cap_height(size, style.bold) / 2.0) * s;
        self.draw_laid(&laid, left, baseline, size, style.color);
    }

    /// Text whose actual (hinted) ink is centred on `x`, `middle`: for text
    /// inside badges.
    pub(super) fn text_centered(&mut self, value: &str, x: f32, middle: f32, style: Text) {
        let value: String = value.nfc().collect();
        let size = fitting_size(&value, &style);
        let value = fit(&value, size, style.bold, style.width);
        let laid = self.lay_out(&value, size, style.bold);
        let Some(bounds) = typeset::path(&laid, 0.0, 0.0).map(|path| path.bounds()) else {
            return;
        };
        let s = self.scale;
        let left = x * s - (bounds.left() + bounds.right()) / 2.0;
        let baseline = middle * s - (bounds.top() + bounds.bottom()) / 2.0;
        self.draw_laid(&laid, left, baseline, size, style.color);
    }
}

// ---------------------------------------------------------------------------
// Text metrics

#[derive(Clone, Copy)]
pub(super) enum Align {
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy)]
pub(super) struct Text {
    pub(super) size: f32,
    /// Text may shrink down to this size to fit `width` before it is truncated.
    pub(super) min_size: f32,
    pub(super) bold: bool,
    pub(super) color: u8,
    pub(super) width: f32,
    pub(super) align: Align,
}

pub(super) fn regular(size: f32) -> Text {
    Text {
        size,
        min_size: size,
        bold: false,
        color: BLACK,
        width: WIDTH as f32,
        align: Align::Left,
    }
}

pub(super) fn bold(size: f32) -> Text {
    Text {
        bold: true,
        ..regular(size)
    }
}

pub(super) fn text_width(value: &str, size: f32, bold: bool) -> f32 {
    typeset::shape(value, size, weight(bold)).width
}

/// Ink bounds (left, top, right, bottom) relative to the pen origin on the
/// baseline, from the glyph outlines rather than the font's line metrics.
pub(super) fn ink(value: &str, size: f32, bold: bool) -> Option<(f32, f32, f32, f32)> {
    typeset::ink(&typeset::shape(value, size, weight(bold)))
}

pub(super) fn cap_height(size: f32, bold: bool) -> f32 {
    ink("H", size, bold).map_or(size * 0.727, |(_, top, _, _)| -top)
}

pub(super) fn fitting_size(value: &str, style: &Text) -> f32 {
    let mut size = style.size;
    while size > style.min_size && text_width(value, size, style.bold) > style.width {
        size -= 1.0;
    }
    size.max(style.min_size.min(style.size))
}

/// Shortens `value` with an ellipsis until it fits `width`.
pub(super) fn fit(value: &str, size: f32, bold: bool, width: f32) -> String {
    if text_width(value, size, bold) <= width {
        return value.to_owned();
    }
    let ends: Vec<usize> = value.char_indices().map(|(index, _)| index).collect();
    // Binary search for the longest prefix that fits with the ellipsis.
    let (mut low, mut high) = (0, ends.len());
    let shortened = |count: usize| format!("{}…", value[..ends[count]].trim_end());
    while low < high {
        let middle = (low + high).div_ceil(2);
        if text_width(&shortened(middle), size, bold) <= width {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    if low == 0 && text_width("…", size, bold) > width {
        return String::new();
    }
    shortened(low)
}

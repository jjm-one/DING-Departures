// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! Text shaping and hinted glyph outlines.
//!
//! Inter is bundled as one variable font. Each text gets an instance at its
//! weight and at the optical size matching its pixel size (as browsers do with
//! `font-optical-sizing: auto`): small text uses Inter's sturdier, more open
//! text design and large text its tighter display design.
//!
//! Text is shaped with HarfBuzz's Rust port, which applies Inter's GPOS
//! kerning, and drawn from outlines that skrifa's auto-hinter has fitted to the
//! pixel grid: for the monochrome target, stems and heights snap to whole
//! pixels, which is what keeps small text crisp on a panel without grey.

use harfrust::{Buffer, Feature, ShapeOptions, ShaperFont, Tag};
use skrifa::{
    DrawMemory, Font, GlyphId, HintOptions, PathSink, RasterTarget, ScalerFont,
    font::glyph::outline::PathElement,
};
use std::{cell::RefCell, collections::HashMap};
use tiny_skia::{Path, PathBuilder};

static DATA: &[u8] = include_bytes!("../assets/fonts/InterVariable.ttf");

/// Units per em and hhea line height (ascent − descent) of Inter.
const UNITS_PER_EM: f32 = 2048.0;
const LINE_HEIGHT: f32 = 1984.0 + 494.0;
/// Inter's optical-size axis range.
const OPTICAL_SIZES: (f32, f32) = (14.0, 32.0);

/// Which hinting a drawing uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Target {
    /// Strong grid fitting for black-and-white output.
    Mono,
    /// Vertical-only fitting for grey-level anti-aliasing.
    Smooth,
}

/// A text style: weight on Inter's 100–900 axis.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Weight(pub u16);

/// Pixels per em for a size given as line height (ascent to descent), the
/// convention the layout uses.
fn ppem(size: f32) -> f32 {
    size * UNITS_PER_EM / LINE_HEIGHT
}

fn optical_size(size: f32) -> u16 {
    ppem(size).round().clamp(OPTICAL_SIZES.0, OPTICAL_SIZES.1) as u16
}

type InstanceKey = (u16, u16);
type ScalerKey = (u16, u16, u32, Target);

thread_local! {
    static INSTANCES: RefCell<HashMap<InstanceKey, Font>> = RefCell::new(HashMap::new());
    static SCALERS: RefCell<HashMap<ScalerKey, ScalerFont>> = RefCell::new(HashMap::new());
}

fn instance(weight: Weight, size: f32) -> Font {
    let key = (weight.0, optical_size(size));
    INSTANCES.with(|cache| {
        cache
            .borrow_mut()
            .entry(key)
            .or_insert_with(|| {
                Font::new(DATA, 0)
                    .expect("bundled Inter variable font")
                    .instance_builder()
                    .variations([("wght", f32::from(key.0)), ("opsz", f32::from(key.1))])
                    .build()
            })
            .clone()
    })
}

/// A shaped line: glyphs with pen positions in pixels from the line start.
#[derive(Clone, Debug, Default)]
pub struct Run {
    glyphs: Vec<(u32, f32)>,
    /// Advance width in pixels.
    pub width: f32,
    size: f32,
    weight: Option<Weight>,
}

/// Shapes `text` at `size` (line-height pixels) with HarfBuzz, including kerning.
pub fn shape(text: &str, size: f32, weight: Weight) -> Run {
    let font = instance(weight, size);
    let shaper = ShaperFont::new(&font);
    let mut buffer = Buffer::new();
    buffer.push_str(text);
    buffer.guess_segment_properties();
    // Tabular figures: every digit has the same width, so times and minute
    // counts line up in their columns ("19:41" under "19:40").
    let features = [Feature::new(Tag::new(b"tnum"), 1, ..)];
    if harfrust::shape(
        &shaper,
        &mut buffer,
        ShapeOptions::new().features(&features),
    )
    .is_err()
    {
        return Run::default();
    }
    let scale = ppem(size) / UNITS_PER_EM;
    let mut pen = 0.0;
    let glyphs = buffer
        .glyph_infos()
        .iter()
        .zip(buffer.glyph_positions())
        .map(|(info, position)| {
            let x = pen + position.x_offset as f32 * scale;
            pen += position.x_advance as f32 * scale;
            (info.glyph_id, x)
        })
        .collect();
    Run {
        glyphs,
        width: pen,
        size,
        weight: Some(weight),
    }
}

/// Collects outline segments into a tiny-skia path, flipping the font's
/// y-up coordinates and offsetting to the glyph origin.
struct Sink<'a> {
    builder: &'a mut PathBuilder,
    x: f32,
    y: f32,
}

impl PathSink for Sink<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        self.builder.move_to(self.x + x, self.y - y);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.builder.line_to(self.x + x, self.y - y);
    }
    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        self.builder
            .quad_to(self.x + cx0, self.y - cy0, self.x + x, self.y - y);
    }
    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        self.builder.cubic_to(
            self.x + cx0,
            self.y - cy0,
            self.x + cx1,
            self.y - cy1,
            self.x + x,
            self.y - y,
        );
    }
    fn close(&mut self) {
        self.builder.close();
    }
}

/// A run laid out in device pixels with hinted glyphs.
pub struct Laid {
    /// Glyph outlines with their pen offsets from the run start.
    glyphs: Vec<(f32, Vec<PathElement>)>,
    /// Advance width of the whole run in device pixels.
    pub width: f32,
}

/// Lays out a shaped run at `scale` × its size, hinted for `target`.
///
/// With monochrome hinting, glyph shapes and advances change by up to a pixel,
/// so glyphs advance by their hinted widths plus the run's kerning, each
/// rounded to whole pixels (as FreeType does for monochrome text). Placing
/// hinted glyphs at unhinted positions would leave uneven gaps instead.
pub fn lay_out(run: &Run, scale: f32, target: Target) -> Laid {
    let Some(weight) = run.weight else {
        return Laid {
            glyphs: Vec::new(),
            width: 0.0,
        };
    };
    let ppem = ppem(run.size * scale);
    let key = (weight.0, optical_size(run.size), ppem.to_bits(), target);
    SCALERS.with(|cache| {
        let mut cache = cache.borrow_mut();
        let scaler = cache.entry(key).or_insert_with(|| {
            let raster = match target {
                Target::Mono => RasterTarget::Mono,
                Target::Smooth => RasterTarget::Light,
            };
            let font = instance(weight, run.size);
            ScalerFont::hinted(font, ppem, HintOptions::auto().with_target(raster))
        });
        let linear = scaler.linear_glyph_metrics();
        let mut pen = 0.0f32;
        let mut glyphs = Vec::with_capacity(run.glyphs.len());
        for (index, &(glyph, offset)) in run.glyphs.iter().enumerate() {
            let id = GlyphId::new(glyph);
            // Shaped advance (with kerning) and the glyph's own unhinted advance.
            let next = run.glyphs.get(index + 1).map_or(run.width, |glyph| glyph.1);
            let shaped = (next - offset) * scale;
            let mut elements = Vec::new();
            let hinted = scaler
                .outline(id)
                .and_then(|outline| outline.draw(DrawMemory::Scratch, &mut elements).ok())
                .and_then(|metrics| metrics.h_advance);
            glyphs.push((pen, elements));
            let advance = match (target, hinted) {
                (Target::Mono, Some(hinted)) => (hinted + shaped - linear.h_advance(id)).round(),
                _ => shaped,
            };
            pen += advance;
        }
        Laid { glyphs, width: pen }
    })
}

/// Outline of a laid-out run with its pen starting at device position `x`,
/// `baseline`; both snap to whole pixels so hinted stems stay on the grid.
pub fn path(laid: &Laid, x: f32, baseline: f32) -> Option<Path> {
    let mut builder = PathBuilder::new();
    let (x, baseline) = (x.round(), baseline.round());
    for (offset, elements) in &laid.glyphs {
        let mut sink = Sink {
            builder: &mut builder,
            x: x + offset,
            y: baseline,
        };
        for element in elements {
            match *element {
                PathElement::MoveTo { x, y } => sink.move_to(x, y),
                PathElement::LineTo { x, y } => sink.line_to(x, y),
                PathElement::QuadTo { cx0, cy0, x, y } => sink.quad_to(cx0, cy0, x, y),
                PathElement::CurveTo {
                    cx0,
                    cy0,
                    cx1,
                    cy1,
                    x,
                    y,
                } => sink.curve_to(cx0, cy0, cx1, cy1, x, y),
                PathElement::Close => sink.close(),
            }
        }
    }
    builder.finish()
}

/// Ink bounds (left, top, right, bottom) of a run relative to its pen start on
/// the baseline, from the unhinted outlines rather than the font's metrics.
pub fn ink(run: &Run) -> Option<(f32, f32, f32, f32)> {
    let weight = run.weight?;
    let scaler = ScalerFont::unhinted(instance(weight, run.size), Some(ppem(run.size)));
    let mut builder = PathBuilder::new();
    for &(glyph, offset) in &run.glyphs {
        if let Some(outline) = scaler.outline(GlyphId::new(glyph)) {
            let mut sink = Sink {
                builder: &mut builder,
                x: offset,
                y: 0.0,
            };
            let _ = outline.draw(DrawMemory::Scratch, &mut sink);
        }
    }
    let bounds = builder.finish()?.bounds();
    Some((bounds.left(), bounds.top(), bounds.right(), bounds.bottom()))
}

/// Whether the bundled font has a glyph for `ch`.
#[cfg(test)]
pub(crate) fn covers(ch: char) -> bool {
    instance(Weight(400), 16.0)
        .charmap()
        .map_unicode(ch)
        .is_some_and(|glyph| glyph.to_u32() != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kerning_is_applied() {
        // "To" is a classic kerning pair: it must be narrower than T + o apart.
        let pair = shape("To", 40.0, Weight(700)).width;
        let apart = shape("T", 40.0, Weight(700)).width + shape("o", 40.0, Weight(700)).width;
        assert!(pair < apart - 0.5, "{pair} vs {apart}");
    }

    #[test]
    fn figures_are_tabular() {
        let widths: Vec<_> = ["19:11", "19:40", "20:58"]
            .iter()
            .map(|time| shape(time, 28.0, Weight(700)).width)
            .collect();
        assert!(
            widths
                .windows(2)
                .all(|pair| (pair[0] - pair[1]).abs() < 0.01),
            "{widths:?}"
        );
    }

    #[test]
    fn weight_and_optical_size_change_the_design() {
        let regular = shape("Haltestelle", 18.0, Weight(400)).width;
        let bold = shape("Haltestelle", 18.0, Weight(700)).width;
        assert!(bold > regular);
        assert_eq!(optical_size(14.0), 14);
        assert_eq!(optical_size(40.0), 32);
    }

    #[test]
    fn monochrome_layout_keeps_kerning_and_whole_pixel_advances() {
        let run = shape("Tor", 40.0, Weight(700));
        let laid = lay_out(&run, 1.0, Target::Mono);
        assert_eq!(laid.width.fract(), 0.0);
        assert!(
            (laid.width - run.width).abs() <= 3.0,
            "{} vs {}",
            laid.width,
            run.width
        );
        let smooth = lay_out(&run, 1.0, Target::Smooth);
        assert!((smooth.width - run.width).abs() < 0.01);
    }

    #[test]
    fn hinted_outlines_snap_to_the_pixel_grid() {
        // The flat top and baseline of "H" land on whole pixels when hinted.
        let run = shape("H", 18.0, Weight(400));
        let path = path(&lay_out(&run, 1.0, Target::Mono), 10.3, 40.0).unwrap();
        let bounds = path.bounds();
        assert_eq!(bounds.top().fract(), 0.0, "{bounds:?}");
        assert_eq!(bounds.bottom(), 40.0);
    }
}

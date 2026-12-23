// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! The board on a canvas: drawn by the same renderer as the web service and
//! the panel, upright on narrow screens, and animated (see
//! [`crate::motion`]): transitions between frames, pulsing urgent cells,
//! walking and running figures, and the live signal.

use crate::{
    dom::{by_id, document, style, window},
    motion::{self, Motion, TRANSITION_MS, Tint},
};
use ding_departures::{
    config::{Language, Palette},
    model::{Snapshot, Time},
    render::{
        self, Gait, HEIGHT, Layout, MAX_SCALE, Options, PORTRAIT_HEIGHTS, PORTRAIT_WIDTH, Rect,
        RowBox, Urgency, WIDTH,
    },
};
use std::{
    collections::HashMap,
    hash::{Hash, Hasher},
};
use wasm_bindgen::{Clamped, JsCast};
use web_sys::{CanvasRenderingContext2d, Element, HtmlCanvasElement, ImageData};

const INK: (u8, u8, u8) = (23, 23, 23);
/// The tallest landscape board, in layout pixels.
const LANDSCAPE_MAX: f64 = 1600.0;

/// A drawn frame, kept on its own canvas.
struct Rendered {
    canvas: HtmlCanvasElement,
    rgba: Vec<u8>,
    layout: Layout,
    density: f64,
    width: u32,
    height: u32,
    key: u64,
}

struct Transition {
    start: f64,
    old: Rendered,
    /// Each row's motion, and whether its content changed.
    rows: Vec<(Motion, bool)>,
    /// 1 for the next notice page, -1 for the previous one.
    direction: f64,
}

/// Timings for the diagnostics.
#[derive(Clone, Copy, Debug, Default)]
pub struct Timings {
    pub renders: u64,
    pub last_render_ms: f64,
    pub total_render_ms: f64,
    pub transitions: u64,
    pub fps: f64,
    pub scale: usize,
    pub portrait: bool,
}

/// How the board fits its area: upright or not, its height in layout
/// pixels, and its size on screen.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Fit {
    portrait: bool,
    height: f32,
    css: (f64, f64),
}

/// The board of one stop on the page.
pub struct BoardView {
    pub stop: String,
    canvas: HtmlCanvasElement,
    area: Element,
    context: CanvasRenderingContext2d,
    shown: Option<Rendered>,
    transition: Option<Transition>,
    last_draw: f64,
    frames: u32,
    frames_since: f64,
    dirty: bool,
    /// Each row's background, by departure.
    tints: HashMap<String, TintState>,
    /// Departure rows scrolled past at the top.
    row_offset: usize,
    pub timings: Timings,
}

/// What colours a row's background.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Plain,
    Urgent(Urgency),
    Late,
}

impl Kind {
    fn of(row: &RowBox) -> Self {
        match row.urgency {
            _ if row.late => Self::Late,
            Some(urgency) => Self::Urgent(urgency),
            None => Self::Plain,
        }
    }
}

const WHITE_TINT: Tint = Tint {
    color: (1.0, 1.0, 1.0),
    wash: 0.0,
};

/// A row's background over time: it fades from `from` to its kind's.
#[derive(Clone, Copy, Debug)]
struct TintState {
    kind: Kind,
    since: f64,
    from: Tint,
}

impl TintState {
    fn current(&self, now_ms: f64) -> Tint {
        let (urgency, late) = match self.kind {
            Kind::Plain => (None, false),
            Kind::Urgent(urgency) => (Some(urgency), false),
            Kind::Late => (None, true),
        };
        let target = motion::tint(urgency, late, now_ms, f64::INFINITY).unwrap_or(WHITE_TINT);
        let t = motion::ease(((now_ms - self.since) / 900.0).clamp(0.0, 1.0));
        let mix = |a: f64, b: f64| a + (b - a) * t;
        Tint {
            color: (
                mix(self.from.color.0, target.color.0),
                mix(self.from.color.1, target.color.1),
                mix(self.from.color.2, target.color.2),
            ),
            wash: mix(self.from.wash, target.wash),
        }
    }
}

fn context(canvas: &HtmlCanvasElement) -> CanvasRenderingContext2d {
    canvas
        .get_context("2d")
        .ok()
        .flatten()
        .and_then(|context| context.dyn_into().ok())
        .expect("a 2D canvas")
}

fn rgba(frame: &render::Frame) -> Vec<u8> {
    let mut out = Vec::with_capacity(frame.width * frame.height * 4);
    match &frame.rgb {
        Some(rgb) => {
            for pixel in rgb {
                out.extend_from_slice(&[pixel[0], pixel[1], pixel[2], 255]);
            }
        }
        None => {
            let colors = frame.colors();
            for ink in &frame.pixels {
                let color = colors[usize::from(*ink).min(5)];
                out.extend_from_slice(&[color[0], color[1], color[2], 255]);
            }
        }
    }
    out
}

fn rgba_css((red, green, blue): (u8, u8, u8), alpha: f64) -> String {
    format!("rgba({red},{green},{blue},{:.3})", alpha.clamp(0.0, 1.0))
}

impl Rendered {
    /// The device rows `top` to `top + height` (layout units).
    fn rows(&self, top: f32, height: f32) -> (f64, f64) {
        let start = (f64::from(top) * self.density).round();
        let end = (f64::from(top + height) * self.density).round();
        (start, (end - start).max(0.0))
    }

    fn strip_bytes(&self, top: f32, height: f32) -> &[u8] {
        let (start, rows) = self.rows(top, height);
        let line = self.width as usize * 4;
        let from = (start as usize * line).min(self.rgba.len());
        let to = (from + rows as usize * line).min(self.rgba.len());
        &self.rgba[from..to]
    }
}

/// Upright on narrow, tall areas; otherwise the landscape board, as large
/// as the area allows.
fn fit_into(width: f64, height: f64) -> Fit {
    let (width, height) = (width.max(1.0), height.max(1.0));
    let portrait_width = f64::from(PORTRAIT_WIDTH);
    if width < 640.0 && height > width * 1.1 {
        let layout = (portrait_width * height / width)
            .floor()
            .clamp(f64::from(PORTRAIT_HEIGHTS.0), f64::from(PORTRAIT_HEIGHTS.1));
        let css = width.min(height * portrait_width / layout);
        Fit {
            portrait: true,
            height: layout as f32,
            css: (css.floor(), (css * layout / portrait_width).floor()),
        }
    } else {
        // Taller areas get a taller board with more rows. Wider ones keep
        // the panel's proportions, centred: a shorter board would only
        // show fewer, larger rows.
        let layout = (WIDTH as f64 * height / width)
            .floor()
            .clamp(HEIGHT as f64, LANDSCAPE_MAX);
        let css = width.min(height * WIDTH as f64 / layout);
        Fit {
            portrait: false,
            height: layout as f32,
            css: (css.floor(), (css * layout / WIDTH as f64).floor()),
        }
    }
}

impl BoardView {
    pub fn new(stop: String, canvas: HtmlCanvasElement) -> Self {
        let context = context(&canvas);
        let area = by_id("board-area").unwrap_or_else(|| canvas.clone().into());
        Self {
            stop,
            canvas,
            area,
            context,
            shown: None,
            transition: None,
            last_draw: 0.0,
            frames: 0,
            frames_since: 0.0,
            dirty: true,
            tints: HashMap::new(),
            row_offset: 0,
            timings: Timings::default(),
        }
    }

    /// The furthest the board scrolls: the last departures fill its rows.
    pub fn max_offset(&self) -> usize {
        self.shown.as_ref().map_or(0, |shown| {
            shown.layout.rows_total.saturating_sub(shown.layout.slots)
        })
    }

    /// Scrolls by `rows` (down when positive) within the departures there
    /// are; says whether the board moved.
    pub fn scroll(&mut self, rows: isize) -> bool {
        let next = self
            .row_offset
            .saturating_add_signed(rows)
            .min(self.max_offset());
        let moved = next != self.row_offset;
        self.row_offset = next;
        moved
    }

    /// Back to the next departures; says whether the board moved.
    pub fn scroll_to_top(&mut self) -> bool {
        std::mem::replace(&mut self.row_offset, 0) != 0
    }

    /// Departure rows scrolled past at the top.
    pub fn row_offset(&self) -> usize {
        self.row_offset
    }

    /// Rows a page scroll moves: all but one shown.
    pub fn page_rows(&self) -> isize {
        self.shown.as_ref().map_or(1, |shown| {
            shown.layout.slots.saturating_sub(1).max(1) as isize
        })
    }

    /// The notice page shown and the number of pages.
    pub fn pages(&self) -> (usize, usize) {
        self.shown
            .as_ref()
            .map_or((0, 0), |shown| shown.layout.pages)
    }

    /// Sizes the canvas to its area and says how to draw.
    fn fit(&self) -> Fit {
        let area = self.area.get_bounding_client_rect();
        let fit = fit_into(area.width(), area.height());
        style(&self.canvas, "width", &format!("{}px", fit.css.0));
        style(&self.canvas, "height", &format!("{}px", fit.css.1));
        fit
    }

    /// Draws a new frame if what the board shows has changed (a new minute,
    /// notice page or data, another size); animates to it with `motion`.
    /// `page` is the notice page to show, `direction` how it was reached.
    #[allow(clippy::too_many_arguments)]
    pub fn update(
        &mut self,
        data: Option<&Snapshot>,
        language: Language,
        now: Time,
        now_ms: f64,
        motion: bool,
        page: u64,
        direction: i8,
    ) {
        let fit = self.fit();
        let logical_width = if fit.portrait {
            f64::from(PORTRAIT_WIDTH)
        } else {
            WIDTH as f64
        };
        let ratio = window().device_pixel_ratio().max(1.0);
        let scale =
            ((fit.css.0 * ratio / logical_width - 0.05).ceil() as usize).clamp(1, MAX_SCALE);
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        render::key(data, now, Some(0)).hash(&mut hash);
        (
            scale,
            fit.portrait,
            fit.height as u32,
            page,
            motion,
            language == Language::De,
        )
            .hash(&mut hash);
        if let Some(board) = data.and_then(|data| data.boards.first()) {
            (
                &board.name,
                board.walk_minutes,
                board.walk_lead_minutes,
                board.run_minutes,
                board.too_late,
                board.departures.len(),
            )
                .hash(&mut hash);
        }
        // Departures leave the top, so a scrolled board stays in range.
        self.row_offset = self.row_offset.min(self.max_offset());
        self.row_offset.hash(&mut hash);
        let key = hash.finish();
        if self.shown.as_ref().is_some_and(|shown| shown.key == key) {
            return;
        }
        let started = crate::now_ms();
        // The canvas tints urgent and late rows itself, steady or pulsing;
        // animated, it also draws the moving figures.
        let options = Options {
            scale,
            smooth: true,
            page: Some(page),
            animated: motion,
            tinted: true,
            vehicles: true,
            height: (!fit.portrait).then_some(fit.height),
            row_offset: self.row_offset,
            ..Options::default()
        };
        let fallback = (language, Palette::Tricolor);
        let (frame, layout) = if fit.portrait {
            render::render_portrait(data, now, Some(0), fallback, options, fit.height)
        } else {
            render::render_layout(data, now, Some(0), fallback, options)
        };
        let (width, height) = (frame.width as u32, frame.height as u32);
        let pixels = rgba(&frame);
        let canvas: HtmlCanvasElement = document()
            .create_element("canvas")
            .expect("canvas")
            .dyn_into()
            .expect("a canvas");
        canvas.set_width(width);
        canvas.set_height(height);
        if let Ok(image) =
            ImageData::new_with_u8_clamped_array_and_sh(Clamped(&pixels), width, height)
        {
            let _ = context(&canvas).put_image_data(&image, 0.0, 0.0);
        }
        let rendered = Rendered {
            canvas,
            rgba: pixels,
            density: f64::from(width) / f64::from(layout.size.0),
            layout,
            width,
            height,
            key,
        };
        if self.canvas.width() != width || self.canvas.height() != height {
            self.canvas.set_width(width);
            self.canvas.set_height(height);
        }
        let elapsed = crate::now_ms() - started;
        self.timings.renders += 1;
        self.timings.last_render_ms = elapsed;
        self.timings.total_render_ms += elapsed;
        self.timings.scale = scale;
        self.timings.portrait = fit.portrait;
        let previous = self.shown.take();
        self.transition = match previous {
            Some(old) if motion && old.width == width && old.height == height => {
                let rows = motion::plan(&old.layout, &rendered.layout)
                    .into_iter()
                    .map(|step| {
                        let changed = match step {
                            Motion::Stay { old: from, new: to } => {
                                let (a, b) = (&old.layout.rows[from], &rendered.layout.rows[to]);
                                old.strip_bytes(a.top, a.height)
                                    != rendered.strip_bytes(b.top, b.height)
                            }
                            _ => true,
                        };
                        (step, changed)
                    })
                    .collect();
                self.timings.transitions += 1;
                Some(Transition {
                    start: now_ms,
                    old,
                    rows,
                    direction: if direction < 0 { -1.0 } else { 1.0 },
                })
            }
            _ => None,
        };
        self.track_tints(&rendered.layout, now_ms);
        self.shown = Some(rendered);
        self.dirty = true;
    }

    /// Notes when each row's tint changed, so it fades from the old one.
    fn track_tints(&mut self, layout: &Layout, now_ms: f64) {
        let mut next = HashMap::new();
        for row in &layout.rows {
            let kind = Kind::of(row);
            let state = match self.tints.remove(&row.key) {
                Some(state) if state.kind == kind => state,
                Some(state) => TintState {
                    kind,
                    since: now_ms,
                    from: state.current(now_ms),
                },
                None => TintState {
                    kind,
                    since: now_ms,
                    from: WHITE_TINT,
                },
            };
            next.insert(row.key.clone(), state);
        }
        // Rows that just left keep theirs for the transition.
        for (key, state) in self.tints.drain() {
            next.entry(key).or_insert(state);
        }
        self.tints = next;
    }

    /// Whether the board needs further frames: during a transition, and
    /// while something moves.
    pub fn animating(&self, motion: bool) -> bool {
        motion
            && (self.transition.is_some()
                || self.shown.as_ref().is_some_and(|shown| {
                    shown.layout.live
                        || shown
                            .layout
                            .rows
                            .iter()
                            .any(|row| row.urgency.is_some() || row.walker.is_some() || row.late)
                }))
    }

    /// Paints the canvas for `now_ms`: the whole frame when it changed,
    /// otherwise only what moves.
    pub fn draw(&mut self, now_ms: f64, motion: bool) {
        let Some(shown) = &self.shown else { return };
        let busy = motion && self.transition.is_some();
        // Figures and pulses need no more than 30 frames a second.
        if !self.dirty && !busy && now_ms - self.last_draw < 32.0 {
            return;
        }
        let full = self.dirty || busy;
        self.dirty = false;
        self.last_draw = now_ms;
        self.frames += 1;
        if now_ms - self.frames_since >= 1000.0 {
            self.timings.fps = f64::from(self.frames) * 1000.0 / (now_ms - self.frames_since);
            self.frames = 0;
            self.frames_since = now_ms;
        }
        let context = &self.context;
        context.set_global_alpha(1.0);
        if full {
            let _ = context.draw_image_with_html_canvas_element(&shown.canvas, 0.0, 0.0);
        }
        let finished = match &self.transition {
            Some(transition) if motion => {
                let t = (now_ms - transition.start) / TRANSITION_MS;
                if t < 1.0 {
                    compose(
                        context,
                        &transition.old,
                        shown,
                        &transition.rows,
                        t,
                        transition.direction,
                    );
                    // Figures and tints move with their rows.
                    let placed = moving_rows(&transition.old, shown, &transition.rows, t);
                    let (top, bottom) = region(&shown.layout.list, shown.density);
                    let header = region(&transition.old.layout.list, shown.density)
                        .0
                        .min(top);
                    context.save();
                    context.begin_path();
                    context.rect(0.0, header, f64::from(shown.width), bottom - header);
                    context.clip();
                    rows_overlay(context, &placed, &self.tints, now_ms, true);
                    context.restore();
                    status_overlay(context, shown, now_ms);
                    false
                } else {
                    true
                }
            }
            _ => true,
        };
        if finished && self.transition.take().is_some() {
            // Redraw the frame without the last step of the transition.
            let _ = context.draw_image_with_html_canvas_element(&shown.canvas, 0.0, 0.0);
        }
        if motion && self.transition.is_none() {
            if !full {
                restore(context, shown);
            }
            let placed = resting(shown);
            rows_overlay(context, &placed, &self.tints, now_ms, true);
            status_overlay(context, shown, now_ms);
        } else if !motion && full {
            // Without motion the same tints, steady: no fading, no pulse.
            let steady: HashMap<String, TintState> = shown
                .layout
                .rows
                .iter()
                .map(|row| {
                    let state = TintState {
                        kind: Kind::of(row),
                        since: f64::NEG_INFINITY,
                        from: WHITE_TINT,
                    };
                    (row.key.clone(), state)
                })
                .collect();
            let placed = resting(shown);
            rows_overlay(context, &placed, &steady, 0.0, false);
        }
        context.set_global_alpha(1.0);
    }
}

/// The areas that move, in layout units: pulse rings, figures, signal.
fn moving(layout: &Layout) -> Vec<Rect> {
    let grow = |rect: Rect, by: f32| Rect {
        x: rect.x - by,
        y: rect.y - by,
        width: rect.width + 2.0 * by,
        height: rect.height + 2.0 * by,
    };
    let mut areas = Vec::new();
    for row in &layout.rows {
        if row.urgency.is_some() || row.late {
            areas.push(row_rect(row, layout.size.0));
        } else if let Some(walker) = row.walker {
            areas.push(grow(walker.icon, 1.0));
        }
    }
    if let (true, Some(status)) = (layout.live, layout.status) {
        areas.push(grow(status, 1.0));
    }
    areas
}

/// Copies the moving areas back from the frame, before drawing them anew.
fn restore(context: &CanvasRenderingContext2d, shown: &Rendered) {
    let density = shown.density;
    for area in moving(&shown.layout) {
        let x = (f64::from(area.x) * density).floor().max(0.0);
        let y = (f64::from(area.y) * density).floor().max(0.0);
        let w = ((f64::from(area.x + area.width) * density).ceil()).min(f64::from(shown.width)) - x;
        let h =
            ((f64::from(area.y + area.height) * density).ceil()).min(f64::from(shown.height)) - y;
        if w > 0.0 && h > 0.0 {
            let _ = context
                .draw_image_with_html_canvas_element_and_sw_and_sh_and_dx_and_dy_and_dw_and_dh(
                    &shown.canvas,
                    x,
                    y,
                    w,
                    h,
                    x,
                    y,
                    w,
                    h,
                );
        }
    }
}

fn strip(
    context: &CanvasRenderingContext2d,
    from: &Rendered,
    source_top: f64,
    height: f64,
    x: f64,
    y: f64,
    alpha: f64,
) {
    if height <= 0.0 || alpha <= 0.001 {
        return;
    }
    let width = f64::from(from.width);
    context.set_global_alpha(alpha.min(1.0));
    let _ = context.draw_image_with_html_canvas_element_and_sw_and_sh_and_dx_and_dy_and_dw_and_dh(
        &from.canvas,
        0.0,
        source_top,
        width,
        height,
        x,
        y,
        width,
        height,
    );
}

fn region(rect: &Rect, density: f64) -> (f64, f64) {
    let top = (f64::from(rect.y) * density).round();
    let bottom = (f64::from(rect.y + rect.height) * density).round();
    (top, bottom)
}

fn clip_region(context: &CanvasRenderingContext2d, rect: &Rect, density: f64) {
    let (top, bottom) = region(rect, density);
    let left = (f64::from(rect.x) * density).round();
    let right = (f64::from(rect.x + rect.width) * density).round();
    context.begin_path();
    context.rect(left, top, right - left, bottom - top);
    context.clip();
}

/// One step of the transition from `old` to `new` at `t` (0–1); `new` is
/// already on the canvas.
fn compose(
    context: &CanvasRenderingContext2d,
    old: &Rendered,
    new: &Rendered,
    rows: &[(Motion, bool)],
    t: f64,
    direction: f64,
) {
    let density = new.density;
    let width = f64::from(new.width);
    let height = f64::from(new.height);
    let fade = motion::phase(t, 0.0, 1.0);
    let (old_top, old_bottom) = region(&old.layout.list, density);
    let (new_top, new_bottom) = region(&new.layout.list, density);
    // Header: cross-fade (unchanged pixels stay as they are).
    let header = old_top.min(new_top);
    strip(context, old, 0.0, header, 0.0, 0.0, 1.0 - fade);
    let footer = old_bottom.min(new_bottom);
    if let (Some(a), Some(b)) = (&old.layout.notice_text, &new.layout.notice_text)
        && a.body == b.body
    {
        // Fade only the heading text. The icon and current page number stay in place.
        context.save();
        let heading = Rect {
            width: a.heading.width.min(b.heading.width),
            ..a.heading
        };
        clip_region(context, &heading, density);
        let (top, bottom) = region(&a.heading, density);
        strip(context, old, top, bottom - top, 0.0, top, 1.0 - fade);
        context.restore();

        if old.strip_bytes(a.body.y, a.body.height) != new.strip_bytes(b.body.y, b.body.height) {
            let (top, bottom) = region(&b.body, density);
            let shift = 36.0 * density * direction;
            context.save();
            clip_region(context, &b.body, density);
            context.set_global_alpha(1.0);
            context.set_fill_style_str("#fff");
            context.fill_rect(0.0, top, width, bottom - top);
            strip(
                context,
                old,
                top,
                bottom - top,
                -shift * fade,
                top,
                1.0 - fade,
            );
            strip(
                context,
                new,
                top,
                bottom - top,
                shift * (1.0 - fade),
                top,
                fade,
            );
            context.restore();
        }
    } else {
        strip(
            context,
            old,
            footer,
            height - footer,
            0.0,
            footer,
            1.0 - fade,
        );
    }
    // The list: rows move, leave and enter.
    // Within the new list: nothing slides over the notices.
    let top = header;
    let bottom = new_bottom.min(height);
    context.save();
    context.begin_path();
    context.rect(0.0, top, width, bottom - top);
    context.clip();
    if rows.is_empty() {
        strip(context, old, top, bottom - top, 0.0, top, 1.0 - fade);
    } else {
        context.set_global_alpha(1.0);
        context.set_fill_style_str("#fff");
        context.fill_rect(0.0, new_top, width, new_bottom - new_top);
        // Leaving rows first, under the others.
        for (step, _) in rows {
            if let Motion::Leave { old: index } = *step {
                let row = &old.layout.rows[index];
                let (y, h) = old.rows(row.top, row.height);
                let alpha = motion::leaving(t);
                strip(
                    context,
                    old,
                    y,
                    h,
                    -(1.0 - alpha) * 48.0 * density,
                    y,
                    alpha,
                );
            }
        }
        for (step, changed) in rows {
            match *step {
                Motion::Stay { old: from, new: to } => {
                    let (a, b) = (&old.layout.rows[from], &new.layout.rows[to]);
                    let y = (f64::from(motion::slide(a.top, b.top, t)) * density).round();
                    let (source, h) = new.rows(b.top, b.height);
                    strip(context, new, source, h, 0.0, y, 1.0);
                    if *changed {
                        let (source, h) = old.rows(a.top, a.height);
                        strip(
                            context,
                            old,
                            source,
                            h,
                            0.0,
                            y,
                            1.0 - motion::phase(t, 0.1, 0.85),
                        );
                    }
                }
                Motion::Enter { new: index } => {
                    let row = &new.layout.rows[index];
                    let (y, h) = new.rows(row.top, row.height);
                    let alpha = motion::entering(t);
                    strip(
                        context,
                        new,
                        y,
                        h,
                        0.0,
                        y + (1.0 - alpha) * 16.0 * density,
                        alpha,
                    );
                }
                Motion::Leave { .. } => {}
            }
        }
    }
    context.restore();
    context.set_global_alpha(1.0);
}

/// A rounded rectangle path.
fn rounded(context: &CanvasRenderingContext2d, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let r = r.min(w / 2.0).min(h / 2.0);
    context.begin_path();
    context.move_to(x + r, y);
    let _ = context.arc_to(x + w, y, x + w, y + h, r);
    let _ = context.arc_to(x + w, y + h, x, y + h, r);
    let _ = context.arc_to(x, y + h, x, y, r);
    let _ = context.arc_to(x, y, x + w, y, r);
    context.close_path();
}

/// Paints over a pictogram's square, in the paper colour.
fn blank(context: &CanvasRenderingContext2d, icon: &Rect, density: f64) {
    context.set_global_alpha(1.0);
    context.set_fill_style_str("#fff");
    context.fill_rect(
        (f64::from(icon.x) * density).floor(),
        (f64::from(icon.y) * density).floor(),
        (f64::from(icon.width) * density).ceil() + 1.0,
        (f64::from(icon.height) * density).ceil() + 1.0,
    );
}

/// A seated, walking or running figure where the "leave" pictogram would
/// be (animated frames leave it out).
fn walker(
    context: &CanvasRenderingContext2d,
    icon: &Rect,
    gait: Gait,
    density: f64,
    (dx, dy): (f64, f64),
    now_ms: f64,
) {
    let figure = motion::figure(gait, now_ms);
    let size = f64::from(icon.width) * density;
    context.save();
    let _ = context.translate(
        f64::from(icon.x) * density + dx,
        f64::from(icon.y) * density + dy,
    );
    let _ = context.scale(size, size);
    context.set_stroke_style_str(&rgba_css(INK, 1.0));
    context.set_fill_style_str(&rgba_css(INK, 1.0));
    context.set_line_cap("round");
    context.set_line_join("round");
    let polyline = |points: &[(f64, f64)]| {
        context.begin_path();
        for (index, &(x, y)) in points.iter().enumerate() {
            if index == 0 {
                context.move_to(x, y);
            } else {
                context.line_to(x, y);
            }
        }
        context.stroke();
    };
    context.set_line_width(figure.width * 0.62);
    for part in &figure.seat {
        polyline(part);
    }
    context.set_line_width(figure.width);
    for limb in &figure.limbs {
        polyline(limb);
    }
    let (x, y, r) = figure.head;
    context.begin_path();
    let _ = context.arc(x, y, r, 0.0, std::f64::consts::TAU);
    context.fill();
    context.restore();
}

/// The live signal: a wave runs over its bars.
fn signal(context: &CanvasRenderingContext2d, icon: &Rect, density: f64, now_ms: f64) {
    blank(context, icon, density);
    let size = f64::from(icon.width) * density;
    let (x0, y0) = (f64::from(icon.x) * density, f64::from(icon.y) * density);
    for ((left, top, right, bottom), strength) in motion::BARS.iter().zip(motion::bars(now_ms)) {
        context.set_fill_style_str(&rgba_css(INK, strength));
        let width = (right - left) * size;
        rounded(
            context,
            x0 + left * size,
            y0 + top * size,
            width,
            (bottom - top) * size,
            width / 2.0,
        );
        context.fill();
    }
}

/// The background of a row: its full width, inside the rules.
fn row_rect(row: &RowBox, width: f32) -> Rect {
    Rect {
        x: 6.0,
        y: row.top + 2.0,
        width: width - 12.0,
        height: row.height - 3.0,
    }
}

/// A row where it is drawn: moved by `dx`, `dy` device pixels and faded
/// to `alpha` during a transition.
struct Placed<'a> {
    row: &'a RowBox,
    density: f64,
    width: f64,
    dx: f64,
    dy: f64,
    alpha: f64,
}

/// Where the rows are at `t` of a transition, as [`compose`] draws them.
fn moving_rows<'a>(
    old: &'a Rendered,
    new: &'a Rendered,
    rows: &[(Motion, bool)],
    t: f64,
) -> Vec<Placed<'a>> {
    let density = new.density;
    let width = f64::from(new.width);
    rows.iter()
        .map(|(step, _)| match *step {
            Motion::Stay { old: from, new: to } => {
                let (a, b) = (&old.layout.rows[from], &new.layout.rows[to]);
                let y = (f64::from(motion::slide(a.top, b.top, t)) * density).round();
                Placed {
                    row: b,
                    density,
                    width,
                    dx: 0.0,
                    dy: y - (f64::from(b.top) * density).round(),
                    alpha: 1.0,
                }
            }
            Motion::Enter { new: index } => {
                let alpha = motion::entering(t);
                Placed {
                    row: &new.layout.rows[index],
                    density,
                    width,
                    dx: 0.0,
                    dy: (1.0 - alpha) * 16.0 * density,
                    alpha,
                }
            }
            Motion::Leave { old: index } => {
                let alpha = motion::leaving(t);
                Placed {
                    row: &old.layout.rows[index],
                    density,
                    width,
                    dx: -(1.0 - alpha) * 48.0 * density,
                    dy: 0.0,
                    alpha,
                }
            }
        })
        .collect()
}

/// The rows of `shown` where they rest, for [`rows_overlay`].
fn resting(shown: &Rendered) -> Vec<Placed<'_>> {
    shown
        .layout
        .rows
        .iter()
        .map(|row| Placed {
            row,
            density: shown.density,
            width: f64::from(shown.width),
            dx: 0.0,
            dy: 0.0,
            alpha: 1.0,
        })
        .collect()
}

/// Tints behind urgent and "too late" rows, and with `figures` the moving
/// figures.
fn rows_overlay(
    context: &CanvasRenderingContext2d,
    placed: &[Placed],
    tints: &HashMap<String, TintState>,
    now_ms: f64,
    figures: bool,
) {
    for item in placed {
        let row = item.row;
        let d = item.density;
        let tint = tints
            .get(&row.key)
            .map(|state| state.current(now_ms))
            .filter(|tint| *tint != WHITE_TINT);
        if let Some(tint) = tint {
            let rect = row_rect(row, (item.width / d) as f32);
            let (x, y) = (
                f64::from(rect.x) * d + item.dx,
                f64::from(rect.y) * d + item.dy,
            );
            let (w, h) = (f64::from(rect.width) * d, f64::from(rect.height) * d);
            context.save();
            rounded(context, x, y, w, h, 6.0 * d);
            context.clip();
            context.set_global_alpha(item.alpha);
            if tint.wash > 0.0 {
                // Fades the content to grey.
                context.set_fill_style_str(&format!("rgba(255,255,255,{:.3})", tint.wash));
                context.fill_rect(x, y, w, h);
            }
            let _ = context.set_global_composite_operation("multiply");
            let channel = |value: f64| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
            context.set_fill_style_str(&format!(
                "rgb({},{},{})",
                channel(tint.color.0),
                channel(tint.color.1),
                channel(tint.color.2)
            ));
            context.fill_rect(x, y, w, h);
            context.restore();
        }
        if let Some(figure) = row.walker.filter(|_| figures) {
            context.set_global_alpha(item.alpha);
            walker(
                context,
                &figure.icon,
                figure.gait,
                d,
                (item.dx, item.dy),
                now_ms,
            );
        }
    }
    context.set_global_alpha(1.0);
}

/// The live signal.
fn status_overlay(context: &CanvasRenderingContext2d, shown: &Rendered, now_ms: f64) {
    if let (true, Some(status)) = (shown.layout.live, shown.layout.status) {
        context.set_global_alpha(1.0);
        signal(context, &status, shown.density, now_ms);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn css_colours_clamp_their_alpha() {
        assert_eq!(rgba_css((1, 2, 3), 0.5), "rgba(1,2,3,0.500)");
        assert_eq!(rgba_css((255, 0, 0), 2.0), "rgba(255,0,0,1.000)");
        assert_eq!(rgba_css((0, 0, 0), -1.0), "rgba(0,0,0,0.000)");
    }

    #[test]
    fn a_row_background_fades_from_its_old_tint_to_its_kind() {
        let from = Tint {
            color: (1.0, 0.0, 0.0),
            wash: 1.0,
        };
        let state = TintState {
            kind: Kind::Plain,
            since: 1000.0,
            from,
        };
        let start = state.current(1000.0);
        assert_eq!((start.color, start.wash), (from.color, from.wash));
        // A plain row ends on white with no wash; the fade takes 900 ms.
        let end = state.current(1000.0 + 900.0);
        assert_eq!((end.color, end.wash), (WHITE_TINT.color, WHITE_TINT.wash));
        let after = state.current(1_000_000.0);
        assert_eq!(
            (after.color, after.wash),
            (WHITE_TINT.color, WHITE_TINT.wash)
        );
        let middle = state.current(1450.0);
        assert!(middle.wash > 0.0 && middle.wash < 1.0);
    }

    #[test]
    fn boards_stand_upright_only_on_narrow_tall_areas() {
        // A phone held upright: the board fills the width, as tall as fits.
        let phone = fit_into(370.0, 640.0);
        assert!(phone.portrait);
        assert_eq!(phone.css.0, 370.0);
        assert!(phone.css.1 <= 640.0 && phone.css.1 > 620.0);
        // Very tall areas: the tallest board, narrower.
        let tall = fit_into(360.0, 1400.0);
        assert_eq!(tall.height, PORTRAIT_HEIGHTS.1);
        assert!(tall.css.1 <= 1400.0);
        // Wide areas and phones held sideways: the landscape board, taller
        // where there is room.
        for (width, height) in [
            (1200.0, 700.0),
            (740.0, 300.0),
            (600.0, 600.0),
            (1000.0, 1300.0),
        ] {
            let fit = fit_into(width, height);
            assert!(!fit.portrait);
            assert!(fit.css.0 <= width && fit.css.1 <= height);
        }
        // Wider than the panel: its proportions and rows, centred, as tall
        // as the area.
        let wide = fit_into(1200.0, 700.0);
        assert_eq!((wide.height, wide.css), (HEIGHT as f32, (1166.0, 700.0)));
        let sideways = fit_into(740.0, 300.0);
        assert_eq!(
            (sideways.height, sideways.css),
            (HEIGHT as f32, (500.0, 300.0))
        );
        let tall = fit_into(1000.0, 1300.0);
        assert_eq!(tall.height, 1040.0);
        assert_eq!(tall.css, (1000.0, 1300.0));
    }
}

// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! The 800 × 480 board, shared by the browser preview and the e-paper panel.
//!
//! `pictogram` holds the icon set, `canvas` the drawing surface and text, and
//! this module the board's layout and state.
//!
//! Everything is drawn as vector geometry and then thresholded to the panel's
//! three inks: text through Inter's hinted outlines (see `typeset`), pictograms
//! through Material Symbols paths, and badges, rings and rules through
//! `tiny-skia` paths. No shape is plotted pixel by pixel, so strokes have one
//! exact weight and curves stay clean at panel resolution and at the 2×/3×
//! browser densities. The optional smooth preview keeps the grey levels instead
//! of thresholding them.
//!
//! Design language:
//! - Type: Inter (variable) Regular/Bold with automatic optical size, on a fixed
//!   scale (16, 18, 21, 24, 28, 40 px), kerned and hinted.
//! - Pictograms: Material Symbols Rounded at 24 px, the size their grid is built for.
//! - Badges: 6-px corners; solid black with white text, or a 2-px outline.
//! - Text inside a badge is centred on its real ink outline, not on font metrics.
//! - Red is reserved for exceptions: delays, cancellations, urgency, notices, stale data.

mod canvas;
mod pictogram;
mod portrait;

pub use canvas::{ACCENT, BLACK, Frame, HEIGHT, MAX_SCALE, Resolution, WHITE, WIDTH, colors};
pub use portrait::{PORTRAIT_HEIGHTS, PORTRAIT_WIDTH, render_portrait};

use crate::{
    config::{Language, Palette, TooLate},
    model::{Board, Departure, Notice, Snapshot, Source, Time, clock},
};
use canvas::*;
use chrono::TimeDelta;
use pictogram::Icon;
use std::hash::{Hash, Hasher};

// Type scale in pixels. Every text on the board uses one of these sizes.
const CAPTION: f32 = 16.0;
const SMALL: f32 = 18.0;
const LABEL: f32 = 21.0;
const BADGE: f32 = 24.0;
const ROW: f32 = 28.0;
const TITLE: f32 = 40.0;

// Geometry, in logical pixels.
const LEFT: f32 = 20.0;
const RIGHT: f32 = 780.0;
const ICON: f32 = 24.0;
const TITLE_MIDDLE: f32 = 29.0;
const META_MIDDLE: f32 = 66.0;
const HEADINGS_MIDDLE: f32 = 92.0;
/// Top of the departure rows, directly under the column headings.
const ROWS_TOP: f32 = 104.0;
const MIN_ROW: f32 = 52.0;
const BADGE_WIDTH: f32 = 80.0;
/// Weight of the red line through a cancelled departure.
const CANCEL_STROKE: f32 = 4.0;
/// Red bars at both ends of a row to leave for now: width and the gap to
/// the row's top and bottom.
const URGENT_BAR: f32 = 8.0;
const URGENT_INSET: f32 = 6.0;
const BADGE_HEIGHT: f32 = 38.0;
const WALK_X: f32 = 662.0;
/// Top of the notice block when the stop has service notices.
const NOTICE_TOP: f32 = 378.0;
const NOTICE_LINES: usize = 3;
const LANDSCAPE_NOTICE: NoticeStyle = NoticeStyle {
    width: WIDTH as f32,
    height: HEIGHT as f32 - NOTICE_TOP,
    left: LEFT,
    right: RIGHT,
    text_left: LEFT + 34.0,
    title_middle: 20.0,
    title_size: LABEL,
    heading_height: 33.0,
    body_middle: 47.0,
    body_size: SMALL,
    line_height: 23.0,
    counter_gap: 16.0,
};

// ---------------------------------------------------------------------------
// State

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
enum Walk {
    /// Whole minutes you can still wait before leaving (at least 1).
    Countdown(i64),
    /// The last minute before leaving.
    Now,
    /// The first minutes after it (`run_minutes`, usually one).
    Run,
    Late,
}

/// Leaving at 14:30 shows "2 min" from 14:27, "1 min" from 14:28, NOW from
/// 14:29, RUN from 14:30 for `run` minutes (by default until 14:31), and
/// "too late" after that until the departure has gone. States change on the
/// minute; with `run` 0 NOW turns straight into "too late".
fn walk_state(departure: &Departure, now: Time, minutes: u16, run: u16) -> Option<Walk> {
    if departure.cancelled {
        return None;
    }
    let left =
        (departure.effective() - TimeDelta::minutes(i64::from(minutes)) - now).num_milliseconds();
    let run = i64::from(run) * 60_000;
    Some(match left {
        60_001.. => Walk::Countdown((left + 59_999) / 60_000 - 1),
        1..=60_000 => Walk::Now,
        _ if left > -run => Walk::Run,
        _ => Walk::Late,
    })
}

/// Switches from sitting at the exact walking lead time, independent of the countdown label.
fn sitting(row: &Departure, now: Time, walk_minutes: u16, lead_minutes: u16) -> bool {
    now < row.effective() - TimeDelta::minutes(i64::from(walk_minutes) + i64::from(lead_minutes))
}

/// Whether `departure` reads "too late" at `now`: the leave time, `minutes`
/// before it, passed more than `run` minutes ago, and it has not gone yet.
pub fn too_late(departure: &Departure, now: Time, minutes: u16, run: u16) -> bool {
    departure.effective() > now && walk_state(departure, now, minutes, run) == Some(Walk::Late)
}

/// A hash of everything visible at `now`, so the web service can tell clients the frame has not changed.
pub fn key(data: Option<&Snapshot>, now: Time, pinned: Option<usize>) -> u64 {
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    now.timestamp().div_euclid(60).hash(&mut hash);
    if let Some(data) = data {
        let (index, page) = selection(data, now, pinned);
        data.updated_at.hash(&mut hash);
        index.hash(&mut hash);
        let board = &data.boards[index];
        let stale = now >= board.stale_at;
        stale.hash(&mut hash);
        if !board.notices.is_empty() {
            page.hash(&mut hash);
        }
        for row in &board.departures {
            let pending = row.effective() > now;
            pending.hash(&mut hash);
            if pending && !stale {
                board
                    .walk_minutes
                    .and_then(|minutes| {
                        walk_state(row, now, minutes, board.run_minutes).map(|state| {
                            (state, sitting(row, now, minutes, board.walk_lead_minutes))
                        })
                    })
                    .hash(&mut hash);
            }
        }
    }
    hash.finish()
}

fn selection(data: &Snapshot, now: Time, pinned: Option<usize>) -> (usize, u64) {
    pinned
        .map(|index| (index, now.timestamp().max(0) as u64 / 10))
        .unwrap_or_else(|| data.active(now))
}

/// How many pages the notices fill on the board.
pub fn notice_page_count(notices: &[Notice]) -> usize {
    notice_pages(notices).len()
}

/// Splits notices into pages of up to three wrapped lines. Lines are spread
/// evenly across a notice's pages, so no page ends up with a single word.
fn notice_pages(notices: &[Notice]) -> Vec<(&str, Vec<String>)> {
    notice_pages_at(
        notices,
        LANDSCAPE_NOTICE.right - LANDSCAPE_NOTICE.text_left,
        LANDSCAPE_NOTICE.body_size,
    )
}

/// [`notice_pages`] for lines `width` wide in text of `size`.
fn notice_pages_at(notices: &[Notice], width: f32, size: f32) -> Vec<(&str, Vec<String>)> {
    let mut pages = Vec::new();
    for notice in notices {
        let mut lines = Vec::new();
        let mut line = String::new();
        for word in notice.body.split_whitespace() {
            let next = if line.is_empty() {
                word.to_owned()
            } else {
                format!("{line} {word}")
            };
            if !line.is_empty() && text_width(&next, size, false) > width {
                lines.push(std::mem::take(&mut line));
                line = word.to_owned();
            } else {
                line = next;
            }
        }
        if !line.is_empty() {
            lines.push(line);
        }
        if lines.is_empty() {
            pages.push((notice.title.as_str(), Vec::new()));
        } else {
            // Spread lines evenly: 7 lines become 3 + 2 + 2, not 3 + 3 + 1.
            let count = lines.len().div_ceil(NOTICE_LINES);
            let (base, extra) = (lines.len() / count, lines.len() % count);
            let mut rest = lines.as_slice();
            for page in 0..count {
                let (now, later) = rest.split_at(base + usize::from(page < extra));
                pages.push((notice.title.as_str(), now.to_vec()));
                rest = later;
            }
        }
    }
    pages
}

// ---------------------------------------------------------------------------
// Options

/// How a frame is drawn, independent of the data shown.
#[derive(Clone, Copy, Debug, Default)]
pub struct Options {
    /// Pixel density: 1 (panel resolution, also for 0) up to `MAX_SCALE`.
    pub scale: usize,
    /// Grey-level anti-aliased output for browsers (`Frame::rgb`) instead of
    /// the panel's exact pixels.
    pub smooth: bool,
    /// Output resolution at density 1; the layout is drawn to fit it.
    pub resolution: Resolution,
    /// Palette to draw in instead of the configured one, for a panel that
    /// cannot show the configured colours.
    pub palette: Option<Palette>,
    /// Notice page to show instead of the one the clock selects, so a panel
    /// turns pages only when it refreshes in colour anyway.
    pub page: Option<u64>,
    /// For a panel that is not refreshing every minute: no clock, and the
    /// time to leave instead of the minutes until then, so nothing shown
    /// goes out of date between refreshes.
    pub calm: bool,
    /// Keep rows that read "too late" even where the stop removes them:
    /// the panel removes them itself, with its next full refresh.
    pub keep_too_late: bool,
    /// Height in layout pixels for a taller board in a browser, with more
    /// rows (at least [`HEIGHT`]); the panel's is fixed.
    pub height: Option<f32>,
    /// For a browser that animates: no pictograms where it draws moving
    /// figures.
    pub animated: bool,
    /// For a browser that tints urgent rows itself: no red bars at their
    /// ends.
    pub tinted: bool,
    /// Departure rows skipped at the top, for a browser board scrolled down
    /// to later departures; 0 on the panel.
    pub row_offset: usize,
}

// ---------------------------------------------------------------------------
// Layout

/// A box on the board, in layout units (800 × 480 at density 1).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    /// Left edge.
    pub x: f32,
    /// Top edge.
    pub y: f32,
    /// Width.
    pub width: f32,
    /// Height.
    pub height: f32,
}

/// How urgently a row asks to go: red bars at its ends on the panel, a
/// tint in the browser.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Urgency {
    /// Two minutes or one minute left.
    Soon,
    /// Leave now.
    Now,
    /// Run.
    Run,
}

/// How the figure in a "leave in" cell moves, for a browser to animate it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gait {
    /// The figure is seated until its configured walking lead time.
    Sit,
    /// Time to spare: walking, faster with fewer minutes left (1–10).
    Walk(u8),
    /// Leave now: a brisk walk.
    Hurry,
    /// Run.
    Run,
}

/// The pictogram of a "leave in" cell.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Walker {
    /// Where it is.
    pub icon: Rect,
    /// How it moves.
    pub gait: Gait,
}

/// A departure row on the board.
#[derive(Clone, Debug, PartialEq)]
pub struct RowBox {
    /// Identifies the departure across frames: line, destination and time.
    pub key: String,
    /// Top edge; the row spans the board's width.
    pub top: f32,
    /// Height.
    pub height: f32,
    /// How urgent the row is, if at all.
    pub urgency: Option<Urgency>,
    /// The "leave in" cell.
    pub leave: Option<Rect>,
    /// The pictogram in it, unless it reads "too late".
    pub walker: Option<Walker>,
    /// It reads "too late".
    pub late: bool,
}

/// Where things are on a frame, for a browser to animate between frames.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    /// Departure rows, top to bottom.
    pub rows: Vec<RowBox>,
    /// Rows that fit on the board.
    pub slots: usize,
    /// Upcoming departures that could be shown, scrolled or not.
    pub rows_total: usize,
    /// The departure list: below the column headings, above the notices.
    pub list: Rect,
    /// Text regions that may animate independently from the notice icon and page counter.
    pub notice_text: Option<NoticeText>,

    /// The data status pictogram (live, schedule, stale, offline).
    pub status: Option<Rect>,
    /// Whether the status is live data.
    pub live: bool,
    /// The clock.
    pub clock: Option<Rect>,
    /// The notice page shown and the number of pages (0 without notices).
    pub pages: (usize, usize),
    /// The frame's size in layout units.
    pub size: (f32, f32),
}

/// Independently composited parts of the notice text.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NoticeText {
    /// Heading area excluding the icon and page counter.
    pub heading: Rect,
    /// Message text area below the heading.
    pub body: Rect,
}

/// What the header placed where.
#[derive(Default)]
struct HeaderBoxes {
    status: Option<Rect>,
    live: bool,
    clock: Option<Rect>,
}

/// The date for the header, next to the clock: `21. Dez`.
pub(crate) fn day(now: Time, lang: Language) -> String {
    use chrono::Datelike;
    const DE: [&str; 12] = [
        "Jan", "Feb", "Mär", "Apr", "Mai", "Jun", "Jul", "Aug", "Sep", "Okt", "Nov", "Dez",
    ];
    const EN: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let local = now.with_timezone(&chrono_tz::Europe::Berlin);
    let month = local.month0() as usize;
    format!("{}. {}", local.day(), lang.pick(DE[month], EN[month]))
}

fn header(
    frame: &mut Frame,
    board: Option<&Board>,
    now: Time,
    lang: Language,
    (index, total): (usize, usize),
    calm: bool,
) -> HeaderBoxes {
    let mut boxes = HeaderBoxes::default();
    let text = |de, en| lang.pick(de, en);
    let station = board
        .map(|board| board.name.as_str())
        .unwrap_or(text("Abfahrten", "Departures"));

    // Stop sign roundel ("H" for Haltestelle), clock, and station name.
    const ROUNDEL: f32 = 18.0;
    frame.circle(LEFT + ROUNDEL, TITLE_MIDDLE, ROUNDEL, BLACK);
    frame.text_centered(
        "H",
        LEFT + ROUNDEL,
        TITLE_MIDDLE,
        Text {
            color: WHITE,
            ..bold(BADGE)
        },
    );
    // Without per-minute refreshes, a clock would show the wrong time.
    let mut name_right = RIGHT;
    if !calm {
        let time = clock(now);
        frame.text(
            &time,
            RIGHT,
            TITLE_MIDDLE,
            Text {
                align: Align::Right,
                ..bold(TITLE)
            },
        );
        let width = text_width(&time, TITLE, true);
        boxes.clock = Some(Rect {
            x: RIGHT - width - 4.0,
            y: TITLE_MIDDLE - TITLE / 2.0 - 4.0,
            width: width + 8.0,
            height: TITLE + 8.0,
        });
        // The date on the same line, before the clock.
        let date = day(now, lang);
        let date_right = RIGHT - width - 14.0;
        frame.text(
            &date,
            date_right,
            TITLE_MIDDLE + 2.0,
            Text {
                align: Align::Right,
                ..regular(LABEL)
            },
        );
        name_right = date_right - text_width(&date, LABEL, false) - 24.0;
    }
    let name_left = LEFT + 2.0 * ROUNDEL + 12.0;
    frame.text(
        station,
        name_left,
        TITLE_MIDDLE,
        Text {
            width: name_right - name_left,
            min_size: 30.0,
            ..bold(TITLE)
        },
    );
    let Some(board) = board else { return boxes };

    // Right side of the meta row, laid out from the right edge:
    // [rotation dots]  [status icon] status  [clock icon] Stand 18:30
    let stale = now >= board.stale_at;
    let live = board
        .departures
        .iter()
        .any(|row| row.effective() > now && row.predicted_at.is_some());
    let live_label = board.live_label(lang);
    let (icon, status, color) = match board.source {
        Source::Ding if stale => (Icon::Notice, text("Daten veraltet", "Stale data"), ACCENT),
        Source::Ding if live => (Icon::Signal, live_label.as_str(), BLACK),
        Source::Ding => (Icon::Schedule, text("Fahrplan", "Schedule"), BLACK),
        Source::Timetable => (
            Icon::Schedule,
            text("Offline · Fahrplan", "Offline · Schedule"),
            ACCENT,
        ),
        Source::Unavailable => (Icon::Offline, "Offline", ACCENT),
    };
    const ICON_GAP: f32 = 4.0;
    const GROUP_GAP: f32 = 18.0;
    let icon_top = META_MIDDLE - ICON / 2.0;
    let mut right = RIGHT;
    if let Some(update) = board.pull.succeeded_at {
        let label = format!("{} {}", text("Stand", "Updated"), clock(update));
        frame.text(
            &label,
            right,
            META_MIDDLE,
            Text {
                align: Align::Right,
                ..regular(SMALL)
            },
        );
        right -= text_width(&label, SMALL, false) + ICON_GAP + ICON;
        frame.icon(Icon::Clock, right.round(), icon_top, ICON, BLACK);
        right -= GROUP_GAP;
    }
    frame.text(
        status,
        right,
        META_MIDDLE,
        Text {
            align: Align::Right,
            color,
            ..bold(SMALL)
        },
    );
    right -= text_width(status, SMALL, true) + ICON_GAP + ICON;
    frame.icon(icon, right.round(), icon_top, ICON, color);
    boxes.status = Some(Rect {
        x: right.round(),
        y: icon_top,
        width: ICON,
        height: ICON,
    });
    boxes.live = !stale && live && board.source == Source::Ding;
    right -= GROUP_GAP;
    if total > 1 {
        right = frame.dots(right, META_MIDDLE, index, total, BLACK) - GROUP_GAP;
    }

    // Left side: served lines as small badges, then the walking time.
    let walk = board
        .walk_minutes
        .map(|minutes| format!("{minutes} {}", text("min zu Fuß", "min walk")));
    let walk_width = walk
        .as_deref()
        .map_or(0.0, |walk| ICON + ICON_GAP + text_width(walk, SMALL, false));
    let limit = right
        - if walk.is_some() {
            walk_width + GROUP_GAP
        } else {
            0.0
        };
    const PILL_HEIGHT: f32 = 26.0;
    const PILL_GAP: f32 = 6.0;
    let pill = |line: &str| (text_width(line, CAPTION, true).ceil() + 16.0).max(PILL_HEIGHT);
    let mut left = LEFT;
    for (shown, line) in board.lines.iter().enumerate() {
        let rest = board.lines.len() - shown - 1;
        let more = if rest > 0 {
            text_width(&format!("+{rest}"), SMALL, true) + PILL_GAP
        } else {
            0.0
        };
        let width = pill(line);
        if left + width + more > limit {
            let label = format!("+{}", rest + 1);
            frame.text(&label, left, META_MIDDLE, bold(SMALL));
            left += text_width(&label, SMALL, true) + PILL_GAP;
            break;
        }
        frame.badge(
            left,
            META_MIDDLE - PILL_HEIGHT / 2.0,
            width,
            PILL_HEIGHT,
            BLACK,
        );
        frame.text_centered(
            line,
            left + width / 2.0,
            META_MIDDLE,
            Text {
                color: WHITE,
                ..bold(CAPTION)
            },
        );
        left += width + PILL_GAP;
    }
    if let Some(walk) = walk {
        let x = if left > LEFT {
            left - PILL_GAP + GROUP_GAP
        } else {
            LEFT
        };
        frame.icon(Icon::Walk, x.round(), icon_top, ICON, BLACK);
        frame.text(
            &walk,
            x.round() + ICON + ICON_GAP,
            META_MIDDLE,
            regular(SMALL),
        );
    }
    boxes
}

/// Horizontal positions of the row columns.
struct Columns {
    destination: f32,
    platform: f32,
    planned: f32,
    status: f32,
    status_width: f32,
}

impl Columns {
    fn new(walking: bool) -> Self {
        if walking {
            Self {
                destination: LEFT + BADGE_WIDTH + 16.0,
                platform: 476.0,
                planned: 572.0,
                status: 620.0,
                status_width: 76.0,
            }
        } else {
            Self {
                destination: LEFT + BADGE_WIDTH + 16.0,
                platform: 566.0,
                planned: 670.0,
                status: 732.0,
                status_width: 92.0,
            }
        }
    }
}

/// Where the departure list sits on a panel, in device pixels, so refresh
/// planning can keep rows consistent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListLayout {
    /// First row of the list, its heading rule included.
    pub top: usize,
    /// Left edge of the "leave in" column.
    pub walk_left: usize,
}

/// Where the departure list sits at `resolution`.
pub fn list_layout(resolution: Resolution) -> ListLayout {
    let factor = resolution.factor();
    ListLayout {
        top: ((ROWS_TOP - STROKE) * factor).floor() as usize,
        walk_left: ((WALK_X - 2.0) * factor).floor() as usize,
    }
}

/// Renders the still design at panel resolution.
pub fn render(
    data: Option<&Snapshot>,
    now: Time,
    pinned: Option<usize>,
    fallback: (Language, Palette),
) -> Frame {
    render_with(data, now, pinned, fallback, Options::default())
}

/// A black-and-white test card of `width` × `height` panel pixels (layout
/// pixels at scale 1): a frame, stripes and `lines` of text, for checking
/// that partial refreshes draw and remove new content.
pub fn test_card(width: usize, height: usize, lines: &[&str]) -> Vec<u8> {
    let (w, h) = (width as f32, height as f32);
    let mut frame = Frame::sized(Palette::Monochrome, 1.0, w, h);
    for (x, y, rw, rh) in [
        (0.0, 0.0, w, 4.0),
        (0.0, h - 4.0, w, 4.0),
        (0.0, 0.0, 4.0, h),
        (w - 4.0, 0.0, 4.0, h),
    ] {
        frame.rect(x, y, rw, rh, BLACK);
    }
    // Stripes along the left edge, every other one black.
    let mut y = 12.0;
    while y + 8.0 < h - 8.0 {
        frame.rect(12.0, y, 32.0, 8.0, BLACK);
        y += 16.0;
    }
    let step = (h - 16.0) / lines.len().max(1) as f32;
    for (index, line) in lines.iter().enumerate() {
        frame.text(
            line,
            60.0,
            8.0 + step * (index as f32 + 0.5),
            Text {
                width: w - 72.0,
                min_size: SMALL,
                ..bold(LABEL)
            },
        );
    }
    frame.pixels
}

/// Renders the board with explicit options. Layout and the black/white/red
/// palette never depend on the options; only pixel density and output size do.
pub fn render_with(
    data: Option<&Snapshot>,
    now: Time,
    pinned: Option<usize>,
    fallback: (Language, Palette),
    options: Options,
) -> Frame {
    render_layout(data, now, pinned, fallback, options).0
}

/// Like [`render_with`], and also where the rows, notices and status are,
/// so a browser can animate from one frame to the next.
pub fn render_layout(
    data: Option<&Snapshot>,
    now: Time,
    pinned: Option<usize>,
    fallback: (Language, Palette),
    options: Options,
) -> (Frame, Layout) {
    let (lang, palette) = data
        .map(|data| (data.language, data.palette))
        .unwrap_or(fallback);
    let palette = options.palette.unwrap_or(palette);
    let selected = data.map(|data| {
        let (index, page) = selection(data, now, pinned);
        let page = options.page.unwrap_or(page);
        (&data.boards[index], index, data.boards.len(), page)
    });
    // Stale data read "as scheduled", not with old delays.
    let shown = selected.map(|(board, _, _, _)| board.as_shown(now));
    let board = shown.as_deref();
    let density = options.scale.clamp(1, MAX_SCALE) as f32 * options.resolution.factor();
    let height = options
        .height
        .map_or(HEIGHT as f32, |height| height.round().max(HEIGHT as f32));
    let notice_top = height - LANDSCAPE_NOTICE.height;
    let mut frame = Frame::sized(palette, density, WIDTH as f32, height);
    if options.smooth {
        frame = frame.smooth();
    }
    let boxes = header(
        &mut frame,
        board,
        now,
        lang,
        selected.map_or((0, 0), |(_, index, total, _)| (index, total)),
        options.calm,
    );
    let mut layout = Layout {
        status: boxes.status,
        live: boxes.live,
        clock: boxes.clock,
        size: (WIDTH as f32, height),
        ..Layout::default()
    };
    let text = |de, en| lang.pick(de, en);
    let walking = board.is_none_or(|board| board.walk_minutes.is_some());
    let columns = Columns::new(walking);
    let heading = |frame: &mut Frame, x, label, align| {
        frame.text(
            label,
            x,
            HEADINGS_MIDDLE,
            Text {
                align,
                ..bold(CAPTION)
            },
        );
    };
    heading(
        &mut frame,
        LEFT + BADGE_WIDTH / 2.0,
        text("Linie", "Line"),
        Align::Center,
    );
    heading(
        &mut frame,
        columns.destination,
        text("Richtung", "Destination"),
        Align::Left,
    );
    heading(
        &mut frame,
        columns.platform,
        text("Steig", "Bay"),
        Align::Center,
    );
    heading(
        &mut frame,
        columns.planned,
        text("Plan", "Planned"),
        Align::Right,
    );
    heading(&mut frame, columns.status, "Live", Align::Center);
    if walking {
        heading(
            &mut frame,
            WALK_X + (RIGHT - WALK_X) / 2.0,
            if options.calm {
                text("Los um", "Leave at")
            } else {
                text("Los in", "Leave in")
            },
            Align::Center,
        );
    }
    frame.rect(LEFT, ROWS_TOP - STROKE, RIGHT - LEFT, STROKE, BLACK);

    let notices = board
        .map(|board| board.notices.as_slice())
        .unwrap_or_default();
    let bottom = if notices.is_empty() {
        height
    } else {
        notice_top - STROKE
    };
    // Rows share the free height evenly, so the board always fills the panel.
    let slots = ((bottom - ROWS_TOP) / MIN_ROW).floor().max(1.0);
    let row_height = ((bottom - ROWS_TOP) / slots).floor();
    layout.list = Rect {
        x: 0.0,
        y: ROWS_TOP,
        width: WIDTH as f32,
        height: bottom - ROWS_TOP,
    };
    // The collector stores departures in board order. Rows that read "too
    // late" leave early where the stop asks for it (leave states show only
    // with current data).
    let removes = board.and_then(|board| {
        (board.too_late == TooLate::Remove && !options.keep_too_late && now < board.stale_at)
            .then_some(board.walk_minutes)
            .flatten()
    });
    let run = board.map_or(crate::config::DEFAULT_RUN_MINUTES, |board| {
        board.run_minutes
    });
    let rows: Vec<&Departure> = board
        .into_iter()
        .flat_map(|board| &board.departures)
        .filter(|row| row.effective() > now)
        .filter(|row| removes.is_none_or(|minutes| !too_late(row, now, minutes, run)))
        .collect();
    layout.slots = slots as usize;
    layout.rows_total = rows.len();
    let mut visible = 0;
    for (index, row) in rows
        .into_iter()
        .skip(options.row_offset)
        .take(slots as usize)
        .enumerate()
    {
        visible += 1;
        let y = ROWS_TOP + index as f32 * row_height;
        let middle = (y + row_height / 2.0).round();
        if index > 0 {
            let x = columns.destination - 6.0;
            frame.rect(x, y, RIGHT - x, 1.0, BLACK);
        }
        departure_row(&mut frame, row, &columns, middle, lang);
        let mut placed = RowBox {
            key: format!(
                "{}|{}|{}",
                row.line,
                row.destination,
                row.planned_at.timestamp()
            ),
            top: y,
            height: row_height,
            urgency: None,
            leave: None,
            walker: None,
            late: false,
        };
        if let Some((state, minutes)) = board
            .filter(|board| now < board.stale_at)
            .and_then(|board| board.walk_minutes)
            .and_then(|minutes| Some((walk_state(row, now, minutes, run)?, minutes)))
        {
            // Calm: the time to leave, which stays right between refreshes.
            let leave_at = (options.calm && matches!(state, Walk::Countdown(_)))
                .then(|| clock(row.effective() - TimeDelta::minutes(i64::from(minutes))));
            placed.urgency = match state {
                _ if options.calm => None,
                Walk::Countdown(1..=2) => Some(Urgency::Soon),
                Walk::Now => Some(Urgency::Now),
                Walk::Run => Some(Urgency::Run),
                _ => None,
            };
            placed.leave = Some(Rect {
                x: WALK_X,
                y: middle - BADGE_HEIGHT / 2.0,
                width: RIGHT - WALK_X,
                height: BADGE_HEIGHT,
            });
            placed.late = state == Walk::Late;
            placed.walker = walk_cell(
                &mut frame,
                state,
                (WALK_X, RIGHT - WALK_X),
                middle,
                lang,
                leave_at,
                options.animated,
                sitting(
                    row,
                    now,
                    minutes,
                    board.map_or(crate::config::DEFAULT_WALK_LEAD_MINUTES, |board| {
                        board.walk_lead_minutes
                    }),
                ),
            );
        }
        if placed.urgency.is_some() && !options.tinted {
            urgent_bars(&mut frame, y, row_height, WIDTH as f32, URGENT_BAR);
        }
        layout.rows.push(placed);
    }
    if visible == 0 {
        empty_state(
            &mut frame,
            board,
            (WIDTH as f32 / 2.0, (ROWS_TOP + bottom) / 2.0),
            lang,
        );
    }
    if !notices.is_empty() {
        let page = selected.map_or(0, |(_, _, _, page)| page as usize);
        let (pages, text) = notice_block(&mut frame, notices, page, notice_top, LANDSCAPE_NOTICE);
        layout.pages = pages;
        layout.notice_text = Some(text);
    }
    (frame, layout)
}

fn departure_row(
    frame: &mut Frame,
    row: &Departure,
    columns: &Columns,
    middle: f32,
    lang: Language,
) {
    // Line badge: [pictogram] number, the number centred in the space left over.
    let top = middle - BADGE_HEIGHT / 2.0;
    frame.badge(LEFT, top, BADGE_WIDTH, BADGE_HEIGHT, BLACK);
    let (number_x, number_width) = if let Some(vehicle) = row.vehicle {
        const PAD: f32 = 8.0;
        frame.icon(vehicle.into(), LEFT + PAD, middle - ICON / 2.0, ICON, WHITE);
        let area = LEFT + PAD + ICON;
        let end = LEFT + BADGE_WIDTH - 4.0;
        (area + (end - area) / 2.0, end - area - 4.0)
    } else {
        (LEFT + BADGE_WIDTH / 2.0, BADGE_WIDTH - 12.0)
    };
    frame.text_centered(
        &row.line,
        number_x,
        middle,
        Text {
            color: WHITE,
            width: number_width,
            min_size: CAPTION,
            ..bold(BADGE)
        },
    );
    frame.text(
        &row.destination,
        columns.destination,
        middle,
        Text {
            width: columns.platform - 30.0 - columns.destination,
            min_size: LABEL,
            ..bold(ROW)
        },
    );
    // Platform sign: outlined badge.
    if !row.platform.is_empty() && row.platform != "–" {
        let width = (text_width(&row.platform, LABEL, true).ceil() + 18.0).clamp(36.0, 58.0);
        frame.badge_outline(
            (columns.platform - width / 2.0).round(),
            middle - 17.0,
            width,
            34.0,
            BLACK,
        );
        frame.text_centered(
            &row.platform,
            columns.platform,
            middle,
            Text {
                width: width - 10.0,
                min_size: CAPTION,
                ..bold(LABEL)
            },
        );
    }
    let planned = clock(row.planned_at);
    frame.text(
        &planned,
        columns.planned,
        middle,
        Text {
            align: Align::Right,
            ..bold(ROW)
        },
    );
    if row.cancelled {
        // One line through line, destination, platform and time;
        // "cancelled" stays readable next to it.
        let path = segment(LEFT - 4.0, middle, columns.planned + 4.0, middle);
        frame.stroke_path(path, CANCEL_STROKE, BLACK);
    }
    let (status, style) = status_text(row, lang, SMALL, LABEL);
    frame.text(
        &status,
        columns.status,
        middle,
        Text {
            align: Align::Center,
            width: columns.status_width,
            min_size: CAPTION,
            ..style
        },
    );
}

/// The live column: on time, a delay or early departure, cancelled, or as
/// scheduled; all black, so a panel updates it with a partial refresh.
/// `small` for words, `large` for minutes.
fn status_text(row: &Departure, lang: Language, small: f32, large: f32) -> (String, Text) {
    let text = |de, en| lang.pick(de, en).to_owned();
    if row.cancelled {
        return (text("Fällt aus", "Cancelled"), bold(small));
    }
    match row.delay_minutes() {
        // Without live data nothing says the departure is on time.
        None => (text("laut Plan", "as scheduled"), regular(small)),
        Some(0) => (text("pünktlich", "on time"), regular(small)),
        // Early departures are as important as late ones: leave sooner or
        // miss them. A real minus sign, as wide as the plus.
        Some(delay) => {
            let sign = if delay > 0 { '+' } else { '\u{2212}' };
            (format!("{sign}{} min", delay.unsigned_abs()), bold(large))
        }
    }
}

/// Red bars at both ends of a row to leave for now (`width`: the board's).
/// Nothing else is drawn there, so the row's content updates with partial
/// refreshes while the bars stay; they only change when the row starts or
/// stops being urgent, or moves.
fn urgent_bars(frame: &mut Frame, top: f32, height: f32, width: f32, bar: f32) {
    let (y, h) = (
        (top + URGENT_INSET).round(),
        (height - 2.0 * URGENT_INSET).round(),
    );
    let edge = ((LEFT - bar) / 2.0).floor().max(2.0);
    frame.rect(edge, y, bar, h, ACCENT);
    frame.rect(width - edge - bar, y, bar, h, ACCENT);
}

/// The "leave in" cell: countdown, NOW, RUN or too late, with its
/// pictogram, all black. Urgent rows get red bars at both ends instead (see
/// [`urgent_bars`]).
#[allow(clippy::too_many_arguments)]
fn walk_cell(
    frame: &mut Frame,
    state: Walk,
    (cell_x, width): (f32, f32),
    middle: f32,
    lang: Language,
    leave_at: Option<String>,
    animated: bool,
    seated: bool,
) -> Option<Walker> {
    let text = |de, en| lang.pick(de, en);
    let calm = leave_at.is_some();
    let waiting = if seated { Icon::Sit } else { Icon::Walk };
    let (icon, label) = match (state, leave_at) {
        (Walk::Countdown(_), Some(at)) => (waiting, at),
        (_, Some(at)) => (Icon::Walk, at),
        (Walk::Countdown(minutes), None) => (waiting, format!("{minutes} min")),
        (Walk::Now, None) => (
            if seated { Icon::Sit } else { Icon::Now },
            text("JETZT", "NOW").to_owned(),
        ),
        (Walk::Run, None) => (Icon::Run, text("RENN", "RUN").to_owned()),
        (Walk::Late, None) => (Icon::Late, text("zu knapp", "too late").to_owned()),
    };
    let style = match state {
        Walk::Late => regular(SMALL),
        _ => bold(LABEL),
    };
    const GAP: f32 = 4.0;
    // Pictogram and label centred together as one group.
    let (x0, _, x1, _) = ink(&label, style.size, style.bold).unwrap_or_default();
    let group = ICON + GAP + (x1 - x0);
    let left = (cell_x + (width - group) / 2.0).round();
    frame.text_centered(&label, left + ICON + GAP + (x1 - x0) / 2.0, middle, style);
    let gait = match state {
        Walk::Late => None,
        _ if calm => None,
        Walk::Countdown(_) | Walk::Now if seated => Some(Gait::Sit),
        Walk::Countdown(minutes) => Some(Gait::Walk(minutes.clamp(1, 10) as u8)),
        Walk::Now => Some(Gait::Hurry),
        Walk::Run => Some(Gait::Run),
    };
    // Animated, the browser draws moving figures in place of pictograms.
    if !(animated && gait.is_some()) {
        frame.icon(icon, left, middle - ICON / 2.0, ICON, BLACK);
    }
    Some(Walker {
        icon: Rect {
            x: left,
            y: middle - ICON / 2.0,
            width: ICON,
            height: ICON,
        },
        gait: gait?,
    })
}

fn empty_state(
    frame: &mut Frame,
    board: Option<&Board>,
    (center, middle): (f32, f32),
    lang: Language,
) {
    let text = |de, en| lang.pick(de, en);
    let message = if board.is_none() {
        text("Warte auf Abfahrtsdaten", "Waiting for departure data")
    } else if board.is_some_and(|board| board.source == Source::Unavailable) {
        text(
            "Noch kein Offline-Fahrplan gespeichert",
            "No offline timetable saved yet",
        )
    } else {
        text("Keine passenden Abfahrten", "No matching departures")
    };
    const SIZE: f32 = 48.0;
    let middle = middle.round();
    frame.icon(Icon::Tram, center - SIZE / 2.0, middle - 66.0, SIZE, BLACK);
    frame.text(
        message,
        center,
        middle + 8.0,
        Text {
            align: Align::Center,
            ..bold(BADGE)
        },
    );
}

#[derive(Clone, Copy)]
struct NoticeStyle {
    width: f32,
    height: f32,
    left: f32,
    right: f32,
    text_left: f32,
    title_middle: f32,
    title_size: f32,
    heading_height: f32,
    body_middle: f32,
    body_size: f32,
    line_height: f32,
    counter_gap: f32,
}

fn notice_block(
    frame: &mut Frame,
    notices: &[Notice],
    page: usize,
    top: f32,
    style: NoticeStyle,
) -> ((usize, usize), NoticeText) {
    let width = style.right - style.text_left;
    let pages = notice_pages_at(notices, width, style.body_size);
    let total = pages.len();
    let page = page % total;
    let (title, lines) = &pages[page];
    let title_middle = top + style.title_middle;
    frame.rect(
        style.left,
        top - STROKE,
        style.right - style.left,
        STROKE,
        BLACK,
    );
    frame.icon(
        Icon::Notice,
        style.left,
        title_middle - ICON / 2.0,
        ICON,
        ACCENT,
    );
    let title_right = notice_counter(
        frame,
        page,
        total,
        style.right,
        title_middle,
        style.body_size,
        style.counter_gap,
    );
    frame.text(
        title,
        style.text_left,
        title_middle,
        Text {
            width: title_right - style.text_left,
            min_size: style.body_size,
            color: ACCENT,
            ..bold(style.title_size)
        },
    );
    for (index, line) in lines.iter().enumerate() {
        frame.text(
            line,
            style.text_left,
            top + style.body_middle + index as f32 * style.line_height,
            Text {
                width,
                ..regular(style.body_size)
            },
        );
    }
    (
        (page, total),
        NoticeText {
            heading: Rect {
                x: style.text_left,
                y: top,
                width: title_right - style.text_left,
                height: style.heading_height,
            },
            body: Rect {
                x: 0.0,
                y: top + style.heading_height,
                width: style.width,
                height: style.height - style.heading_height,
            },
        },
    )
}

/// Draws a stationary page counter and reserves the same width on every page.
fn notice_counter(
    frame: &mut Frame,
    page: usize,
    total: usize,
    right: f32,
    y: f32,
    size: f32,
    gap: f32,
) -> f32 {
    let counter = format!("{}/{}", page + 1, total);
    frame.text(
        &counter,
        right,
        y,
        Text {
            align: Align::Right,
            ..regular(size)
        },
    );
    let reserved = text_width(&format!("{total}/{total}"), size, false);
    right - reserved - gap
}

#[cfg(test)]
mod tests {
    use super::pictogram::*;
    use super::*;
    use crate::model::Vehicle;
    use crate::typeset::Target;

    fn inked(frame: &Frame) -> impl Iterator<Item = (usize, usize)> + '_ {
        frame
            .pixels
            .iter()
            .enumerate()
            .filter(|(_, pixel)| **pixel != WHITE)
            .map(|(index, _)| (index % frame.width, index / frame.width))
    }

    fn extent(frame: &Frame) -> Option<(usize, usize, usize, usize)> {
        inked(frame).fold(None, |extent, (x, y)| {
            Some(match extent {
                None => (x, y, x, y),
                Some((x0, y0, x1, y1)) => (x0.min(x), y0.min(y), x1.max(x), y1.max(y)),
            })
        })
    }

    #[test]
    fn inter_covers_german_and_english() {
        for ch in
            "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789ÄÖÜäöüßẞ„“–—…€£·".chars()
        {
            assert!(crate::typeset::covers(ch), "missing {ch}");
        }
    }

    #[test]
    fn every_pictogram_parses_and_stays_in_its_box() {
        for icon in Icon::ALL {
            let bounds = icon.path().bounds();
            // Material Symbols live in a 960-unit box with the origin at the bottom left.
            assert!(bounds.left() >= 0.0 && bounds.right() <= 960.0, "{icon:?}");
            assert!(bounds.top() >= -960.0 && bounds.bottom() <= 0.0, "{icon:?}");
            let mut frame = Frame::new(Palette::Tricolor, 1.0);
            frame.icon(icon, 100.0, 100.0, ICON, BLACK);
            let (x0, y0, x1, y1) = extent(&frame).expect("pictogram has ink");
            assert!(x0 >= 100 && y0 >= 100 && x1 < 124 && y1 < 124, "{icon:?}");
            assert!(inked(&frame).count() > 8, "{icon:?} is nearly empty");
        }
    }

    #[test]
    fn path_parser_handles_relative_and_smooth_commands() {
        let path = svg_path("M10 10h20v20H10Zm5 5q5-5 10 0t10 0").unwrap();
        let bounds = path.bounds();
        assert_eq!((bounds.left(), bounds.top()), (10.0, 10.0));
        assert_eq!((bounds.right(), bounds.bottom()), (35.0, 30.0));
        assert!(svg_path("M0 0 A1 1 0 0 0 1 1").is_none());
        assert_eq!(svg_number("1.5.5", &mut 0), Some(1.5));
    }

    #[test]
    fn cap_height_matches_inter() {
        // Sizes are line heights (ascent to descent, 1.21 em for Inter), so
        // Inter's 0.727-em cap height is 0.601 of the size.
        for (size, bold) in [(28.0, true), (18.0, false)] {
            let cap = cap_height(size, bold);
            assert!((cap / size - 0.601).abs() < 0.01, "{size}: {cap}");
        }
        let (_, top, _, bottom) = ink("Hg", 20.0, false).unwrap();
        assert!(
            top < 0.0 && bottom > 0.0,
            "ink is above and below the baseline"
        );
    }

    #[test]
    fn badge_text_is_centred_on_its_ink() {
        for value in ["2", "10", "N2", "RE5", "H", "A"] {
            let mut frame = Frame::new(Palette::Tricolor, 1.0);
            frame.text_centered(value, 400.0, 240.0, bold(BADGE));
            let (x0, y0, x1, y1) = extent(&frame).unwrap();
            // The ink's pixel centre is (x0 + x1 + 1) / 2 in continuous coordinates.
            let centre = ((x0 + x1 + 1) as f32 / 2.0, (y0 + y1 + 1) as f32 / 2.0);
            assert!((centre.0 - 400.0).abs() <= 1.0, "{value}: {centre:?}");
            assert!((centre.1 - 240.0).abs() <= 1.0, "{value}: {centre:?}");
        }
    }

    #[test]
    fn strokes_have_one_weight_and_outlines_match_badges() {
        let mut frame = Frame::new(Palette::Tricolor, 1.0);
        frame.stroke_path(segment(100.0, 100.0, 100.0, 140.0), STROKE, BLACK);
        frame.stroke_path(segment(200.0, 100.0, 260.0, 100.0), STROKE, BLACK);
        let across_vertical = (90..110)
            .filter(|&x| frame.pixels[120 * WIDTH + x] != WHITE)
            .count();
        let across_horizontal = (90..110)
            .filter(|&y| frame.pixels[y * WIDTH + 230] != WHITE)
            .count();
        assert_eq!((across_vertical, across_horizontal), (2, 2));
        let mut solid = Frame::new(Palette::Tricolor, 1.0);
        let mut outline = Frame::new(Palette::Tricolor, 1.0);
        solid.badge(100.0, 100.0, 40.0, 30.0, BLACK);
        outline.badge_outline(100.0, 100.0, 40.0, 30.0, BLACK);
        assert_eq!(extent(&solid), extent(&outline));
        assert_eq!(extent(&solid), Some((100, 100, 139, 129)));
    }

    #[test]
    fn frame_is_exact_size() {
        let frame = render(
            None,
            chrono::Utc::now(),
            None,
            (Language::En, Palette::Tricolor),
        );
        assert_eq!(frame.pixels.len(), WIDTH * HEIGHT);
        assert!(frame.pixels.iter().all(|index| *index <= ACCENT));
    }

    #[test]
    fn scaled_frames_keep_the_layout_at_higher_density() {
        let now = chrono::Utc::now();
        let fallback = (Language::En, Palette::Tricolor);
        let single = render(None, now, None, fallback);
        let options = |scale| Options {
            scale,
            smooth: false,
            ..Options::default()
        };
        let double = render_with(None, now, None, fallback, options(2));
        assert_eq!((double.width, double.height), (WIDTH * 2, HEIGHT * 2));
        assert_eq!(double.pixels.len(), WIDTH * HEIGHT * 4);
        assert_eq!(
            render_with(None, now, None, fallback, options(99)).width,
            WIDTH * MAX_SCALE
        );
        let ratio = inked(&double).count() as f64 / (4.0 * inked(&single).count() as f64);
        assert!((0.85..1.15).contains(&ratio), "{ratio}");
    }

    #[test]
    fn countdown_transitions_have_intended_boundaries() {
        // Leave at 14:30 for a 14:35 departure with 5 minutes to walk.
        let at = |time: &str| -> Time { format!("2026-12-12T{time}Z").parse().unwrap() };
        let depart = Departure {
            line: "2".into(),
            destination: "Kuhberg".into(),
            platform: "A".into(),
            vehicle: None,
            planned_at: at("14:35:00"),
            predicted_at: None,
            cancelled: false,
        };
        let state = |time| walk_state(&depart, at(time), 5, 1).unwrap();
        for (time, expected) in [
            ("14:20:00", Walk::Countdown(9)),
            ("14:26:59", Walk::Countdown(3)),
            ("14:27:00", Walk::Countdown(2)),
            ("14:27:59", Walk::Countdown(2)),
            ("14:28:00", Walk::Countdown(1)),
            ("14:28:59", Walk::Countdown(1)),
            ("14:29:00", Walk::Now),
            ("14:29:59", Walk::Now),
            ("14:30:00", Walk::Run),
            ("14:30:59", Walk::Run),
            ("14:31:00", Walk::Late),
            ("14:34:00", Walk::Late),
        ] {
            assert_eq!(state(time), expected, "{time}");
        }
        let cancelled = Departure {
            cancelled: true,
            ..depart.clone()
        };
        assert!(walk_state(&cancelled, at("14:29:00"), 5, 1).is_none());
        // A longer run: RUN until 14:33, then too late; none: straight on.
        let long = |time| walk_state(&depart, at(time), 5, 3).unwrap();
        assert_eq!(long("14:32:59"), Walk::Run);
        assert_eq!(long("14:33:00"), Walk::Late);
        assert_eq!(walk_state(&depart, at("14:30:00"), 5, 0), Some(Walk::Late));
    }

    #[test]
    fn characters_normalized_before_pixel_rendering() {
        let mut composed = Frame::new(Palette::Tricolor, 1.0);
        let mut decomposed = Frame::new(Palette::Tricolor, 1.0);
        composed.text("Universität Süd", 24.0, 40.0, bold(18.0));
        decomposed.text("Universita\u{308}t Su\u{308}d", 24.0, 40.0, bold(18.0));
        assert_eq!(composed.pixels, decomposed.pixels);
    }

    #[test]
    fn monochrome_maps_every_red_primitive_to_black() {
        let mut frame = Frame::new(Palette::Monochrome, 1.0);
        frame.rect(10.0, 10.0, 4.0, 4.0, ACCENT);
        frame.text(
            "RENN",
            100.0,
            20.0,
            Text {
                color: ACCENT,
                ..bold(20.0)
            },
        );
        frame.icon(Icon::Notice, 200.0, 10.0, ICON, ACCENT);
        frame.badge(300.0, 10.0, 40.0, 30.0, ACCENT);
        assert!(frame.pixels.contains(&BLACK));
        assert!(!frame.pixels.contains(&ACCENT));
    }

    fn sample(now: Time, walk: Option<u16>, seconds_to_go: i64) -> Snapshot {
        let departure = Departure {
            line: "2".into(),
            destination: "Kuhberg".into(),
            platform: "A".into(),
            vehicle: Some(Vehicle::Tram),
            planned_at: now + TimeDelta::seconds(seconds_to_go),
            predicted_at: Some(now + TimeDelta::seconds(seconds_to_go)),
            cancelled: false,
        };
        Snapshot {
            schema: crate::model::DATA_SCHEMA.into(),
            version: crate::model::DATA_VERSION,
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
                walk_minutes: walk,
                walk_lead_minutes: crate::config::DEFAULT_WALK_LEAD_MINUTES,
                run_minutes: crate::config::DEFAULT_RUN_MINUTES,
                too_late: Default::default(),
                source: Source::Ding,
                stale_at: now + TimeDelta::minutes(5),
                timetable_through: None,
                lines: vec!["2".into()],
                departures: vec![departure],
                notices: Vec::new(),
                pull: Default::default(),
                live_missing: Vec::new(),
            }],
            requests: Default::default(),
            sources: Default::default(),
        }
    }

    #[test]
    fn the_test_card_is_black_and_white_with_its_text() {
        let card = test_card(400, 96, &["Test 14:55:00"]);
        assert_eq!(card.len(), 400 * 96);
        assert!(card.iter().all(|pixel| *pixel == BLACK || *pixel == WHITE));
        // Frame, stripes and text all ink the card.
        assert_eq!(card[0], BLACK);
        let inked = card.iter().filter(|pixel| **pixel == BLACK).count();
        assert!(inked > 2_000 && inked < 400 * 96 / 2, "{inked}");
    }

    #[test]
    fn a_scrolled_board_starts_at_later_departures() {
        let now: Time = "2026-12-11T17:00:00Z".parse().unwrap();
        let mut data = sample(now, None, 120);
        let first = data.boards[0].departures[0].clone();
        data.boards[0].departures = (0..30)
            .map(|index| Departure {
                planned_at: first.planned_at + TimeDelta::minutes(index),
                predicted_at: None,
                ..first.clone()
            })
            .collect();
        let fallback = (Language::De, Palette::Tricolor);
        for portrait in [false, true] {
            let layout = |row_offset| {
                let options = Options {
                    row_offset,
                    ..Options::default()
                };
                if portrait {
                    render_portrait(Some(&data), now, Some(0), fallback, options, 900.0).1
                } else {
                    render_layout(Some(&data), now, Some(0), fallback, options).1
                }
            };
            let (top, scrolled) = (layout(0), layout(3));
            assert_eq!(top.rows_total, 30);
            assert!(top.slots > 3 && top.rows.len() == top.slots);
            assert_eq!(scrolled.rows[0].key, top.rows[3].key);
            // Past the end, only the last departures remain.
            assert_eq!(layout(29).rows.len(), 1);
        }
    }

    #[test]
    fn a_cancelled_departure_is_struck_through_across_the_whole_row() {
        let now: Time = "2026-12-11T17:00:00Z".parse().unwrap();
        let mut data = sample(now, None, 900);
        data.boards[0].departures[0].cancelled = true;
        let frame = render(Some(&data), now, None, (Language::De, Palette::Tricolor));
        let columns = Columns::new(false);
        let thickness = |x: f32, ink: u8| {
            (ROWS_TOP as usize..ROWS_TOP as usize + 52)
                .filter(|&y| frame.pixels[y * WIDTH + x as usize] == ink)
                .count()
        };
        // A black line of even weight from before the line badge to after
        // the time, where nothing else is drawn; black, so a partial
        // refresh can draw and remove it.
        for x in [LEFT - 2.0, columns.destination - 4.0, columns.planned + 2.0] {
            assert_eq!(thickness(x, BLACK), CANCEL_STROKE as usize, "at x = {x}");
        }
        // It ends after the time, so "cancelled" stays readable; the row
        // has no red at all.
        assert_eq!(thickness(columns.planned + 8.0, BLACK), 0);
        assert!((0..WIDTH).all(|x| thickness(x as f32, ACCENT) == 0));
    }

    #[test]
    fn calm_boards_show_leave_times_and_no_clock() {
        let now: Time = "2026-12-11T17:00:00Z".parse().unwrap();
        let fallback = (Language::De, Palette::Tricolor);
        // Leaving in 20 minutes (17:20) for a departure at 17:25.
        let data = sample(now, Some(5), 25 * 60);
        let draw = |calm, at: Time| {
            let options = Options {
                calm,
                ..Options::default()
            };
            render_with(Some(&data), at, None, fallback, options).pixels
        };
        let header = |pixels: &[u8]| -> Vec<u8> {
            (0..50)
                .flat_map(|y| pixels[y * WIDTH + 600..y * WIDTH + 780].to_vec())
                .collect()
        };
        // The clock is there normally, and gone when calm.
        let normal = draw(false, now);
        let calm = draw(true, now);
        assert!(header(&normal).contains(&BLACK));
        assert!(!header(&calm).contains(&BLACK));
        // Calm, nothing changes from minute to minute: the leave time stays.
        assert_eq!(calm, draw(true, now + TimeDelta::minutes(1)));
        assert_ne!(normal, draw(false, now + TimeDelta::minutes(1)));
        // The leave time is what the cell shows, on the row's centre line.
        let (_, layout) = render_layout(
            Some(&data),
            now,
            None,
            fallback,
            Options {
                calm: true,
                ..Options::default()
            },
        );
        let row = &layout.rows[0];
        let middle = (row.top + row.height / 2.0).round();
        let mut expected = Frame::new(Palette::Tricolor, 1.0);
        let leave_at = clock(now + TimeDelta::minutes(20));
        walk_cell(
            &mut expected,
            Walk::Countdown(19),
            (WALK_X, RIGHT - WALK_X),
            middle,
            Language::De,
            Some(leave_at),
            false,
            true,
        );
        let cell = |pixels: &[u8]| -> Vec<u8> {
            (ROWS_TOP as usize + 4..ROWS_TOP as usize + 48)
                .flat_map(|y| pixels[y * WIDTH + WALK_X as usize..y * WIDTH + 780].to_vec())
                .collect()
        };
        assert!(
            cell(&calm) == cell(&expected.pixels),
            "calm shows the leave time"
        );
        assert!(cell(&normal) != cell(&calm), "normal shows the minutes");
    }

    #[test]
    fn the_red_bars_stay_put_while_the_countdown_changes() {
        let now: Time = "2026-12-11T17:00:00Z".parse().unwrap();
        let fallback = (Language::De, Palette::Tricolor);
        // The walk cell of the first row and the bar at its end.
        let cell = |seconds: i64| -> Vec<u8> {
            let frame = render(Some(&sample(now, Some(5), seconds)), now, None, fallback);
            (ROWS_TOP as usize..ROWS_TOP as usize + 52)
                .flat_map(|y| {
                    frame.pixels[y * WIDTH + WALK_X as usize - 8..y * WIDTH + WIDTH].to_vec()
                })
                .collect()
        };
        let red =
            |cell: &[u8]| -> Vec<bool> { cell.iter().map(|&pixel| pixel == ACCENT).collect() };
        // With 5 minutes to walk, departing in 8, 7, 6 and 5 minutes shows
        // "2 min", "1 min", NOW and RUN.
        let urgent: Vec<_> = [480, 420, 360, 300].map(cell).into();
        assert!(urgent[0].contains(&ACCENT));
        for pair in urgent.windows(2) {
            // Only black content changes: a partial refresh can show it.
            assert!(
                red(&pair[0]) == red(&pair[1]),
                "the red bar must not change"
            );
            assert!(pair[0] != pair[1], "the content must change");
        }
        // Before ("3 min") and after ("too late"), the row has no red at all.
        assert!(!cell(540).contains(&ACCENT));
        assert!(!cell(240).contains(&ACCENT));
    }

    #[test]
    fn long_text_shrinks_before_it_is_truncated() {
        let style = Text {
            width: 300.0,
            min_size: 20.0,
            ..bold(27.0)
        };
        let size = fitting_size("Universität Süd über Eselsberg", &style);
        assert!((20.0..27.0).contains(&size));
        assert_eq!(fitting_size("Söflingen", &style), 27.0);
    }

    #[test]
    fn walking_starts_at_the_configured_lead_before_leaving() {
        let start = "2026-12-13T16:00:00Z".parse::<Time>().unwrap();
        let mut data = sample(start, Some(5), 15 * 60);
        data.boards[0].walk_lead_minutes = 5;
        data.boards[0].stale_at = start + TimeDelta::minutes(30);
        let change = start + TimeDelta::minutes(5);
        let before = change - TimeDelta::seconds(1);
        let fallback = (Language::En, Palette::Tricolor);
        let gait = |at, portrait| {
            let options = Options::default();
            let (_, layout) = if portrait {
                render_portrait(Some(&data), at, Some(0), fallback, options, 640.0)
            } else {
                render_layout(Some(&data), at, Some(0), fallback, options)
            };
            layout.rows[0].walker.unwrap().gait
        };
        for portrait in [false, true] {
            assert_eq!(gait(before, portrait), Gait::Sit);
            assert!(matches!(gait(change, portrait), Gait::Walk(_)));
        }
        let row = &data.boards[0].departures[0];
        let leave = start + TimeDelta::minutes(10);
        assert!(sitting(row, leave - TimeDelta::seconds(1), 5, 0));
        assert!(!sitting(row, leave, 5, 0));
    }

    #[test]
    fn notice_pages_have_no_orphan_lines() {
        let notices = [Notice {
            title: "Hinweis".into(),
            body: "wort ".repeat(140),
        }];
        let pages = notice_pages(&notices);
        let sizes: Vec<_> = pages.iter().map(|(_, lines)| lines.len()).collect();
        assert!(sizes.iter().all(|&n| n <= NOTICE_LINES), "{sizes:?}");
        assert!(
            sizes.iter().max().unwrap() - sizes.iter().min().unwrap() <= 1,
            "{sizes:?}"
        );
    }

    #[test]
    fn cache_key_changes_with_the_minute_and_the_data_only() {
        let now: Time = "2026-12-11T17:00:05Z".parse().unwrap();
        let data = sample(now, Some(5), 1800);
        let key = |at: Time| key(Some(&data), at, None);
        assert_eq!(key(now), key(now + TimeDelta::seconds(50)));
        assert_ne!(key(now), key(now + TimeDelta::seconds(60)));
        let mut changed = data.clone();
        changed.updated_at += TimeDelta::seconds(1);
        assert_ne!(key(now), super::key(Some(&changed), now, None));
        assert_ne!(super::key(None, now, None), key(now));
    }

    #[test]
    fn pinned_stops_page_notices_on_their_own_clock() {
        let now: Time = "2026-12-11T17:00:25Z".parse().unwrap();
        let mut data = sample(now, None, 600);
        data.boards.push(data.boards[0].clone());
        let page = (now.timestamp() / 10) as u64;
        assert_eq!(selection(&data, now, Some(1)), (1, page));
        assert_eq!(selection(&data, now, None), data.active(now));
    }

    #[test]
    fn text_fitting_truncates_with_an_ellipsis() {
        let long = "Universität Süd über Eselsberg und Wissenschaftsstadt";
        let fitted = fit(long, ROW, true, 200.0);
        assert!(
            fitted.ends_with('…') && fitted.len() < long.len(),
            "{fitted}"
        );
        assert!(text_width(&fitted, ROW, true) <= 200.0);
        assert_eq!(fit("Söflingen", ROW, true, 200.0), "Söflingen");
        assert_eq!(fit(long, ROW, true, 1.0), "");
    }

    #[test]
    fn smaller_panels_get_the_layout_drawn_at_their_resolution() {
        let now: Time = "2026-12-11T17:00:00Z".parse().unwrap();
        let small = Resolution {
            width: 640,
            height: 384,
        };
        let options = Options {
            resolution: small,
            palette: Some(Palette::Monochrome),
            ..Options::default()
        };
        let fallback = (Language::De, Palette::Tricolor);
        let frame = render_with(None, now, None, fallback, options);
        assert_eq!((frame.width, frame.height), (640, 384));
        assert_eq!(frame.pixels.len(), small.pixels());
        assert_eq!(frame.palette, Palette::Monochrome);
        // The 2-px rule under the headings becomes 1.6 px, drawn as a whole
        // number of pixels: equally thick across the panel.
        let rule = |x: usize| {
            (60..100)
                .filter(|&y| frame.pixels[y * 640 + x] == BLACK)
                .collect::<Vec<_>>()
        };
        let at_left = rule(100);
        assert_eq!(at_left.len(), 2, "{at_left:?}");
        assert_eq!(rule(400), at_left);
        assert_eq!(rule(600), at_left);
    }

    #[test]
    fn small_bold_text_keeps_the_dot_of_the_i() {
        for scale in [0.8, 1.0, 2.0] {
            for size in [CAPTION, SMALL, LABEL, BADGE, ROW, TITLE] {
                let weight = device_weight(true, size, scale, Target::Mono);
                assert!(
                    keeps_dot(size, scale, weight),
                    "{size} px at {scale}× in weight {}",
                    weight.0
                );
            }
        }
        // Row text on the 800 × 480 panel keeps its full bold.
        assert_eq!(device_weight(true, ROW, 1.0, Target::Mono).0, 700);
        assert_eq!(device_weight(true, ROW, 1.0, Target::Smooth).0, 700);
        assert_eq!(device_weight(false, CAPTION, 0.8, Target::Mono).0, 400);
    }

    #[test]
    fn palettes_name_their_accent() {
        assert_eq!(colors(Palette::Tricolor)[ACCENT as usize], [255, 0, 0]);
        assert_eq!(colors(Palette::Grayscale)[ACCENT as usize], [128, 128, 128]);
        assert_eq!(colors(Palette::Monochrome)[ACCENT as usize], [0, 0, 0]);
    }

    #[test]
    fn small_text_inks_a_little_earlier_than_large_text() {
        assert_eq!(text_ink(12.0), 102);
        assert_eq!(text_ink(16.0), 102);
        assert!(text_ink(24.0) > 102 && text_ink(24.0) < 128);
        assert_eq!(text_ink(32.0), 128);
        assert_eq!(text_ink(80.0), 128);
    }

    /// Writes the pictograms and the type scale at panel resolution to a PGM
    /// image when DESIGN_SHEET is set: a design review aid, not a check.
    #[test]
    fn design_sheet() {
        let Some(path) = std::env::var_os("DESIGN_SHEET") else {
            return;
        };
        let mut frame = Frame::new(Palette::Tricolor, 1.0);
        for (i, icon) in Icon::ALL.into_iter().enumerate() {
            let x = 8.0 + i as f32 * 36.0;
            frame.icon(icon, x, 6.0, ICON, BLACK);
            frame.badge(x - 4.0, 38.0, 32.0, 32.0, BLACK);
            frame.icon(icon, x, 42.0, ICON, WHITE);
        }
        let mut middle = 96.0;
        for (size, bold) in [
            (CAPTION, true),
            (SMALL, false),
            (SMALL, true),
            (LABEL, false),
            (LABEL, true),
            (BADGE, true),
            (ROW, true),
            (TITLE, true),
        ] {
            let sample = format!("{size} px Kuhberg Schulzentrum 19:40 pünktlich Fuß");
            frame.text(
                &sample,
                8.0,
                middle,
                Text {
                    bold,
                    ..regular(size)
                },
            );
            middle += size + 10.0;
        }
        let (width, height) = (WIDTH, middle as usize);
        let mut out = format!("P5 {width} {height} 255\n").into_bytes();
        out.extend(
            frame.pixels[..width * height]
                .iter()
                .map(|&pixel| if pixel == WHITE { 255 } else { 0 }),
        );
        std::fs::write(path, out).unwrap();
    }

    #[test]
    fn the_layout_places_rows_and_their_urgency() {
        let now: Time = "2026-12-12T14:00:00Z".parse().unwrap();
        // Five minutes' walk: run, leave now, one minute, three minutes.
        let data = crate::refresh::sample(now, &[5, 6, 7, 9]);
        let (frame, layout) = render_layout(
            Some(&data),
            now,
            Some(0),
            (Language::De, Palette::Tricolor),
            Options {
                smooth: true,
                ..Options::default()
            },
        );
        assert!(frame.rgb.is_some());
        let urgency: Vec<_> = layout.rows.iter().map(|row| row.urgency).collect();
        assert_eq!(
            urgency,
            [
                Some(Urgency::Run),
                Some(Urgency::Now),
                Some(Urgency::Soon),
                None
            ]
        );
        assert!(layout.rows.windows(2).all(|pair| pair[1].top > pair[0].top));
        assert!(layout.rows[0].key.starts_with("1|Ziel 0|"));
        assert!(layout.rows.iter().all(|row| row.leave.is_some()));
        assert!(layout.notice_text.is_none() && layout.clock.is_some());
        assert_eq!(layout.list.y, ROWS_TOP);
        // The plain frame is the same.
        let plain = render_with(
            Some(&data),
            now,
            Some(0),
            (Language::De, Palette::Tricolor),
            Options {
                smooth: true,
                ..Options::default()
            },
        );
        assert_eq!(plain.rgb, frame.rgb);
    }

    fn rows_at(data: &Snapshot, now: Time, options: Options) -> Vec<String> {
        let (_, layout) = render_layout(
            Some(data),
            now,
            Some(0),
            (Language::De, Palette::Tricolor),
            options,
        );
        layout
            .rows
            .iter()
            .map(|row| row.key.split('|').next().unwrap_or_default().to_owned())
            .collect()
    }

    #[test]
    fn stops_choose_whether_too_late_rows_leave_early() {
        let now: Time = "2026-12-12T14:00:00Z".parse().unwrap();
        // Five minutes' walk: line 1 (in 3 min) reads "too late".
        let mut data = crate::refresh::sample(now, &[3, 9, 12]);
        assert_eq!(rows_at(&data, now, Options::default()), ["2", "3"]);
        // The panel keeps them for its planner to remove.
        let panel = Options {
            keep_too_late: true,
            ..Options::default()
        };
        assert_eq!(rows_at(&data, now, panel), ["1", "2", "3"]);
        data.boards[0].too_late = TooLate::Keep;
        assert_eq!(rows_at(&data, now, Options::default()), ["1", "2", "3"]);
        // Without current data there are no leave states, so nothing leaves.
        data.boards[0].too_late = TooLate::Remove;
        data.boards[0].stale_at = now;
        assert_eq!(rows_at(&data, now, Options::default()), ["1", "2", "3"]);
    }

    /// Columns with ink of `color` in the "leave in" cell of a row.
    fn cell_ink(frame: &Frame, cell: Rect, color: u8) -> Option<(usize, usize)> {
        let (top, bottom) = (
            (cell.y + 4.0) as usize,
            (cell.y + cell.height - 4.0) as usize,
        );
        let columns: Vec<usize> = ((cell.x + 4.0) as usize..(cell.x + cell.width - 4.0) as usize)
            .filter(|&x| (top..bottom).any(|y| frame.pixels[y * frame.width + x] == color))
            .collect();
        Some((*columns.first()?, *columns.last()?))
    }

    #[test]
    fn the_date_follows_berlin_time() {
        let at: Time = "2026-12-21T09:41:00Z".parse().unwrap();
        assert_eq!(day(at, Language::De), "21. Dez");
        assert_eq!(day(at, Language::En), "21. Dec");
        // Half past midnight in Berlin is still the previous day in UTC.
        let new_year: Time = "2026-12-31T23:30:00Z".parse().unwrap();
        assert_eq!(day(new_year, Language::De), "1. Jan");
    }

    #[test]
    fn leave_cells_are_black_and_urgent_rows_get_red_bars_at_both_ends() {
        let now: Time = "2026-12-12T14:00:00Z".parse().unwrap();
        // Leave in 2 minutes (urgent) and in 3 minutes.
        let data = crate::refresh::sample(now, &[8, 9]);
        let (frame, layout) = render_layout(
            Some(&data),
            now,
            Some(0),
            (Language::De, Palette::Tricolor),
            Options::default(),
        );
        assert_eq!(layout.rows[0].urgency, Some(Urgency::Soon));
        assert_eq!(layout.rows[1].urgency, None);
        // "2 min" and "3 min" differ by a pixel at most; left-aligned, the
        // plain cell would start 20 pixels further left.
        let urgent = cell_ink(&frame, layout.rows[0].leave.unwrap(), BLACK).unwrap();
        let plain = cell_ink(&frame, layout.rows[1].leave.unwrap(), BLACK).unwrap();
        let centre = |(left, right): (usize, usize)| (left + right) as f32 / 2.0;
        assert!(
            (centre(urgent) - centre(plain)).abs() <= 1.0,
            "{urgent:?} {plain:?}"
        );
        // No red in the cells; red bars at both ends of the urgent row only.
        for row in &layout.rows {
            assert!(cell_ink(&frame, row.leave.unwrap(), ACCENT).is_none());
        }
        let ends = |row: &RowBox| {
            let red = |x: usize| {
                (row.top as usize..(row.top + row.height) as usize)
                    .any(|y| frame.pixels[y * WIDTH + x] == ACCENT)
            };
            (red(8), red(WIDTH - 9))
        };
        assert_eq!(ends(&layout.rows[0]), (true, true));
        assert_eq!(ends(&layout.rows[1]), (false, false));
        // A browser tinting rows itself gets no bars.
        let (tinted, _) = render_layout(
            Some(&data),
            now,
            Some(0),
            (Language::De, Palette::Tricolor),
            Options {
                tinted: true,
                ..Options::default()
            },
        );
        assert!(!tinted.pixels.contains(&ACCENT));
    }

    #[test]
    fn early_departures_show_in_black_with_a_minus() {
        let now: Time = "2026-12-12T14:00:00Z".parse().unwrap();
        let mut data = crate::refresh::sample(now, &[20, 30]);
        data.boards[0].walk_minutes = None;
        let early = &mut data.boards[0].departures[0];
        early.predicted_at = Some(early.planned_at - TimeDelta::minutes(2));
        let (frame, layout) = render_layout(
            Some(&data),
            now,
            Some(0),
            (Language::De, Palette::Tricolor),
            Options::default(),
        );
        let columns = Columns::new(false);
        let row = |index: usize| {
            let r = &layout.rows[index];
            Rect {
                x: columns.status - columns.status_width / 2.0,
                y: r.top,
                width: columns.status_width,
                height: r.height,
            }
        };
        assert!(cell_ink(&frame, row(0), BLACK).is_some(), "early shows");
        assert!(!frame.pixels.contains(&ACCENT), "without red");
    }

    #[test]
    fn waiting_sits_walking_speeds_up_and_browsers_may_animate() {
        let now: Time = "2026-12-12T14:00:00Z".parse().unwrap();
        // Five minutes' walk: 16, 10, 5 and 1 minutes until the time to leave.
        let data = crate::refresh::sample(now, &[21, 15, 10, 6]);
        let draw = |options: Options| {
            render_layout(
                Some(&data),
                now,
                Some(0),
                (Language::De, Palette::Tricolor),
                options,
            )
        };
        let (still, layout) = draw(Options::default());
        let gaits: Vec<_> = layout
            .rows
            .iter()
            .map(|row| row.walker.map(|walker| walker.gait))
            .collect();
        assert_eq!(
            gaits,
            [
                Some(Gait::Sit),
                Some(Gait::Walk(9)),
                Some(Gait::Walk(4)),
                Some(Gait::Hurry)
            ]
        );
        // Animated: the moving figures replace pictograms; the red bars stay
        // unless the browser tints rows itself.
        let (moving, moving_layout) = draw(Options {
            animated: true,
            ..Options::default()
        });
        assert_eq!(moving_layout.rows, layout.rows);
        let urgent = &layout.rows[3];
        let bar = Rect {
            x: 0.0,
            y: urgent.top,
            width: LEFT,
            height: urgent.height,
        };
        assert!(cell_ink(&still, bar, ACCENT).is_some());
        assert!(cell_ink(&moving, bar, ACCENT).is_some());
        let icon = layout.rows[0].walker.unwrap().icon;
        assert!(cell_ink(&still, icon, BLACK).is_some());
        assert!(cell_ink(&moving, icon, BLACK).is_none());
        // A taller board shows more rows, and the notices stay at the bottom.
        let many = crate::refresh::sample(now, &(1..=20).map(|n| n * 4 + 6).collect::<Vec<_>>());
        let rows = |height: Option<f32>| {
            render_layout(
                Some(&many),
                now,
                Some(0),
                (Language::De, Palette::Tricolor),
                Options {
                    height,
                    ..Options::default()
                },
            )
        };
        let (short, short_layout) = rows(None);
        let (tall, tall_layout) = rows(Some(900.0));
        assert_eq!((short.height, tall.height), (480, 900));
        assert!(tall_layout.rows.len() > short_layout.rows.len() + 5);
        assert_eq!(tall_layout.size, (800.0, 900.0));
        if std::env::var_os("SIT_SHEET").is_some() {
            let mut out = format!("P5\n{} {}\n255\n", still.width, still.height).into_bytes();
            out.extend(
                still
                    .pixels
                    .iter()
                    .map(|ink| [255u8, 0, 128][usize::from(*ink)]),
            );
            std::fs::write("/tmp/sit.pgm", out).unwrap();
        }
    }
}

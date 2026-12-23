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
mod notice;
mod pictogram;
mod portrait;

pub use canvas::{
    ACCENT, BLACK, COMBUSTION, Frame, GOOD, HEIGHT, HYBRID, MAX_SCALE, Resolution, WHITE, WIDTH,
    colors,
};
pub use portrait::{PORTRAIT_HEIGHTS, PORTRAIT_WIDTH, render_portrait};

use crate::{
    config::{Language, Palette, TooLate},
    model::{Board, Departure, Drive, Notice, Snapshot, Source, Time, clock},
};
use canvas::*;
use chrono::TimeDelta;
pub use notice::notice_page_count;
use notice::*;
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

/// How many rows of at least `min_row` fit between `top` and `bottom`,
/// and how tall each is:
/// rows share the free height evenly, so the board always fills the panel.
fn row_slots(top: f32, bottom: f32, min_row: f32) -> (f32, f32) {
    let slots = ((bottom - top) / min_row).floor().max(1.0);
    (slots, ((bottom - top) / slots).floor())
}

/// The departures a board shows at `now`, in board order, and the time it
/// takes to run to the stop. Rows that read "too late" are left out where the
/// stop removes them (only with current data), unless `keep_too_late`.
fn shown_rows(board: Option<&Board>, now: Time, keep_too_late: bool) -> (Vec<&Departure>, u16) {
    let removes = board.and_then(|board| {
        (board.too_late == TooLate::Remove && !keep_too_late && now < board.stale_at)
            .then_some(board.walk_minutes)
            .flatten()
    });
    let run = board.map_or(crate::config::DEFAULT_RUN_MINUTES, |board| {
        board.run_minutes
    });
    let rows = board
        .into_iter()
        .flat_map(|board| &board.departures)
        .filter(|row| row.effective() > now)
        .filter(|row| removes.is_none_or(|minutes| !too_late(row, now, minutes, run)))
        .collect();
    (rows, run)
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
            (row.fleet, row.drive.map(|drive| drive as u8)).hash(&mut hash);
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
    /// Show the number of the vehicle on each row, small, with a green or
    /// blue mark for electric or hybrid ones.
    pub vehicles: bool,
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
    if options.vehicles {
        heading(
            &mut frame,
            columns.platform - 36.0,
            text("Fahrzeug", "Vehicle"),
            Align::Right,
        );
    }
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
    let (slots, row_height) = row_slots(ROWS_TOP, bottom, MIN_ROW);
    layout.list = Rect {
        x: 0.0,
        y: ROWS_TOP,
        width: WIDTH as f32,
        height: bottom - ROWS_TOP,
    };
    // The collector stores departures in board order. Rows that read "too
    // late" leave early where the stop asks for it (leave states show only
    // with current data).
    let (rows, run) = shown_rows(board, now, options.keep_too_late);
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
        departure_row(
            &mut frame,
            row,
            &columns,
            middle,
            lang,
            (options.tinted, options.vehicles),
        );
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
    (tinted, vehicles): (bool, bool),
) {
    let tag = if vehicles && row.fleet.is_some() && row.drive.is_some() {
        VEHICLE_WIDTH
    } else {
        0.0
    };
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
            width: columns.platform - 30.0 - columns.destination - tag,
            min_size: LABEL,
            ..bold(ROW)
        },
    );
    if vehicles {
        vehicle_tag(frame, row, columns.platform - 36.0, middle, CAPTION);
    }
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
    let (status, style) = status_text(row, lang, SMALL, LABEL, tinted);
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

/// Layout units the vehicle column takes before its right edge `right`.
const VEHICLE_WIDTH: f32 = 70.0;
/// Edge of the leaf, and the gap before the number, of a vehicle's tag.
const LEAF: f32 = 18.0;
const LEAF_GAP: f32 = 4.0;

/// Where the number of the vehicle ends, so that every row's numbers and
/// leaves line up: `right` is the column's right edge.
fn vehicle_ink(drive: Drive) -> u8 {
    match drive {
        Drive::Electric => GOOD,
        Drive::Hybrid => HYBRID,
        Drive::Combustion => COMBUSTION,
    }
}

/// The vehicle's number, right-aligned, and a leaf after it in a column of
/// its own: green for an electric, blue for a hybrid, brown for a combustion
/// vehicle. Nothing without both the number and the drive.
fn vehicle_tag(frame: &mut Frame, row: &Departure, right: f32, middle: f32, size: f32) {
    let (Some(number), Some(drive)) = (row.fleet, row.drive) else {
        return;
    };
    frame.icon(
        Icon::Leaf,
        right - LEAF,
        middle - LEAF / 2.0,
        LEAF,
        vehicle_ink(drive),
    );
    frame.text(
        &number.to_string(),
        right - LEAF - LEAF_GAP,
        middle,
        Text {
            align: Align::Right,
            ..regular(size)
        },
    );
}

/// The live column: on time, a delay or early departure, cancelled, or as
/// scheduled; all black, so a panel updates it with a partial refresh. With
/// `tinted` (the browser), late minutes are red and early ones green.
/// `small` for words, `large` for minutes.
fn status_text(
    row: &Departure,
    lang: Language,
    small: f32,
    large: f32,
    tinted: bool,
) -> (String, Text) {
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
            let style = Text {
                color: match (tinted, delay > 0) {
                    (false, _) => BLACK,
                    (true, true) => ACCENT,
                    (true, false) => GOOD,
                },
                ..bold(large)
            };
            (format!("{sign}{} min", delay.unsigned_abs()), style)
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

#[cfg(test)]
mod tests;

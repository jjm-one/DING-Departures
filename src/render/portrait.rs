// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! The board upright, for phones held in portrait: 400 layout pixels wide
//! and as tall as the screen allows. Same type scale, badges, pictograms and
//! colours as the landscape board; each departure takes two lines
//! (destination, then platform, time and status) next to its line badge and
//! "leave in" cell.

use super::*;

/// Width of the upright board in layout pixels.
pub const PORTRAIT_WIDTH: f32 = 400.0;
/// Shortest and tallest upright board.
pub const PORTRAIT_HEIGHTS: (f32, f32) = (560.0, 1400.0);

const LEFT: f32 = 14.0;
const RIGHT: f32 = PORTRAIT_WIDTH - 14.0;
const NAME_MIDDLE: f32 = 25.0;
const LINES_MIDDLE: f32 = 60.0;
const META_MIDDLE: f32 = 88.0;
const HEADINGS_MIDDLE: f32 = 114.0;
const ROWS_TOP: f32 = 126.0;
const MIN_ROW: f32 = 64.0;
const BADGE_WIDTH: f32 = 70.0;
const DESTINATION_X: f32 = LEFT + BADGE_WIDTH + 12.0;
const WALK_WIDTH: f32 = 104.0;
const WALK_X: f32 = RIGHT - WALK_WIDTH;
const NOTICE_HEIGHT: f32 = 112.0;
const PORTRAIT_NOTICE: NoticeStyle = NoticeStyle {
    width: PORTRAIT_WIDTH,
    height: NOTICE_HEIGHT,
    left: LEFT,
    right: RIGHT,
    text_left: LEFT + 30.0,
    title_middle: 19.0,
    title_size: SMALL,
    heading_height: 32.0,
    body_middle: 43.0,
    body_size: CAPTION,
    line_height: 21.0,
    counter_gap: 12.0,
};

fn header(
    frame: &mut Frame,
    board: Option<&Board>,
    now: Time,
    lang: Language,
    layout: &mut Layout,
) {
    let text = |de, en| lang.pick(de, en);
    const ROUNDEL: f32 = 15.0;
    frame.circle(LEFT + ROUNDEL, NAME_MIDDLE, ROUNDEL, BLACK);
    frame.text_centered(
        "H",
        LEFT + ROUNDEL,
        NAME_MIDDLE,
        Text {
            color: WHITE,
            ..bold(LABEL)
        },
    );
    let time = clock(now);
    let time_width = text_width(&time, ROW, true);
    frame.text(
        &time,
        RIGHT,
        NAME_MIDDLE,
        Text {
            align: Align::Right,
            ..bold(ROW)
        },
    );
    layout.clock = Some(Rect {
        x: RIGHT - time_width - 4.0,
        y: NAME_MIDDLE - ROW / 2.0 - 4.0,
        width: time_width + 8.0,
        height: ROW + 8.0,
    });
    let name_left = LEFT + 2.0 * ROUNDEL + 10.0;
    frame.text(
        board.map_or(text("Abfahrten", "Departures"), |board| board.name.as_str()),
        name_left,
        NAME_MIDDLE,
        Text {
            width: RIGHT - time_width - 14.0 - name_left,
            min_size: SMALL,
            ..bold(ROW)
        },
    );
    let Some(board) = board else { return };

    // Lines served on the left, the data status on the right.
    const ICON_GAP: f32 = 4.0;
    let stale = now >= board.stale_at;
    let live = board
        .departures
        .iter()
        .any(|row| row.effective() > now && row.predicted_at.is_some());
    let live_label = board.live_label(lang);
    let (icon, status, color) = match board.source {
        Source::Ding if stale => (Icon::Notice, text("Veraltet", "Stale"), ACCENT),
        Source::Ding if live => (Icon::Signal, live_label.as_str(), BLACK),
        Source::Ding => (Icon::Schedule, text("Fahrplan", "Schedule"), BLACK),
        Source::Timetable => (Icon::Schedule, "Offline", ACCENT),
        Source::Unavailable => (Icon::Offline, "Offline", ACCENT),
    };
    frame.text(
        status,
        RIGHT,
        LINES_MIDDLE,
        Text {
            align: Align::Right,
            color,
            ..bold(SMALL)
        },
    );
    let status_left = (RIGHT - text_width(status, SMALL, true) - ICON_GAP - ICON).round();
    frame.icon(icon, status_left, LINES_MIDDLE - ICON / 2.0, ICON, color);
    layout.status = Some(Rect {
        x: status_left,
        y: LINES_MIDDLE - ICON / 2.0,
        width: ICON,
        height: ICON,
    });
    layout.live = !stale && live && board.source == Source::Ding;
    const PILL_HEIGHT: f32 = 26.0;
    const PILL_GAP: f32 = 6.0;
    let limit = status_left - 14.0;
    let mut left = LEFT;
    for (shown, line) in board.lines.iter().enumerate() {
        let rest = board.lines.len() - shown - 1;
        let more = if rest > 0 {
            text_width(&format!("+{rest}"), SMALL, true) + PILL_GAP
        } else {
            0.0
        };
        let width = (text_width(line, CAPTION, true).ceil() + 16.0).max(PILL_HEIGHT);
        if left + width + more > limit {
            frame.text(&format!("+{}", rest + 1), left, LINES_MIDDLE, bold(SMALL));
            break;
        }
        frame.badge(
            left,
            LINES_MIDDLE - PILL_HEIGHT / 2.0,
            width,
            PILL_HEIGHT,
            BLACK,
        );
        frame.text_centered(
            line,
            left + width / 2.0,
            LINES_MIDDLE,
            Text {
                color: WHITE,
                ..bold(CAPTION)
            },
        );
        left += width + PILL_GAP;
    }

    // The walk on the left, the time of the data on the right.
    if let Some(minutes) = board.walk_minutes {
        frame.icon(Icon::Walk, LEFT, META_MIDDLE - ICON / 2.0, ICON, BLACK);
        frame.text(
            &format!("{minutes} {}", text("min zu Fuß", "min walk")),
            LEFT + ICON + ICON_GAP,
            META_MIDDLE,
            regular(SMALL),
        );
    }
    if let Some(update) = board.pull.succeeded_at {
        let label = format!("{} {}", text("Stand", "Updated"), clock(update));
        frame.text(
            &label,
            RIGHT,
            META_MIDDLE,
            Text {
                align: Align::Right,
                ..regular(SMALL)
            },
        );
        let x = (RIGHT - text_width(&label, SMALL, false) - ICON_GAP - ICON).round();
        frame.icon(Icon::Clock, x, META_MIDDLE - ICON / 2.0, ICON, BLACK);
    }
}

/// One departure in two lines: destination; platform, time and status.
fn departure(
    frame: &mut Frame,
    row: &Departure,
    top: f32,
    height: f32,
    walking: bool,
    lang: Language,
) {
    let text = |de, en| lang.pick(de, en);
    let middle = (top + height / 2.0).round();
    let first = (top + height * 0.34).round();
    let second = (top + height * 0.70).round();
    let badge_height = BADGE_HEIGHT - 4.0;
    frame.badge(
        LEFT,
        middle - badge_height / 2.0,
        BADGE_WIDTH,
        badge_height,
        BLACK,
    );
    let (number_x, number_width) = if let Some(vehicle) = row.vehicle {
        const PAD: f32 = 7.0;
        frame.icon(vehicle.into(), LEFT + PAD, middle - ICON / 2.0, ICON, WHITE);
        let area = LEFT + PAD + ICON;
        let end = LEFT + BADGE_WIDTH - 3.0;
        (area + (end - area) / 2.0, end - area - 4.0)
    } else {
        (LEFT + BADGE_WIDTH / 2.0, BADGE_WIDTH - 10.0)
    };
    frame.text_centered(
        &row.line,
        number_x,
        middle,
        Text {
            color: WHITE,
            width: number_width,
            min_size: CAPTION,
            ..bold(LABEL)
        },
    );
    let right = if walking { WALK_X - 10.0 } else { RIGHT };
    frame.text(
        &row.destination,
        DESTINATION_X,
        first,
        Text {
            width: right - DESTINATION_X,
            min_size: CAPTION,
            ..bold(LABEL)
        },
    );
    // Platform, planned time and status on the second line.
    let mut x = DESTINATION_X;
    if !row.platform.is_empty() && row.platform != "–" {
        let width = (text_width(&row.platform, CAPTION, true).ceil() + 12.0).clamp(24.0, 44.0);
        frame.badge_outline(x, second - 12.0, width, 24.0, BLACK);
        frame.text_centered(
            &row.platform,
            x + width / 2.0,
            second,
            Text {
                width: width - 6.0,
                min_size: CAPTION,
                ..bold(CAPTION)
            },
        );
        x += width + 8.0;
    }
    let planned = clock(row.planned_at);
    let planned_start = x;
    frame.text(&planned, x, second, bold(SMALL));
    x += text_width(&planned, SMALL, true);
    let planned_end = x;
    x += 10.0;
    let (status, style) = if row.cancelled {
        (
            text("Fällt aus", "Cancelled").to_owned(),
            Text {
                color: ACCENT,
                ..bold(CAPTION)
            },
        )
    } else if let Some(delay) = row.delay_minutes() {
        if delay == 0 {
            (text("pünktlich", "on time").to_owned(), regular(CAPTION))
        } else {
            let sign = if delay > 0 { '+' } else { '\u{2212}' };
            (
                format!("{sign}{} min", delay.unsigned_abs()),
                Text {
                    color: ACCENT,
                    ..bold(CAPTION)
                },
            )
        }
    } else {
        (
            text("laut Plan", "as scheduled").to_owned(),
            regular(CAPTION),
        )
    };
    frame.text(
        &status,
        x,
        second,
        Text {
            width: right - x,
            min_size: CAPTION,
            ..style
        },
    );
    if row.cancelled {
        // Two lines of text: strike just the destination and the time, each
        // as long as its text. The line badge and the platform stay whole,
        // so the row still reads as the service that is cancelled.
        let end = (DESTINATION_X + text_width(&row.destination, LABEL, true)).min(right);
        frame.stroke_path(
            segment(DESTINATION_X - 3.0, first, end + 3.0, first),
            CANCEL_STROKE - 1.0,
            ACCENT,
        );
        frame.stroke_path(
            segment(planned_start - 3.0, second, planned_end + 3.0, second),
            CANCEL_STROKE - 1.0,
            ACCENT,
        );
    }
}

/// The upright board, `height` layout pixels tall (clamped to
/// [`PORTRAIT_HEIGHTS`]); otherwise as [`render_layout`].
pub fn render_portrait(
    data: Option<&Snapshot>,
    now: Time,
    pinned: Option<usize>,
    fallback: (Language, Palette),
    options: Options,
    height: f32,
) -> (Frame, Layout) {
    let height = height.clamp(PORTRAIT_HEIGHTS.0, PORTRAIT_HEIGHTS.1).round();
    let (lang, palette) = data
        .map(|data| (data.language, data.palette))
        .unwrap_or(fallback);
    let palette = options.palette.unwrap_or(palette);
    let selected = data.map(|data| {
        let (index, page) = selection(data, now, pinned);
        (&data.boards[index], options.page.unwrap_or(page))
    });
    // Stale data read "as scheduled", not with old delays.
    let shown = selected.map(|(board, _)| board.as_shown(now));
    let board = shown.as_deref();
    let density = options.scale.clamp(1, MAX_SCALE) as f32;
    let mut frame = Frame::sized(palette, density, PORTRAIT_WIDTH, height);
    if options.smooth {
        frame = frame.smooth();
    }
    let mut layout = Layout {
        size: (PORTRAIT_WIDTH, height),
        ..Layout::default()
    };
    header(&mut frame, board, now, lang, &mut layout);

    let text = |de, en| lang.pick(de, en);
    let walking = board.is_none_or(|board| board.walk_minutes.is_some());
    let caption = |frame: &mut Frame, x, label, align| {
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
    caption(
        &mut frame,
        LEFT + BADGE_WIDTH / 2.0,
        text("Linie", "Line"),
        Align::Center,
    );
    caption(
        &mut frame,
        DESTINATION_X,
        text("Richtung · Steig · Zeit", "Destination · bay · time"),
        Align::Left,
    );
    if walking {
        caption(
            &mut frame,
            WALK_X + WALK_WIDTH / 2.0,
            text("Los in", "Leave in"),
            Align::Center,
        );
    }
    frame.rect(LEFT, ROWS_TOP - STROKE - 2.0, RIGHT - LEFT, STROKE, BLACK);

    let notices = board
        .map(|board| board.notices.as_slice())
        .unwrap_or_default();
    let notice_top = height - PORTRAIT_NOTICE.height;
    let bottom = if notices.is_empty() {
        height - 4.0
    } else {
        notice_top - 4.0
    };
    let slots = ((bottom - ROWS_TOP) / MIN_ROW).floor().max(1.0);
    let row_height = ((bottom - ROWS_TOP) / slots).floor();
    layout.list = Rect {
        x: 0.0,
        y: ROWS_TOP,
        width: PORTRAIT_WIDTH,
        height: bottom - ROWS_TOP,
    };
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
    let rows: Vec<&Departure> = rows
        .into_iter()
        .skip(options.row_offset)
        .take(slots as usize)
        .collect();
    for (index, row) in rows.iter().enumerate() {
        let top = ROWS_TOP + index as f32 * row_height;
        if index > 0 {
            frame.rect(
                DESTINATION_X - 6.0,
                top,
                RIGHT - DESTINATION_X + 6.0,
                1.0,
                BLACK,
            );
        }
        departure(&mut frame, row, top, row_height, walking, lang);
        let middle = (top + row_height / 2.0).round();
        let mut placed = RowBox {
            key: format!(
                "{}|{}|{}",
                row.line,
                row.destination,
                row.planned_at.timestamp()
            ),
            top,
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
            placed.urgency = match state {
                Walk::Countdown(1..=2) => Some(Urgency::Soon),
                Walk::Now => Some(Urgency::Now),
                Walk::Run => Some(Urgency::Run),
                _ => None,
            };
            placed.leave = Some(Rect {
                x: WALK_X,
                y: middle - BADGE_HEIGHT / 2.0,
                width: WALK_WIDTH,
                height: BADGE_HEIGHT,
            });
            placed.late = state == Walk::Late;
            placed.walker = walk_cell(
                &mut frame,
                state,
                (WALK_X, WALK_WIDTH),
                middle,
                lang,
                None,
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
        layout.rows.push(placed);
    }
    if rows.is_empty() {
        empty_state(
            &mut frame,
            board,
            (PORTRAIT_WIDTH / 2.0, (ROWS_TOP + bottom) / 2.0),
            lang,
        );
    }
    if !notices.is_empty() {
        let page = selected.map_or(0, |(_, page)| page as usize);
        let (pages, text) = notice_block(&mut frame, notices, page, notice_top, PORTRAIT_NOTICE);
        layout.pages = pages;
        layout.notice_text = Some(text);
    }
    (frame, layout)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ink_bounds(frame: &Frame) -> (usize, usize, usize, usize) {
        let mut bounds = (usize::MAX, usize::MAX, 0, 0);
        for (index, pixel) in frame.pixels.iter().enumerate() {
            if *pixel != WHITE {
                let (x, y) = (index % frame.width, index / frame.width);
                bounds = (
                    bounds.0.min(x),
                    bounds.1.min(y),
                    bounds.2.max(x),
                    bounds.3.max(y),
                );
            }
        }
        bounds
    }

    #[test]
    fn the_upright_board_fills_the_height_it_is_given() {
        let now: Time = "2026-12-12T14:00:00Z".parse().unwrap();
        let mut data = crate::refresh::sample(now, &[6, 8, 12, 15, 18, 21, 24, 27, 30, 33, 36]);
        data.boards[0].departures[2].cancelled = true;
        data.boards[0].notices = (1..=3)
            .map(|n| Notice {
                title: format!("Meldung {n}"),
                body: "Wegen Bauarbeiten halten die Linien an einer Ersatzhaltestelle in der Zinglerstraße. Bitte beachten Sie die Aushänge vor Ort."
                    .into(),
            })
            .collect();
        for height in [560.0, 720.0, 860.0] {
            let (frame, layout) = render_portrait(
                Some(&data),
                now,
                Some(0),
                (Language::De, Palette::Tricolor),
                Options::default(),
                height,
            );
            assert_eq!((frame.width, frame.height), (400, height as usize));
            assert_eq!(layout.size, (400.0, height));
            // Rows fill the list and stay above the notices.
            let notice_top = layout.notice_text.unwrap().heading.y;
            let last = layout.rows.last().unwrap();
            assert!(last.top + last.height <= notice_top);
            assert!(notice_top - (last.top + last.height) < MIN_ROW + 4.0);
            assert_eq!(layout.pages.1, 3);
            if std::env::var_os("PORTRAIT_SHEET").is_some() && height == 720.0 {
                let mut out = format!("P5\n{} {}\n255\n", frame.width, frame.height).into_bytes();
                out.extend(
                    frame
                        .pixels
                        .iter()
                        .map(|ink| [255u8, 0, 128][usize::from(*ink)]),
                );
                std::fs::write("/tmp/portrait.pgm", out).unwrap();
            }
            // Nothing is drawn outside the margins.
            let (left, top, right, bottom) = ink_bounds(&frame);
            assert!(left >= 9 && right <= 391 && top >= 8 && bottom < height as usize - 4);
            // Leave cells with their figures.
            // A cancelled departure has none.
            assert_eq!(
                layout.rows.iter().filter(|row| row.leave.is_none()).count(),
                1
            );
            assert_eq!(layout.rows[0].walker.unwrap().gait, Gait::Hurry);
            assert_eq!(layout.rows[1].urgency, Some(Urgency::Soon));
        }
        // More height, more rows.
        let rows = |height| {
            render_portrait(
                Some(&data),
                now,
                Some(0),
                (Language::De, Palette::Tricolor),
                Options::default(),
                height,
            )
            .1
            .rows
            .len()
        };
        assert!(rows(860.0) > rows(560.0));
        // Sizes outside the range are clamped.
        let (frame, _) = render_portrait(
            None,
            now,
            None,
            (Language::En, Palette::Tricolor),
            Options {
                scale: 2,
                ..Options::default()
            },
            5000.0,
        );
        assert_eq!((frame.width, frame.height), (800, 2800));
    }
}

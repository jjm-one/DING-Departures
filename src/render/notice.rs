// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! Service notices at the foot of the board: paging and drawing.

use super::*;

/// Top of the notice block when the stop has service notices.
pub(super) const NOTICE_TOP: f32 = 378.0;
pub(super) const NOTICE_LINES: usize = 3;
pub(super) const LANDSCAPE_NOTICE: NoticeStyle = NoticeStyle {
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

/// How many pages the notices fill on the board.
pub fn notice_page_count(notices: &[Notice]) -> usize {
    notice_pages(notices).len()
}

/// Splits notices into pages of up to three wrapped lines. Lines are spread
/// evenly across a notice's pages, so no page ends up with a single word.
pub(super) fn notice_pages(notices: &[Notice]) -> Vec<(&str, Vec<String>)> {
    notice_pages_at(
        notices,
        LANDSCAPE_NOTICE.right - LANDSCAPE_NOTICE.text_left,
        LANDSCAPE_NOTICE.body_size,
    )
}

/// [`notice_pages`] for lines `width` wide in text of `size`.
pub(super) fn notice_pages_at(
    notices: &[Notice],
    width: f32,
    size: f32,
) -> Vec<(&str, Vec<String>)> {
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

#[derive(Clone, Copy)]
pub(super) struct NoticeStyle {
    pub(super) width: f32,
    pub(super) height: f32,
    pub(super) left: f32,
    pub(super) right: f32,
    pub(super) text_left: f32,
    pub(super) title_middle: f32,
    pub(super) title_size: f32,
    pub(super) heading_height: f32,
    pub(super) body_middle: f32,
    pub(super) body_size: f32,
    pub(super) line_height: f32,
    pub(super) counter_gap: f32,
}

pub(super) fn notice_block(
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
pub(super) fn notice_counter(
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

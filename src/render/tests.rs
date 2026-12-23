// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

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
        fleet: None,
        drive: None,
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
        fleet: None,
        drive: None,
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
            .flat_map(|y| frame.pixels[y * WIDTH + WALK_X as usize - 8..y * WIDTH + WIDTH].to_vec())
            .collect()
    };
    let red = |cell: &[u8]| -> Vec<bool> { cell.iter().map(|&pixel| pixel == ACCENT).collect() };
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

#[test]
fn browsers_colour_late_minutes_red_and_early_minutes_green() {
    let now: Time = "2026-12-12T14:00:00Z".parse().unwrap();
    let mut data = crate::refresh::sample(now, &[20, 30]);
    data.boards[0].walk_minutes = None;
    let delay = |data: &mut crate::model::Snapshot, row: usize, seconds: i64| {
        let departure = &mut data.boards[0].departures[row];
        departure.predicted_at = Some(departure.planned_at + TimeDelta::seconds(seconds));
    };
    let draw = |data: &crate::model::Snapshot, tinted: bool| {
        render_layout(
            Some(data),
            now,
            Some(0),
            (Language::De, Palette::Tricolor),
            Options {
                tinted,
                ..Options::default()
            },
        )
        .0
    };
    delay(&mut data, 0, -120);
    let early = draw(&data, true);
    assert!(early.pixels.contains(&GOOD));
    assert!(!early.pixels.contains(&ACCENT));
    delay(&mut data, 0, 180);
    let late = draw(&data, true);
    assert!(late.pixels.contains(&ACCENT));
    assert!(!late.pixels.contains(&GOOD));
    // The panel keeps every value black.
    assert!(!draw(&data, false).pixels.contains(&GOOD));
}

#[test]
fn vehicles_show_a_number_and_a_leaf_in_the_drive_colour() {
    let now: Time = "2026-12-12T14:00:00Z".parse().unwrap();
    let mut data = crate::refresh::sample(now, &[20, 30, 40, 50]);
    data.boards[0].walk_minutes = None;
    let draw = |data: &crate::model::Snapshot, vehicles: bool, portrait: bool| {
        let options = Options {
            smooth: true,
            vehicles,
            ..Options::default()
        };
        let fallback = (Language::De, Palette::Tricolor);
        if portrait {
            render_portrait(Some(data), now, Some(0), fallback, options, 700.0).0
        } else {
            render_layout(Some(data), now, Some(0), fallback, options).0
        }
    };
    let has = |frame: &Frame, ink| frame.pixels.contains(&ink);
    // Without a drive, or with the option off, nothing is drawn.
    for row in &mut data.boards[0].departures {
        row.fleet = Some(53);
    }
    for portrait in [false, true] {
        let plain = draw(&data, true, portrait);
        for ink in [GOOD, HYBRID, COMBUSTION] {
            assert!(!has(&plain, ink));
        }
    }
    for (drive, ink) in [
        (Drive::Electric, GOOD),
        (Drive::Hybrid, HYBRID),
        (Drive::Combustion, COMBUSTION),
    ] {
        for row in &mut data.boards[0].departures {
            row.drive = Some(drive);
        }
        for portrait in [false, true] {
            assert!(has(&draw(&data, true, portrait), ink), "{drive:?}");
            assert!(!has(&draw(&data, false, portrait), ink));
        }
    }
    // The column has a heading, and the destination gives way to the tag.
    let with = draw(&data, true, false);
    let without = draw(&data, false, false);
    assert_ne!(with.pixels, without.pixels);
}

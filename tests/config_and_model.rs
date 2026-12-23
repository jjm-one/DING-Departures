// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

use chrono::TimeDelta;
use ding_departures::{
    config::{Language, Palette, Settings, TooLate},
    model::{
        Board, DATA_SCHEMA, DATA_VERSION, Pull, Snapshot, Source, TimetableStatus, sorted_lines,
    },
};
use serde_json::{Value, json};

fn base() -> Value {
    json!({
        "schema": "ding-departures.stations",
        "version": 2,
        "stations": [{"id": "de:08421:1350"}]
    })
}

fn parse(input: &Value) -> anyhow::Result<Settings> {
    Settings::parse(&serde_json::to_vec(input).unwrap())
}

#[test]
fn sample_is_ehinger_tor_with_all_lines() {
    let source = include_bytes!("../stations.example.json");
    let settings = Settings::parse(source).unwrap();
    let stop = &settings.stations[0];
    assert_eq!(stop.id, "de:08421:1350");
    assert_eq!(stop.name.as_deref(), Some("Ulm · Ehinger Tor"));
    assert!(stop.matches("70", "Blaubeuren"));
    assert!(stop.matches("N7", "Ulm"));
}

#[test]
fn station_schema_and_version_are_required() {
    assert!(parse(&json!({})).is_err());
    let mut input = base();
    input["schema"] = json!("ding-departures.other");
    assert!(parse(&input).is_err());
    let mut input = base();
    input["version"] = json!(3);
    assert!(
        parse(&input)
            .unwrap_err()
            .to_string()
            .contains("unsupported station version 3")
    );
    input.as_object_mut().unwrap().remove("version");
    assert!(parse(&input).is_err());
}

#[test]
fn unknown_options_and_empty_station_lists_are_rejected() {
    let mut input = base();
    input["STOP_ID"] = json!("de:08421:1350");
    assert!(parse(&input).is_err());
    input = base();
    input["stations"] = json!([]);
    assert!(parse(&input).is_err());
}

#[test]
fn reject_duplicate_stop_ids_after_trimming() {
    let mut input = base();
    input["stations"] = json!([{"id":" de:08421:1350 "},{"id":"de:08421:1350"}]);
    let message = parse(&input).unwrap_err().to_string();
    assert!(message.contains("duplicate"));
}

#[test]
fn reject_blank_ids_and_invalid_file_like_ids() {
    for id in ["", " ", "1350", "de/08421:1350", "de:08421:1350\nInjected"] {
        let mut input = base();
        input["stations"][0]["id"] = json!(id);
        assert!(parse(&input).is_err(), "{id:?}");
    }
}

#[test]
fn invalid_rotation_and_walk_boundaries_are_rejected() {
    for display in [
        json!({"rotation_seconds": 4}),
        json!({"rotation_seconds": 3601}),
        // Walking time belongs to the stops.
        json!({"walk_minutes": 5}),
        json!({"show_walk": true}),
    ] {
        let mut input = base();
        input["display"] = display;
        assert!(parse(&input).is_err());
    }
    for station in [
        json!({"id":"de:08421:1350","leave_in":{"minutes":121}}),
        json!({"id":"de:08421:1350","leave_in":{"minutes":-1}}),
        json!({"id":"de:08421:1350","show_walk":true}),
        json!({"id":"de:08421:1350","leave_in":{"minutes":5,"too_late":"hide"}}),
    ] {
        let mut input = base();
        input["stations"] = json!([station]);
        assert!(parse(&input).is_err());
    }
}

#[test]
fn walking_time_is_set_per_stop() {
    let mut input = base();
    input["display"] = json!({"language":"en","palette":"monochrome"});
    input["stations"] = json!([
        {"id":"de:08421:1350"},
        {"id":"de:08421:1240","leave_in":{"minutes":8,"too_late":"keep"}},
        {"id":"de:08421:1241","leave_in":{"minutes":0}}
    ]);
    let settings = parse(&input).unwrap();
    assert_eq!(settings.display.language, Language::En);
    assert_eq!(settings.display.palette, Palette::Monochrome);
    for (name, palette) in [
        ("tricolor", Palette::Tricolor),
        ("grayscale", Palette::Grayscale),
    ] {
        let parsed: Palette = serde_json::from_value(json!(name)).unwrap();
        assert_eq!(parsed, palette);
    }
    let minutes: Vec<_> = settings
        .stations
        .iter()
        .map(|stop| stop.effective_walk_minutes())
        .collect();
    assert_eq!(minutes, [None, Some(8), Some(0)]);
    let too_late: Vec<_> = settings
        .stations
        .iter()
        .map(|stop| stop.too_late())
        .collect();
    assert_eq!(too_late, [TooLate::Remove, TooLate::Keep, TooLate::Remove]);
}

#[test]
fn wildcard_directions_and_unicode_suffixes_match() {
    let mut input = base();
    input["stations"][0]["lines"] = json!({
        "*":["Universität Süd"], "2":["Kuhberg"], "N*":[], "70":["Blaubeuren"]
    });
    let config = parse(&input).unwrap();
    let stop = &config.stations[0];
    assert!(stop.matches("2", "Kuhberg (als Bus)"));
    assert!(stop.matches("9", "Universita\u{308}t Su\u{308}d"));
    assert!(stop.matches("N 3", "Ulm"));
    assert!(stop.matches("n4a", "Ulm"));
    assert!(!stop.matches("Nex", "Ulm"));
    assert!(!stop.matches("70", "Blaustein"));
}

#[test]
fn invalid_line_filters_are_rejected() {
    for lines in [
        json!([]),
        json!({"2": "Kuhberg"}),
        json!({"2": ["   "]}),
        json!({"2": [], " 2 ": []}),
        json!({"": []}),
    ] {
        let mut input = base();
        input["stations"][0]["lines"] = lines;
        assert!(parse(&input).is_err());
    }
}

#[test]
fn route_labels_use_natural_order_and_deduplicate() {
    assert_eq!(
        sorted_lines(["N10", "10", "2", "N2", "2", "", "70"].map(str::to_owned)),
        ["2", "10", "70", "N2", "N10"]
    );
}

#[test]
fn rotation_and_version_validation_use_versioned_snapshots() {
    let start = chrono::DateTime::from_timestamp(0, 0).unwrap();
    let mut snapshot = Snapshot {
        schema: DATA_SCHEMA.into(),
        version: DATA_VERSION,
        language: Language::De,
        palette: Palette::Tricolor,
        rotation_seconds: 20,
        panel: Default::default(),
        default_board: 0,
        started_at: start,
        updated_at: start,
        timetable: TimetableStatus::default(),
        boards: (0..3)
            .map(|id| Board {
                id: id.to_string(),
                name: id.to_string(),
                walk_minutes: None,
                walk_lead_minutes: ding_departures::config::DEFAULT_WALK_LEAD_MINUTES,
                run_minutes: ding_departures::config::DEFAULT_RUN_MINUTES,
                too_late: Default::default(),
                source: Source::Unavailable,
                stale_at: start,
                timetable_through: None,
                lines: vec![],
                departures: vec![],
                notices: vec![],
                pull: Pull::default(),
                live_missing: Vec::new(),
            })
            .collect(),
        requests: Default::default(),
        sources: Default::default(),
    };
    snapshot.validate().unwrap();
    for (seconds, station) in [(0, 0), (19, 0), (20, 1), (39, 1), (40, 2), (60, 0)] {
        assert_eq!(
            snapshot.active(start + TimeDelta::seconds(seconds)).0,
            station
        );
    }
    assert_eq!(snapshot.active(start + TimeDelta::seconds(70)).1, 3);
    snapshot.version += 1;
    assert!(snapshot.validate().is_err());
}

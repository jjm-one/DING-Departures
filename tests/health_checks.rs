// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! The `--health` checks Docker runs inside the collector and panel images.

use std::{fs, path::PathBuf, process::Command};

struct Directory(PathBuf);

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn directory(name: &str) -> Directory {
    let path = std::env::temp_dir().join(format!("ding-health-{name}-{}", std::process::id()));
    fs::create_dir_all(&path).unwrap();
    Directory(path)
}

fn check(binary: &str, variable: &str, path: &PathBuf) -> (bool, String) {
    let output = Command::new(binary)
        .arg("--health")
        .env(variable, path)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout).to_string()
        + &String::from_utf8_lossy(&output.stderr);
    (output.status.success(), text)
}

#[test]
fn collector_is_healthy_only_with_a_recent_dataset() {
    let directory = directory("collector");
    let dataset = directory.0.join("dataset.json");
    let collector = env!("CARGO_BIN_EXE_collector");
    let (ok, text) = check(collector, "BOARD_DATASET", &dataset);
    assert!(!ok && text.contains("no_dataset"), "{text}");

    let write = |updated: chrono::DateTime<chrono::Utc>| {
        let json = serde_json::json!({
            "schema": "ding-station-display.dataset", "version": 1, "language": "de",
            "palette": "tricolor", "rotation_seconds": 20,
            "started_at": updated, "updated_at": updated,
            "timetable": {"checked_at": null, "next_check_at": null, "fetching": false,
                "error": null, "consecutive_failures": 0, "cached_stops": 0},
            "requests": {"last_5_minutes": 0, "last_hour": 0, "failures_last_hour": 0,
                "total": 0, "failures_total": 0},
            "boards": [{"id": "de:08421:1350", "name": "Ulm", "walk_minutes": null, "too_late": "remove",
                "source": "ding", "stale_at": updated + chrono::TimeDelta::minutes(5),
                "timetable_through": null, "lines": [], "departures": [], "notices": [],
                "pull": {"attempted_at": null, "succeeded_at": null, "next_at": null,
                    "elapsed_ms": null, "attempts": 0, "successes": 0,
                    "consecutive_failures": 0, "error": null}}]
        });
        fs::write(&dataset, json.to_string()).unwrap();
    };
    write(chrono::Utc::now());
    let (ok, text) = check(collector, "BOARD_DATASET", &dataset);
    assert!(ok && text.contains("healthy"), "{text}");
    write(chrono::Utc::now() - chrono::TimeDelta::minutes(30));
    let (ok, text) = check(collector, "BOARD_DATASET", &dataset);
    assert!(!ok && text.contains("dataset_silent"), "{text}");
}

#[test]
fn panel_service_is_healthy_only_with_a_fresh_heartbeat() {
    let directory = directory("panel");
    let status = directory.0.join("status.json");
    let spi = env!("CARGO_BIN_EXE_spi");
    let (ok, text) = check(spi, "EPD_STATUS", &status);
    assert!(!ok && text.contains("no_status"), "{text}");

    let write = |heartbeat: chrono::DateTime<chrono::Utc>| {
        let json = serde_json::json!({
            "schema": "ding-station-display.panel", "version": 1,
            "started_at": heartbeat, "heartbeat_at": heartbeat, "mode": "full",
            "panel": "waveshare-7.5-b-v2", "palette": "tricolor",
            "interval_seconds": 180, "full_refreshes": 1, "partial_refreshes": 0,
            "unchanged": 0, "last_refresh_at": null, "last_refresh_ms": null,
            "last_station": null, "last_error": null
        });
        fs::write(&status, json.to_string()).unwrap();
    };
    write(chrono::Utc::now());
    assert!(check(spi, "EPD_STATUS", &status).0);
    write(chrono::Utc::now() - chrono::TimeDelta::minutes(20));
    let (ok, text) = check(spi, "EPD_STATUS", &status);
    assert!(!ok && text.contains("no_heartbeat"), "{text}");
}

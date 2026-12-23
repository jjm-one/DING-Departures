// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! The configuration in `stations.json`: stops, line filters and display settings.

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::Path,
};
use unicode_normalization::UnicodeNormalization;

/// Where the service reads `stations.json` inside the container.
pub const SETTINGS_PATH: &str = "/config/stations.json";
/// Marker file the host-time overlay creates once NTP has synchronized.
pub const NTP_MARKER: &str = "/host-time/synchronized";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
/// Language of the board and the diagnostics.
pub enum Language {
    #[default]
    /// German.
    De,
    /// English.
    En,
}

impl Language {
    /// Picks the German or English text.
    pub fn pick<'a>(self, de: &'a str, en: &'a str) -> &'a str {
        match self {
            Self::De => de,
            Self::En => en,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
/// What happens to departures that read "too late" (`zu knapp`): leaving
/// now would miss them, but they have not gone yet.
pub enum TooLate {
    /// Leave the board early: in the browser as soon as they read "too
    /// late", on the panel with its next full refresh (removing a row moves
    /// the rows below, which only a full refresh can show).
    #[default]
    Remove,
    /// Stay, reading "too late", until they depart.
    Keep,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
/// Inks the board is drawn in; the accent ink is red, dark grey or black.
pub enum Palette {
    /// Black, white and red.
    #[default]
    Tricolor,
    /// Black, white and grey: red becomes dark grey.
    Grayscale,
    /// Black and white: red becomes black.
    Monochrome,
}

/// Schema identifier for station configuration files.
pub const STATIONS_SCHEMA: &str = "ding-departures.stations";
/// Current station configuration version. Version 1 files are still read;
/// they may carry the per-stop `leave_in.walk_lead_minutes`, which version 2
/// replaced by `display.walk_lead_minutes`.
pub const STATIONS_VERSION: u16 = 2;
/// The oldest station configuration version still read.
const STATIONS_OLDEST: u16 = 1;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
/// The parsed `stations.json`.
pub struct Settings {
    /// Station configuration schema identifier.
    pub schema: String,
    /// Station configuration format version.
    pub version: u16,
    #[serde(default)]
    /// Board-wide settings.
    pub display: Display,
    /// Stops in display order.
    pub stations: Vec<Station>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
/// Board-wide settings (`display` in `stations.json`).
pub struct Display {
    /// Board language.
    pub language: Language,
    /// Inks to draw in.
    pub palette: Palette,
    /// Seconds each stop is shown when there are several.
    pub rotation_seconds: u32,
    /// The e-paper panel (`display.panel`).
    pub panel: PanelSettings,
    /// Minutes before the time to leave when the walking figure begins, for
    /// all stops. Unset: the first stop's `leave_in.walk_lead_minutes` (version 1 files),
    /// else 10.
    pub walk_lead_minutes: Option<u16>,
    /// Minutes the board shows "run" after the time to leave, before "too
    /// late", for all stops; 0 to go from "now" straight to "too late".
    /// Unset: 1.
    pub run_minutes: Option<u16>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
/// How the e-paper panel shows several stops and changed orders.
pub struct PanelSettings {
    /// Seconds between switching to the next stop; none: the panel stays on
    /// the default stop unless a button switches it.
    pub switch_seconds: Option<u32>,
    /// Whether a changed order of departures is shown with the next refresh,
    /// even if that needs a full refresh; otherwise rows keep their places
    /// until a full refresh is due anyway.
    pub sort: bool,
}

impl Default for PanelSettings {
    fn default() -> Self {
        Self {
            switch_seconds: None,
            sort: true,
        }
    }
}

impl Default for Display {
    fn default() -> Self {
        Self {
            language: Language::De,
            palette: Palette::Tricolor,
            rotation_seconds: 20,
            panel: PanelSettings::default(),
            walk_lead_minutes: None,
            run_minutes: None,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
/// One stop to show (`stations[]` in `stations.json`).
pub struct Station {
    /// DING stop ID, for example `de:08421:1350`.
    pub id: String,
    /// Name to show instead of the one DING reports.
    pub name: Option<String>,
    #[serde(default)]
    /// Lines to show, each with destinations to keep (empty: all).
    pub lines: BTreeMap<String, Vec<String>>,
    /// Optional walking-time guidance for this stop.
    pub leave_in: Option<LeaveIn>,
    #[serde(default)]
    /// The stop the panel shows when it does not switch between stops.
    pub default: bool,
    /// The board-wide walking-figure lead (`display.walk_lead_minutes`),
    /// filled in when the file is read.
    #[serde(skip)]
    pub walk_lead: u16,
    /// The board-wide "run" length (`display.run_minutes`), filled in when
    /// the file is read.
    #[serde(skip)]
    pub run: u16,
}

/// Default minutes before the time to leave when the walking figure begins.
pub const DEFAULT_WALK_LEAD_MINUTES: u16 = 10;
/// Largest configurable walking-figure lead time, in minutes.
pub const MAX_WALK_LEAD_MINUTES: u16 = 120;
/// Default minutes the board shows "run" after the time to leave.
pub const DEFAULT_RUN_MINUTES: u16 = 1;
/// Longest "run" state, in minutes.
pub const MAX_RUN_MINUTES: u16 = 10;

/// Serde default for the "run" state's length.
pub fn default_run_minutes() -> u16 {
    DEFAULT_RUN_MINUTES
}

/// Walking time and display options for the optional "Leave in" feature.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LeaveIn {
    /// Minutes to walk, including any boarding buffer.
    pub minutes: u16,
    /// Version 1 only: the walking-figure lead is board-wide now
    /// (`display.walk_lead_minutes`).
    #[serde(default)]
    pub walk_lead_minutes: Option<u16>,
    /// Whether to show and apply the configured walking time.
    #[serde(default = "leave_in_enabled")]
    pub enabled: bool,
    /// How departures that can no longer be reached are displayed.
    #[serde(default)]
    pub too_late: TooLate,
}

/// Serde default for stored and configured walking lead times.
pub const fn default_walk_lead_minutes() -> u16 {
    DEFAULT_WALK_LEAD_MINUTES
}

const fn leave_in_enabled() -> bool {
    true
}

/// Normalizes a service label or destination for matching.
pub fn service_key(value: &str) -> String {
    value
        .nfc()
        .collect::<String>()
        .to_lowercase()
        .replace(['ß', 'ẞ'], "ss")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

impl Station {
    /// Walking time used for the board and departure selection.
    pub fn effective_walk_minutes(&self) -> Option<u16> {
        self.leave_in
            .filter(|leave_in| leave_in.enabled)
            .map(|leave_in| leave_in.minutes)
    }

    /// Walking-figure lead time carried into the board dataset: the
    /// board-wide setting.
    pub fn walk_lead_minutes(&self) -> u16 {
        self.walk_lead
    }

    /// Minutes the board shows "run" after the time to leave.
    pub fn run_minutes(&self) -> u16 {
        self.run
    }

    /// Early-removal policy for this stop's departures.
    pub fn too_late(&self) -> TooLate {
        self.leave_in
            .map_or_else(TooLate::default, |leave_in| leave_in.too_late)
    }

    /// Whether a departure of `line` towards `direction` passes the line filter.
    pub fn matches(&self, line: &str, direction: &str) -> bool {
        if self.lines.is_empty() {
            return true;
        }
        let line = service_key(line);
        let suffix = line.strip_prefix('n').map(str::trim_start).unwrap_or("");
        let digits = suffix.bytes().take_while(u8::is_ascii_digit).count();
        let rest = &suffix[digits..];
        let night = digits > 0
            && (rest.is_empty() || rest.len() == 1 && rest.as_bytes()[0].is_ascii_lowercase());
        let direction = service_key(direction);
        [Some(line.as_str()), Some("*"), night.then_some("n*")]
            .into_iter()
            .flatten()
            .any(|key| {
                self.lines.get(key).is_some_and(|terms| {
                    terms.is_empty() || terms.iter().any(|term| direction.contains(term))
                })
            })
    }

    /// Name to show: the configured one, else the provider's, else the ID.
    pub fn title<'a>(&'a self, provider: Option<&'a str>) -> &'a str {
        self.name.as_deref().or(provider).unwrap_or(&self.id)
    }
}

impl Settings {
    /// Reads and validates `stations.json`.
    pub fn load(path: &Path) -> Result<Self> {
        let bytes = fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        Self::parse(&bytes)
    }

    /// Parses and validates `stations.json` contents.
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let mut settings: Self = serde_json::from_slice(bytes).context("invalid stations JSON")?;
        ensure!(
            settings.schema == STATIONS_SCHEMA,
            "unsupported station schema {:?}",
            settings.schema
        );
        ensure!(
            (STATIONS_OLDEST..=STATIONS_VERSION).contains(&settings.version),
            "unsupported station version {}; expected {STATIONS_OLDEST} or {STATIONS_VERSION}",
            settings.version
        );
        ensure!(
            settings.version == STATIONS_OLDEST
                || settings.stations.iter().all(|station| station
                    .leave_in
                    .is_none_or(|leave_in| leave_in.walk_lead_minutes.is_none())),
            "leave_in.walk_lead_minutes is gone in version 2: use display.walk_lead_minutes"
        );
        ensure!(
            (5..=3600).contains(&settings.display.rotation_seconds),
            "rotation_seconds must be 5–3600"
        );
        ensure!(
            !settings.stations.is_empty() && settings.stations.len() <= 16,
            "configure 1–16 stations"
        );
        ensure!(
            settings
                .display
                .panel
                .switch_seconds
                .is_none_or(|seconds| (30..=86_400).contains(&seconds)),
            "panel.switch_seconds must be 30–86400"
        );
        ensure!(
            settings
                .stations
                .iter()
                .filter(|station| station.default)
                .count()
                <= 1,
            "mark at most one station as default"
        );
        let mut ids = HashSet::new();
        for station in &mut settings.stations {
            station.id = station.id.trim().to_owned();
            ensure!(
                station.id.len() <= 80
                    && station.id.contains(':')
                    && station
                        .id
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b":_-".contains(&c)),
                "invalid parent stop ID: {}",
                station.id
            );
            ensure!(
                ids.insert(station.id.clone()),
                "duplicate stop {}",
                station.id
            );
            ensure!(
                station
                    .leave_in
                    .is_none_or(|leave_in| leave_in.minutes <= 120),
                "{}: leave_in.minutes must be at most 120",
                station.id
            );
            ensure!(
                station
                    .leave_in
                    .and_then(|leave_in| leave_in.walk_lead_minutes)
                    .is_none_or(|minutes| minutes <= MAX_WALK_LEAD_MINUTES),
                "{}: leave_in.walk_lead_minutes must be at most {MAX_WALK_LEAD_MINUTES}",
                station.id
            );
            if let Some(name) = station.name.as_mut() {
                *name = name.trim().nfc().collect();
                ensure!(
                    !name.is_empty() && name.chars().count() <= 120,
                    "{}: invalid display name",
                    station.id
                );
            }
            let mut filters = BTreeMap::new();
            for (line, terms) in std::mem::take(&mut station.lines) {
                let key = service_key(&line);
                ensure!(
                    !key.is_empty() && key.len() <= 64,
                    "{}: invalid line",
                    station.id
                );
                let terms: Vec<_> = terms.iter().map(|term| service_key(term)).collect();
                ensure!(
                    terms
                        .iter()
                        .all(|term| !term.is_empty() && term.len() <= 160),
                    "{}: invalid destination filter",
                    station.id
                );
                ensure!(
                    filters.insert(key, terms).is_none(),
                    "{}: duplicate line filter",
                    station.id
                );
            }
            station.lines = filters;
        }
        let legacy = settings.stations.iter().find_map(|station| {
            station
                .leave_in
                .and_then(|leave_in| leave_in.walk_lead_minutes)
        });
        let walk_lead = settings
            .display
            .walk_lead_minutes
            .or(legacy)
            .unwrap_or(DEFAULT_WALK_LEAD_MINUTES);
        ensure!(
            walk_lead <= MAX_WALK_LEAD_MINUTES,
            "display.walk_lead_minutes must be at most {MAX_WALK_LEAD_MINUTES}"
        );
        let run = settings.display.run_minutes.unwrap_or(DEFAULT_RUN_MINUTES);
        ensure!(
            run <= MAX_RUN_MINUTES,
            "display.run_minutes must be at most {MAX_RUN_MINUTES}"
        );
        for station in &mut settings.stations {
            station.walk_lead = walk_lead;
            station.run = run;
        }
        Ok(settings)
    }
}

/// Whether the host clock is synchronized (or not checked in this setup).
pub fn clock_ready() -> bool {
    !Path::new("/host-time").is_dir() || Path::new(NTP_MARKER).is_file()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn disabling_leave_in_keeps_the_configured_walking_time() {
        let raw = r#"{"schema":"ding-departures.stations","version":1,"stations":[
            {"id":"de:08421:1350","leave_in":{"minutes":5,"enabled":false}},
            {"id":"de:08421:1019","leave_in":{"minutes":0}},
            {"id":"de:08421:1202"}]}"#;
        let config = Settings::parse(raw.as_bytes()).unwrap();
        assert_eq!(
            config.stations[0].leave_in.map(|leave_in| leave_in.minutes),
            Some(5)
        );
        assert_eq!(config.stations[0].effective_walk_minutes(), None);
        assert_eq!(config.stations[1].effective_walk_minutes(), Some(0));
        assert_eq!(config.stations[2].effective_walk_minutes(), None);
    }

    #[test]
    fn the_run_state_length_is_board_wide_and_optional() {
        let parse = |display: &str| {
            Settings::parse(
                format!(
                    r#"{{"schema":"ding-departures.stations","version":1,"display":{{{display}}},
                    "stations":[{{"id":"de:1:1"}},{{"id":"de:1:2"}}]}}"#
                )
                .as_bytes(),
            )
        };
        let runs = |config: Settings| {
            config
                .stations
                .iter()
                .map(Station::run_minutes)
                .collect::<Vec<_>>()
        };
        assert_eq!(runs(parse("").unwrap()), [1, 1]);
        assert_eq!(runs(parse(r#""run_minutes":3"#).unwrap()), [3, 3]);
        assert_eq!(runs(parse(r#""run_minutes":0"#).unwrap()), [0, 0]);
        assert!(parse(r#""run_minutes":11"#).is_err());
    }

    #[test]
    fn the_walking_figure_lead_is_board_wide() {
        let parse = |display: &str, leave_in: &str| {
            let raw = format!(
                r#"{{"schema":"ding-departures.stations","version":1,"display":{{{display}}},"stations":[
                {{"id":"de:1:1","leave_in":{{"minutes":5{leave_in}}}}},
                {{"id":"de:1:2","leave_in":{{"minutes":5,"walk_lead_minutes":20}}}},
                {{"id":"de:1:3"}}]}}"#
            );
            Settings::parse(raw.as_bytes())
        };
        let leads = |config: Settings| {
            config
                .stations
                .iter()
                .map(Station::walk_lead_minutes)
                .collect::<Vec<_>>()
        };
        // The display setting applies to every stop.
        assert_eq!(
            leads(parse(r#""walk_lead_minutes":3"#, "").unwrap()),
            [3, 3, 3]
        );
        // Older files: the first stop's own value, for all.
        assert_eq!(
            leads(parse("", r#","walk_lead_minutes":7"#).unwrap()),
            [7, 7, 7]
        );
        assert_eq!(leads(parse("", "").unwrap()), [20, 20, 20]);
        assert!(parse(r#""walk_lead_minutes":121"#, "").is_err());
    }

    #[test]
    fn line_and_direction_filters() {
        let raw = r#"{"schema":"ding-departures.stations","version":1,"stations":[{"id":"de:08421:1019","lines":{"2":["Süd"],"N*":[]}}]}"#;
        let config = Settings::parse(raw.as_bytes()).unwrap();
        assert!(config.stations[0].matches("2", "Universität Su\u{308}d (als Bus)"));
        assert!(config.stations[0].matches("N2", "Stadtwerke"));
        assert!(!config.stations[0].matches("N 2 ABC", "Stadtwerke"));
    }

    #[test]
    fn folding_normalizes_case_sharp_s_accents_and_spacing() {
        assert_eq!(service_key("  Große   Straße "), "grosse strasse");
        assert_eq!(service_key("GROẞE"), "grosse");
        // Composed and decomposed umlauts fold to the same text.
        assert_eq!(service_key("Su\u{308}d"), service_key("Süd"));
    }

    #[test]
    fn night_lines_and_titles() {
        let raw = r#"{"schema":"ding-departures.stations","version":1,"stations":[
            {"id":"de:08421:1350","lines":{"N*":[]}},
            {"id":"de:08421:1019","name":" Uni Süd ","lines":{"*":["Kuhberg"]}}]}"#;
        let config = Settings::parse(raw.as_bytes()).unwrap();
        let (night, any) = (&config.stations[0], &config.stations[1]);
        for line in ["N2", "n7", "N 12", "N7a"] {
            assert!(night.matches(line, "Ulm"), "{line}");
        }
        for line in ["N", "NX", "N7ab", "2"] {
            assert!(!night.matches(line, "Ulm"), "{line}");
        }
        assert!(any.matches("13", "Kuhberg Schulzentrum"));
        assert!(!any.matches("13", "Böfingen"));
        // Display name (trimmed) beats the provider's name, which beats the ID.
        assert_eq!(any.title(Some("DING name")), "Uni Süd");
        assert_eq!(night.title(Some("DING name")), "DING name");
        assert_eq!(night.title(None), "de:08421:1350");
    }

    #[test]
    fn version_two_drops_the_per_stop_walk_lead_but_version_one_keeps_it() {
        let file = |version: u8| {
            format!(
                r#"{{"schema":"ding-departures.stations","version":{version},"stations":[
                {{"id":"de:08421:1019","leave_in":{{"minutes":5,"walk_lead_minutes":7}}}}]}}"#
            )
        };
        let old = Settings::parse(file(1).as_bytes()).unwrap();
        assert_eq!(old.stations[0].walk_lead, 7);
        let error = Settings::parse(file(2).as_bytes()).unwrap_err().to_string();
        assert!(error.contains("display.walk_lead_minutes"), "{error}");
        assert!(Settings::parse(file(3).as_bytes()).is_err());
    }
}

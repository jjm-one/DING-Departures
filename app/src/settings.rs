// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! What the user chose, kept in the browser: stops with their walking time,
//! language and whether to animate.

use ding_departures::{
    config::{Language, TooLate},
    model::Vehicle,
};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeMap;

/// Most stops one browser keeps.
pub const MAX_STOPS: usize = 24;
/// Longest walk accepted, in minutes.
pub const MAX_WALK: u16 = 120;

/// A chosen stop.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedStop {
    /// DING stop ID.
    pub id: String,
    /// The stop's own name: "Multscherschule".
    pub name: String,
    /// The town: "Ulm".
    #[serde(default)]
    pub place: Option<String>,
    /// Walking time; the board shows "leave in" only with it.
    #[serde(default)]
    pub walk_minutes: Option<u16>,
    /// Former per-stop walking-figure lead, read once to seed the global
    /// setting and never saved again.
    #[serde(default, skip_serializing)]
    pub walk_lead_minutes: Option<u16>,
    /// Whether to show and apply walking time. Existing stops default to on.
    #[serde(default)]
    pub show_leave_in: Option<bool>,
    /// Kinds of vehicles serving it, for the stop's pictograms.
    #[serde(default)]
    pub vehicles: Vec<Vehicle>,
    /// Whether departures that read "too late" leave the board early.
    #[serde(default)]
    pub too_late: TooLate,
    /// Lines and optional destination filters; no entries shows all services.
    #[serde(default, deserialize_with = "read_lines")]
    pub lines: BTreeMap<String, Vec<String>>,
}

/// Reads either a line list or a map of lines to selected destinations.
fn read_lines<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, Vec<String>>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Lines {
        Directions(BTreeMap<String, Vec<String>>),
        LineList(Vec<String>),
    }
    Ok(match Lines::deserialize(deserializer)? {
        Lines::Directions(lines) => lines,
        Lines::LineList(lines) => lines.into_iter().map(|line| (line, Vec::new())).collect(),
    })
}

impl SavedStop {
    /// Walking time used by the board and the overview.
    pub fn effective_walk_minutes(&self) -> Option<u16> {
        self.walk_minutes
            .filter(|_| self.show_leave_in.unwrap_or(true))
    }

    /// Name on the board: "Ulm · Multscherschule".
    pub fn title(&self) -> String {
        match &self.place {
            Some(place) if !place.is_empty() && !self.name.contains(place.as_str()) => {
                format!("{place} · {}", self.name)
            }
            _ => self.name.clone(),
        }
    }
}

/// Everything the app keeps.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Format version, currently 1.
    pub version: u16,
    /// Language of the app and the board.
    pub language: Language,
    /// Animate the board and the pages.
    pub animations: bool,
    /// Minutes before leaving when the walking figure starts, for all stops.
    pub walk_lead_minutes: Option<u16>,
    /// Minutes the board shows "run" after the time to leave, for all stops.
    #[serde(default)]
    pub run_minutes: Option<u16>,
    /// Stops in the order shown.
    pub stops: Vec<SavedStop>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            version: 1,
            language: Language::De,
            animations: true,
            walk_lead_minutes: None,
            run_minutes: None,
            stops: Vec::new(),
        }
    }
}

/// Whether `id` looks like a DING stop ID (`de:08421:1202`).
pub fn valid_id(id: &str) -> bool {
    (3..=80).contains(&id.len())
        && id.contains(':')
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b":_-".contains(&byte))
}

impl Settings {
    /// Reads saved settings; anything unreadable or invalid is dropped, so a
    /// damaged entry never locks the app.
    pub fn parse(json: &str, language: Language) -> Self {
        let mut settings: Self = serde_json::from_str(json).unwrap_or(Self {
            language,
            ..Self::default()
        });
        if settings.version != 1 {
            settings = Self {
                language,
                ..Self::default()
            };
        }
        let mut seen = Vec::new();
        settings.stops.retain(|stop| {
            let keep = valid_id(&stop.id)
                && !stop.name.trim().is_empty()
                && stop.name.chars().count() <= 120
                && !seen.contains(&stop.id);
            seen.push(stop.id.clone());
            keep
        });
        settings.stops.truncate(MAX_STOPS);
        // Settings from before the global walking-figure lead take the first
        // stop's own value.
        let legacy = settings
            .stops
            .iter()
            .find_map(|stop| stop.walk_lead_minutes);
        settings.walk_lead_minutes = settings
            .walk_lead_minutes
            .or(legacy)
            .map(|minutes| minutes.min(ding_departures::config::MAX_WALK_LEAD_MINUTES));
        for stop in &mut settings.stops {
            stop.walk_minutes = stop.walk_minutes.filter(|minutes| *minutes <= MAX_WALK);
            stop.walk_lead_minutes = None;
        }
        settings
    }

    /// Minutes before leaving when the walking figure starts, for all stops.
    pub fn walk_lead(&self) -> u16 {
        self.walk_lead_minutes
            .unwrap_or(ding_departures::config::DEFAULT_WALK_LEAD_MINUTES)
    }

    /// Minutes the board shows "run" after the time to leave.
    pub fn run(&self) -> u16 {
        self.run_minutes
            .unwrap_or(ding_departures::config::DEFAULT_RUN_MINUTES)
            .min(ding_departures::config::MAX_RUN_MINUTES)
    }

    /// Sets the "run" length for all stops.
    pub fn set_run(&mut self, minutes: u16) {
        self.run_minutes = Some(minutes.min(ding_departures::config::MAX_RUN_MINUTES));
    }

    /// Sets the walking-figure lead for all stops.
    pub fn set_walk_lead(&mut self, minutes: u16) {
        self.walk_lead_minutes = Some(minutes.min(ding_departures::config::MAX_WALK_LEAD_MINUTES));
    }

    /// The settings as saved.
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// The stop `id`, if chosen.
    pub fn stop(&self, id: &str) -> Option<&SavedStop> {
        self.stops.iter().find(|stop| stop.id == id)
    }

    /// Adds a stop at the end; false if it is there or the list is full.
    pub fn add(&mut self, stop: SavedStop) -> bool {
        if self.stops.len() >= MAX_STOPS || self.stop(&stop.id).is_some() || !valid_id(&stop.id) {
            return false;
        }
        self.stops.push(stop);
        true
    }

    /// Removes the stop `id`.
    pub fn remove(&mut self, id: &str) {
        self.stops.retain(|stop| stop.id != id);
    }

    /// Moves the stop `id` one place up (`-1`) or down (`1`).
    pub fn shift(&mut self, id: &str, by: isize) {
        if let Some(index) = self.stops.iter().position(|stop| stop.id == id) {
            let target = index as isize + by;
            if (0..self.stops.len() as isize).contains(&target) {
                self.stops.swap(index, target as usize);
            }
        }
    }

    /// Sets whether departures that read "too late" leave the board of `id`
    /// early.
    pub fn set_too_late(&mut self, id: &str, too_late: TooLate) {
        if let Some(stop) = self.stops.iter_mut().find(|stop| stop.id == id) {
            stop.too_late = too_late;
        }
    }

    /// Updates the stop's display switch without discarding the walking time.
    pub fn set_leave_in(&mut self, id: &str, enabled: bool) {
        if let Some(stop) = self.stops.iter_mut().find(|stop| stop.id == id) {
            stop.show_leave_in = Some(enabled);
        }
    }

    /// Updates the service filter of a saved stop.
    pub fn edit_lines(&mut self, id: &str, edit: impl FnOnce(&mut BTreeMap<String, Vec<String>>)) {
        if let Some(stop) = self.stops.iter_mut().find(|stop| stop.id == id) {
            edit(&mut stop.lines);
        }
    }

    /// Sets the walking time of `id`: minutes, or none to hide "leave in".
    pub fn set_walk(&mut self, id: &str, minutes: Option<u16>) {
        if let Some(stop) = self.stops.iter_mut().find(|stop| stop.id == id) {
            stop.walk_minutes = minutes.filter(|minutes| *minutes <= MAX_WALK);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stop(id: &str) -> SavedStop {
        SavedStop {
            id: id.into(),
            name: "Multscherschule".into(),
            place: Some("Ulm".into()),
            walk_minutes: Some(5),
            walk_lead_minutes: None,
            vehicles: vec![Vehicle::Tram],
            too_late: TooLate::Remove,
            lines: BTreeMap::new(),
            show_leave_in: None,
        }
    }

    #[test]
    fn old_line_lists_and_walks_migrate_and_new_choices_persist() {
        let raw = r#"{"stops":[{"id":"de:1:2","name":"A","walk_minutes":5,"lines":["2","N*"]}]}"#;
        let mut settings = Settings::parse(raw, Language::En);
        assert_eq!(
            settings.stops[0].lines.keys().collect::<Vec<_>>(),
            &["2", "N*"]
        );
        assert_eq!(settings.stops[0].effective_walk_minutes(), Some(5));
        settings.set_leave_in("de:1:2", false);
        settings.edit_lines("de:1:2", |lines| {
            lines.insert("2".into(), vec!["Kuhberg".into()]);
        });
        let reloaded = Settings::parse(&settings.to_json(), Language::En);
        assert_eq!(reloaded.stops[0].walk_minutes, Some(5));
        assert_eq!(reloaded.stops[0].effective_walk_minutes(), None);
        assert_eq!(reloaded.stops[0].lines["2"], ["Kuhberg"]);
    }

    #[test]
    fn the_walking_figure_lead_is_global_and_migrates_from_the_first_stop() {
        let raw = r#"{"stops":[
            {"id":"de:1:1","name":"A","walk_lead_minutes":4},
            {"id":"de:1:2","name":"B","walk_lead_minutes":12}
        ]}"#;
        let mut settings = Settings::parse(raw, Language::De);
        assert_eq!(settings.walk_lead(), 4);
        // Saved once, globally; the per-stop values are gone.
        let json = settings.to_json();
        assert!(json.contains(r#""walk_lead_minutes":4"#));
        assert_eq!(json.matches("walk_lead_minutes").count(), 1);
        settings.set_walk_lead(500);
        assert_eq!(
            settings.walk_lead(),
            ding_departures::config::MAX_WALK_LEAD_MINUTES
        );
        assert_eq!(
            Settings::default().walk_lead(),
            ding_departures::config::DEFAULT_WALK_LEAD_MINUTES
        );
        // The "run" length: one minute unless set, and saved globally.
        assert_eq!(settings.run(), 1);
        settings.set_run(3);
        let reloaded = Settings::parse(&settings.to_json(), Language::De);
        assert_eq!(reloaded.run(), 3);
        settings.set_run(99);
        assert_eq!(settings.run(), ding_departures::config::MAX_RUN_MINUTES);
    }

    #[test]
    fn settings_survive_a_round_trip_and_damage() {
        let mut settings = Settings::default();
        assert!(settings.add(stop("de:08421:1202")));
        assert!(!settings.add(stop("de:08421:1202")));
        assert!(!settings.add(stop("not an id")));
        let json = settings.to_json();
        assert_eq!(Settings::parse(&json, Language::En), settings);
        // Damaged or foreign data gives the defaults in the browser's language.
        let fresh = Settings::parse("{broken", Language::En);
        assert_eq!(fresh.language, Language::En);
        assert!(fresh.stops.is_empty());
        assert!(
            Settings::parse(r#"{"version":7}"#, Language::De)
                .stops
                .is_empty()
        );
        // Invalid entries are dropped one by one.
        let mixed = r#"{"version":1,"language":"en","stops":[
            {"id":"de:08421:1202","name":"A","walk_minutes":500},
            {"id":"bad id","name":"B"},
            {"id":"de:08421:1202","name":"Again"},
            {"id":"de:08421:1350","name":" "}
        ]}"#;
        let parsed = Settings::parse(mixed, Language::De);
        assert_eq!(parsed.stops.len(), 1);
        assert_eq!(parsed.stops[0].walk_minutes, None);
        assert!(parsed.animations);
    }

    #[test]
    fn stops_can_be_ordered_walked_and_removed() {
        let mut settings = Settings::default();
        for id in ["de:1:1", "de:1:2", "de:1:3"] {
            settings.add(stop(id));
        }
        settings.shift("de:1:3", -1);
        settings.shift("de:1:1", -1);
        let order: Vec<_> = settings.stops.iter().map(|stop| stop.id.as_str()).collect();
        assert_eq!(order, ["de:1:1", "de:1:3", "de:1:2"]);
        settings.set_walk("de:1:2", Some(121));
        assert_eq!(settings.stop("de:1:2").unwrap().walk_minutes, None);
        settings.set_walk("de:1:2", Some(8));
        assert_eq!(settings.stop("de:1:2").unwrap().walk_minutes, Some(8));
        settings.set_too_late("de:1:2", TooLate::Keep);
        assert_eq!(settings.stop("de:1:2").unwrap().too_late, TooLate::Keep);
        settings.remove("de:1:3");
        assert_eq!(settings.stops.len(), 2);
        assert_eq!(stop("x").title(), "Ulm · Multscherschule");
        let named = SavedStop {
            name: "Ulm Hbf".into(),
            ..stop("x")
        };
        assert_eq!(named.title(), "Ulm Hbf");
    }
}

/// Line names from a list separated by commas or spaces, without repeats.
pub fn parse_lines(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for line in text.split([',', ';', ' ']).map(str::trim) {
        if !line.is_empty()
            && line.len() <= 12
            && !lines.iter().any(|known| known.eq_ignore_ascii_case(line))
        {
            lines.push(line.to_owned());
        }
    }
    lines.truncate(40);
    lines
}

#[cfg(test)]
mod line_tests {
    #[test]
    fn line_lists_are_parsed() {
        assert_eq!(super::parse_lines(" 2, 5 N*;2 ,"), ["2", "5", "N*"]);
        assert!(super::parse_lines("  ").is_empty());
    }
}

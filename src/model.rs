// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! The dataset the collector writes and the web and panel services draw.

use crate::config::{Language, Palette};
use chrono::{DateTime, Utc};
use chrono_tz::Europe::Berlin;
use serde::{Deserialize, Serialize};

/// A moment in time (UTC).
pub type Time = DateTime<Utc>;
/// Schema name of the dataset.
pub const DATA_SCHEMA: &str = "ding-station-display.dataset";
/// Format version of the dataset.
pub const DATA_VERSION: u16 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
/// Kind of vehicle, for the line badge.
pub enum Vehicle {
    /// Bus.
    Bus,
    /// Tram.
    Tram,
    /// Train.
    Train,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
/// Where a board's departures come from.
pub enum Source {
    /// Live data from DING.
    Ding,
    /// The offline GTFS timetable.
    Timetable,
    /// Neither.
    Unavailable,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
/// One departure on a board.
pub struct Departure {
    /// Line name, for example `2` or `RE5`.
    pub line: String,
    /// Destination as shown.
    pub destination: String,
    /// Platform or stop point.
    pub platform: String,
    /// Kind of vehicle, if known.
    pub vehicle: Option<Vehicle>,
    /// Departure in the timetable.
    pub planned_at: Time,
    /// Live prediction, if any.
    pub predicted_at: Option<Time>,
    /// Whether the trip is cancelled.
    pub cancelled: bool,
    /// SWU's number of the vehicle that runs the trip, if SWU says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fleet: Option<u32>,
    /// How that vehicle is driven; set by the browser from SWU's vehicle
    /// list, never stored.
    #[serde(skip)]
    pub drive: Option<Drive>,
}

/// How a vehicle is driven, as far as SWU's list tells.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Drive {
    /// Only electric: trams and electric buses.
    Electric,
    /// A hybrid bus.
    Hybrid,
    /// A combustion engine only.
    Combustion,
}
impl Departure {
    /// When the departure actually leaves: the live prediction if there is
    /// one, otherwise the timetable.
    pub fn effective(&self) -> Time {
        self.predicted_at.unwrap_or(self.planned_at)
    }

    /// The deviation in whole minutes, `None` without a prediction. Late
    /// runs round to the nearest minute; early runs round up to a full
    /// minute, so any early running reads at least "−1 min" and nobody
    /// misses a service that leaves ahead of the timetable.
    pub fn delay_minutes(&self) -> Option<i64> {
        let seconds = (self.predicted_at? - self.planned_at).num_seconds();
        Some(if seconds < 0 {
            -((-seconds + 59) / 60)
        } else {
            (seconds + 30) / 60
        })
    }

    /// Board order: the next actual departure first. Equal actual times keep
    /// the timetable order, then the line, so the order never flickers.
    pub fn chronological(&self, other: &Self) -> std::cmp::Ordering {
        (
            self.effective(),
            self.planned_at,
            &self.line,
            &self.destination,
        )
            .cmp(&(
                other.effective(),
                other.planned_at,
                &other.line,
                &other.destination,
            ))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
/// A service notice shown below the departures.
pub struct Notice {
    /// Headline.
    pub title: String,
    /// Text.
    pub body: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
/// What the last good answer for a stop was like.
pub struct Answer {
    /// Whether the fallback server (EFA-BW) answered because DING did not.
    pub fallback: bool,
    /// Rows left out as implausible.
    pub rejected: u32,
    /// Rows left out as repeats.
    pub duplicates: u32,
    /// Predictions ignored for being far from the timetable.
    pub ignored_predictions: u32,
    /// Rows that took SWU's time (the collector's; the app counts its own).
    pub swu_merged: u32,
    /// Lines the stop advertises (serving lines); none if not known.
    pub serving_lines: Option<u32>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
/// The collector's DING requests for one stop.
pub struct Pull {
    /// Last attempt.
    pub attempted_at: Option<Time>,
    /// Last success.
    pub succeeded_at: Option<Time>,
    /// Next planned attempt.
    pub next_at: Option<Time>,
    /// Duration of the last request.
    pub elapsed_ms: Option<u64>,
    /// Attempts since start.
    pub attempts: u64,
    /// Successes since start.
    pub successes: u64,
    /// Failures in a row.
    pub consecutive_failures: u32,
    /// Error of the last attempt, if it failed.
    pub error: Option<String>,
    /// What the last good answer was like.
    #[serde(default)]
    pub answer: Answer,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
/// Everything shown for one stop.
pub struct Board {
    /// DING stop ID.
    pub id: String,
    /// Name shown.
    pub name: String,
    /// Walking time, if the "leave in" column is shown.
    pub walk_minutes: Option<u16>,
    /// Minutes before leaving when the walking figure starts.
    #[serde(default = "crate::config::default_walk_lead_minutes")]
    pub walk_lead_minutes: u16,
    /// Minutes the board shows "run" after the time to leave.
    #[serde(default = "crate::config::default_run_minutes")]
    pub run_minutes: u16,
    /// Whether departures that read "too late" leave the board early.
    pub too_late: crate::config::TooLate,
    /// Where the departures come from.
    pub source: Source,
    /// When the departures count as stale.
    pub stale_at: Time,
    /// Last service day in the offline timetable, if used.
    pub timetable_through: Option<chrono::NaiveDate>,
    /// Lines serving the stop.
    pub lines: Vec<String>,
    /// Upcoming departures in board order.
    pub departures: Vec<Departure>,
    /// Service notices.
    pub notices: Vec<Notice>,
    /// DING request statistics.
    pub pull: Pull,
    /// Real-time services that should cover the stop but have no live data
    /// now, such as `SWU`. The live marker says so.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub live_missing: Vec<String>,
}

impl Board {
    /// The live marker: "Live", or "Live · ohne SWU" while a real-time
    /// service of the stop has no live data.
    pub fn live_label(&self, language: crate::config::Language) -> String {
        if self.live_missing.is_empty() {
            "Live".into()
        } else {
            format!(
                "Live · {} {}",
                language.pick("ohne", "no"),
                self.live_missing.join(" / ")
            )
        }
    }

    /// The board as shown at `now`. Once its data are stale, the last live
    /// predictions no longer count: every departure reads "as scheduled" and
    /// keeps its timetable time and place.
    pub fn as_shown(&self, now: Time) -> std::borrow::Cow<'_, Board> {
        if now < self.stale_at || self.departures.iter().all(|row| row.predicted_at.is_none()) {
            return std::borrow::Cow::Borrowed(self);
        }
        let mut board = self.clone();
        for row in &mut board.departures {
            row.predicted_at = None;
        }
        board.departures.sort_by(Departure::chronological);
        std::borrow::Cow::Owned(board)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
/// State of the offline timetable download.
pub struct TimetableStatus {
    /// Last check for a new timetable.
    pub checked_at: Option<Time>,
    /// Next planned check.
    pub next_check_at: Option<Time>,
    /// Whether a download is running.
    pub fetching: bool,
    /// Error of the last check, if it failed.
    pub error: Option<String>,
    /// Failed checks in a row.
    pub consecutive_failures: u32,
    /// Stops cached from the timetable.
    pub cached_stops: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
/// The collector's dataset: what the web and panel services draw.
pub struct Snapshot {
    /// Always [`DATA_SCHEMA`].
    pub schema: String,
    /// Always [`DATA_VERSION`].
    pub version: u16,
    /// Board language.
    pub language: Language,
    /// Inks to draw in.
    pub palette: Palette,
    /// Seconds each stop is shown.
    pub rotation_seconds: u32,
    #[serde(default)]
    /// How the panel switches stops and shows changed orders.
    pub panel: crate::config::PanelSettings,
    #[serde(default)]
    /// The board the panel shows when it does not switch.
    pub default_board: usize,
    /// When the collector started.
    pub started_at: Time,
    /// When it last wrote the dataset.
    pub updated_at: Time,
    /// Offline timetable state.
    pub timetable: TimetableStatus,
    /// One board per configured stop.
    pub boards: Vec<Board>,
    /// DING requests of the collector.
    pub requests: crate::health::RequestStats,
    /// Whether DING and SWU answer, as the collector sees them.
    #[serde(default)]
    pub sources: crate::monitor::Sources,
}

impl Snapshot {
    /// Checks schema, version and that there is at least one board.
    pub fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.schema == DATA_SCHEMA
                && self.version == DATA_VERSION
                && !self.boards.is_empty()
                && self.rotation_seconds >= 5,
            "invalid or unsupported dataset"
        );
        Ok(())
    }

    /// Board index and notice page to show at `now` when stops rotate.
    pub fn active(&self, now: Time) -> (usize, u64) {
        let seconds = now.timestamp().max(0) as u64;
        let slot = seconds / u64::from(self.rotation_seconds);
        let count = self.boards.len() as u64;
        let index = slot % count;
        let notice = if count == 1 {
            seconds / 10
        } else {
            (slot / count) * u64::from(self.rotation_seconds.div_ceil(10))
                + seconds % u64::from(self.rotation_seconds) / 10
        };
        (index as usize, notice)
    }
}

/// Formats a time as `HH:MM` in German local time.
pub fn clock(time: Time) -> String {
    time.with_timezone(&Berlin).format("%H:%M").to_string()
}

/// Line names, deduplicated and in natural order (`2` before `10`).
pub fn sorted_lines(lines: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut list: Vec<_> = lines.into_iter().filter(|line| !line.is_empty()).collect();
    list.sort_unstable_by(|a, b| {
        fn key(line: &str) -> (&str, u32, &str) {
            let start = line
                .find(|c: char| c.is_ascii_digit())
                .unwrap_or(line.len());
            let end = start + line[start..].bytes().take_while(u8::is_ascii_digit).count();
            (
                &line[..start],
                line[start..end].parse().unwrap_or(u32::MAX),
                &line[end..],
            )
        }
        key(a).cmp(&key(b)).then_with(|| a.cmp(b))
    });
    list.dedup();
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_uses_berlin_time_across_daylight_saving() {
        assert_eq!(clock("2026-03-29T00:59:00Z".parse().unwrap()), "01:59");
        assert_eq!(clock("2026-03-29T01:00:00Z".parse().unwrap()), "03:00");
        assert_eq!(clock("2026-10-25T00:30:00Z".parse().unwrap()), "02:30");
        assert_eq!(clock("2026-10-25T01:30:00Z".parse().unwrap()), "02:30");
    }

    #[test]
    fn effective_time_prefers_the_prediction() {
        let planned: Time = "2026-12-11T17:00:00Z".parse().unwrap();
        let mut departure = Departure {
            line: "2".into(),
            destination: "Kuhberg".into(),
            platform: "A".into(),
            vehicle: None,
            planned_at: planned,
            predicted_at: None,
            cancelled: false,
            fleet: None,
            drive: None,
        };
        assert_eq!(departure.effective(), planned);
        departure.predicted_at = Some(planned + chrono::TimeDelta::minutes(3));
        assert_eq!(
            departure.effective(),
            planned + chrono::TimeDelta::minutes(3)
        );
    }

    #[test]
    fn board_order_follows_the_actual_departure() {
        let base: Time = "2026-12-11T17:00:00Z".parse().unwrap();
        let at = |minutes| base + chrono::TimeDelta::minutes(minutes);
        let row = |line: &str, planned, predicted: Option<i64>| Departure {
            line: line.into(),
            destination: "Kuhberg".into(),
            platform: "A".into(),
            vehicle: None,
            planned_at: at(planned),
            predicted_at: predicted.map(at),
            cancelled: false,
            fleet: None,
            drive: None,
        };
        let mut rows = [
            row("delayed", 0, Some(8)), // leaves 17:08
            row("on time", 5, Some(5)), // leaves 17:05
            row("scheduled", 6, None),  // leaves 17:06 (no live data)
            row("early", 9, Some(4)),   // leaves 17:04
            row("same, later plan", 7, Some(8)),
        ];
        rows.sort_by(Departure::chronological);
        let order: Vec<_> = rows.iter().map(|row| row.line.as_str()).collect();
        // Equal actual times keep the timetable order.
        assert_eq!(
            order,
            [
                "early",
                "on time",
                "scheduled",
                "delayed",
                "same, later plan"
            ]
        );
    }

    #[test]
    fn early_running_rounds_up_to_a_full_minute() {
        let planned: Time = "2026-12-14T15:12:00Z".parse().unwrap();
        let delay = |seconds: i64| {
            Departure {
                line: "2".into(),
                destination: "Kuhberg".into(),
                platform: "C".into(),
                vehicle: None,
                planned_at: planned,
                predicted_at: Some(planned + chrono::TimeDelta::seconds(seconds)),
                cancelled: false,
                fleet: None,
                drive: None,
            }
            .delay_minutes()
            .unwrap()
        };
        assert_eq!(delay(0), 0);
        assert_eq!(delay(-1), -1);
        assert_eq!(delay(-40), -1);
        assert_eq!(delay(-60), -1);
        assert_eq!(delay(-61), -2);
        // Late: to the nearest minute.
        assert_eq!(delay(29), 0);
        assert_eq!(delay(30), 1);
        assert_eq!(delay(241), 4);
    }

    #[test]
    fn stale_boards_read_as_planned() {
        let now: Time = "2026-12-13T12:00:00Z".parse().unwrap();
        let at = |minutes| now + chrono::TimeDelta::minutes(minutes);
        let row = |line: &str, planned, predicted: Option<i64>| Departure {
            line: line.into(),
            destination: "Kuhberg".into(),
            platform: "1".into(),
            vehicle: None,
            planned_at: at(planned),
            predicted_at: predicted.map(at),
            cancelled: false,
            fleet: None,
            drive: None,
        };
        let board = Board {
            id: "de:08421:1350".into(),
            name: "Ulm".into(),
            walk_minutes: None,
            walk_lead_minutes: crate::config::DEFAULT_WALK_LEAD_MINUTES,
            run_minutes: crate::config::DEFAULT_RUN_MINUTES,
            too_late: Default::default(),
            source: Source::Ding,
            stale_at: at(1),
            timetable_through: None,
            lines: vec![],
            departures: vec![row("late", 5, Some(12)), row("early", 10, Some(8))],
            notices: vec![],
            pull: Pull::default(),
            live_missing: Vec::new(),
        };
        // Current data keep their predictions.
        assert!(matches!(board.as_shown(now), std::borrow::Cow::Borrowed(_)));
        // Stale data drop them and return to timetable order.
        let shown = board.as_shown(at(1));
        assert!(
            shown
                .departures
                .iter()
                .all(|row| row.predicted_at.is_none())
        );
        let lines: Vec<_> = shown
            .departures
            .iter()
            .map(|row| row.line.as_str())
            .collect();
        assert_eq!(lines, ["late", "early"]);
    }

    #[test]
    fn single_stop_pages_notices_every_ten_seconds() {
        let start = chrono::DateTime::from_timestamp(1_000, 0).unwrap();
        let snapshot = Snapshot {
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
            boards: vec![Board {
                id: "de:08421:1350".into(),
                name: "Ulm".into(),
                walk_minutes: None,
                walk_lead_minutes: crate::config::DEFAULT_WALK_LEAD_MINUTES,
                run_minutes: crate::config::DEFAULT_RUN_MINUTES,
                too_late: Default::default(),
                source: Source::Ding,
                stale_at: start,
                timetable_through: None,
                lines: vec![],
                departures: vec![],
                notices: vec![],
                pull: Pull::default(),
                live_missing: Vec::new(),
            }],
            requests: Default::default(),
            sources: Default::default(),
        };
        assert_eq!(snapshot.active(start), (0, 100));
        assert_eq!(
            snapshot.active(start + chrono::TimeDelta::seconds(25)),
            (0, 102)
        );
        let mut empty = snapshot.clone();
        empty.boards.clear();
        assert!(empty.validate().is_err());
        let mut fast = snapshot;
        fast.rotation_seconds = 4;
        assert!(fast.validate().is_err());
    }
}

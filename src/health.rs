// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! Service status and health, shared by the services and the diagnostics.
//!
//! Each service reports on itself instead of anyone inspecting Docker: the
//! collector through its dataset, the panel service through a small status
//! file in its volume. The same functions decide health for the diagnostics
//! page and for each container's `--health` check, so Docker and the page
//! always agree.

use crate::{
    model::{Snapshot, Source, Time},
    storage,
};
use anyhow::{Result, ensure};
use chrono::TimeDelta;
use serde::{Deserialize, Serialize};
use std::{collections::VecDeque, path::Path};

/// Schema name of the panel status file.
pub const PANEL_SCHEMA: &str = "ding-station-display.panel";
/// Format version of the panel status file.
pub const PANEL_VERSION: u32 = 1;
/// Default location of the panel service's status file.
pub const PANEL_STATUS: &str = "/panel/status.json";
/// Where the local board leaves a manual refresh request for the panel
/// service: a volume of its own that the board (not root) can write to.
pub const PANEL_COMMAND: &str = "/requests/command.json";
/// Panel events kept in the status file.
pub const PANEL_EVENTS: usize = 20;

/// A refresh asked for on the diagnostics page.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum PanelAction {
    /// A thorough full refresh (once the panel has rested).
    Full,
    /// A fast full refresh (once the panel has rested).
    Fast,
    /// A partial refresh test: a window inverted and restored.
    PartialTest,
    /// A partial refresh test: a card with new text drawn and removed.
    PartialCard,
    /// The last planned partial refresh undone and made again.
    PartialReplay,
    /// The panel wiped white; the board returns after the panel's rest.
    Clear,
    /// The next stop, like the button.
    Next,
}

impl PanelAction {
    /// The form value and file name of the action.
    pub fn name(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Fast => "fast",
            Self::PartialTest => "partial-test",
            Self::PartialCard => "partial-card",
            Self::PartialReplay => "partial-replay",
            Self::Clear => "clear",
            Self::Next => "next",
        }
    }

    /// Parses [`Self::name`].
    pub fn parse(name: &str) -> Option<Self> {
        [
            Self::Full,
            Self::Fast,
            Self::PartialTest,
            Self::PartialCard,
            Self::PartialReplay,
            Self::Clear,
            Self::Next,
        ]
        .into_iter()
        .find(|action| action.name() == name)
    }
}

/// A manual refresh request (`/panel/command.json`).
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct PanelCommand {
    /// What to do.
    pub action: PanelAction,
    /// When it was asked for; old requests are ignored.
    pub requested_at: Time,
    /// For partial tests: how the data is sent (`previous`, `white` or
    /// `inverted`); the service's setting when missing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// For partial tests: `window` (a set-up per window) or `shared`; the
    /// service's setting when missing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cycle: Option<String>,
}

/// One refresh or request of the panel service, for the diagnostics.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
pub struct PanelEvent {
    /// When it finished.
    pub at: Option<Time>,
    /// `full`, `fast`, `partial`, `partial-test`, `next` or `error`.
    pub kind: String,
    /// How long it took, in milliseconds.
    pub ms: Option<u64>,
    /// How long the controller reported BUSY while refreshing: near zero
    /// means it did not refresh at all.
    pub busy_ms: Option<u64>,
    /// Partial windows.
    pub windows: Option<usize>,
    /// How a partial refresh sent its data.
    #[serde(default)]
    pub mode: Option<String>,
    /// Whether its windows had a set-up each (`window`) or one (`shared`).
    #[serde(default)]
    pub cycle: Option<String>,
    /// BUSY time of each window, in milliseconds.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub windows_busy_ms: Vec<u64>,
    /// Pixels in those windows.
    pub pixels: Option<usize>,
    /// Asked for on the diagnostics page.
    pub manual: bool,
    /// Stop shown.
    pub station: Option<String>,
    /// What went wrong, if anything.
    pub error: Option<String>,
}

/// The collector writes a snapshot at least every five minutes while it runs.
const COLLECTOR_SILENCE: TimeDelta = TimeDelta::minutes(15);
/// Grace beyond the panel's refresh interval before a missing heartbeat counts.
const PANEL_GRACE: TimeDelta = TimeDelta::minutes(10);

/// What the panel service reports about itself (`/panel/status.json`).
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
pub struct PanelStatus {
    /// Always [`PANEL_SCHEMA`].
    pub schema: String,
    /// Always [`PANEL_VERSION`].
    pub version: u32,
    /// When the service started.
    pub started_at: Option<Time>,
    /// Updated at least once a minute while the service runs.
    pub heartbeat_at: Option<Time>,
    /// `full` or `partial` (`EPD_REFRESH` as resolved for the panel).
    pub mode: String,
    /// Panel model (`EPD_PANEL`).
    pub panel: String,
    /// Palette the panel draws in, once it has read the dataset.
    pub palette: Option<crate::config::Palette>,
    /// Seconds between refreshes at most.
    pub interval_seconds: u64,
    /// Full refreshes since start.
    pub full_refreshes: u64,
    /// Partial refreshes since start.
    pub partial_refreshes: u64,
    /// Frames skipped because nothing visible had changed.
    pub unchanged: u64,
    /// When the last refresh finished.
    pub last_refresh_at: Option<Time>,
    /// How long it took.
    pub last_refresh_ms: Option<u64>,
    /// Stop it showed.
    pub last_station: Option<String>,
    /// Error of the last refresh, if it failed.
    pub last_error: Option<String>,
    /// Fast full refreshes since start (counted in `full_refreshes` too).
    #[serde(default)]
    pub fast_refreshes: u64,
    /// The last refresh: `full`, `fast`, `partial` or `partial-test`.
    #[serde(default)]
    pub last_kind: Option<String>,
    /// How long the controller reported BUSY during the last refresh.
    #[serde(default)]
    pub last_busy_ms: Option<u64>,
    /// When the last full refresh finished.
    #[serde(default)]
    pub last_full_at: Option<Time>,
    /// When the last partial refresh finished.
    #[serde(default)]
    pub last_partial_at: Option<Time>,
    /// Partial refreshes since the last full one.
    #[serde(default)]
    pub partials_since_full: u64,
    /// When the service plans to look again.
    #[serde(default)]
    pub next_refresh_at: Option<Time>,
    /// Whether the panel can refresh partially at all.
    #[serde(default)]
    pub supports_partial: bool,
    /// Devices and GPIO lines in use.
    #[serde(default)]
    pub wiring: Option<String>,
    /// A manual full refresh waiting for the panel's rest.
    #[serde(default)]
    pub pending: Option<PanelCommand>,
    /// The last refreshes and requests, newest first.
    #[serde(default)]
    pub events: VecDeque<PanelEvent>,
    /// How partial refreshes send their data (`EPD_PARTIAL_MODE`).
    #[serde(default)]
    pub partial_mode: Option<String>,
    /// Whether partial windows share a set-up (`EPD_PARTIAL_CYCLE`).
    #[serde(default)]
    pub partial_cycle: Option<String>,
    /// Partial refreshes before a full one (`EPD_MAX_PARTIALS`).
    #[serde(default)]
    pub max_partials: Option<u8>,
    /// When the panel may make its next full refresh, after its rest.
    #[serde(default)]
    pub full_allowed_at: Option<Time>,
    /// From when the hourly thorough full refresh is due.
    #[serde(default)]
    pub clean_due_at: Option<Time>,
    /// The next planned partial, fast full and thorough full refresh with
    /// the current data, as far as the service looked ahead.
    #[serde(default)]
    pub next_partial_at: Option<Time>,
    /// See `next_partial_at`.
    #[serde(default)]
    pub next_fast_at: Option<Time>,
    /// See `next_partial_at`.
    #[serde(default)]
    pub next_full_at: Option<Time>,
    /// How far ahead the service looked, and when.
    #[serde(default)]
    pub planned_until: Option<Time>,
}

impl PanelStatus {
    /// A fresh status for a service that starts at `now`.
    pub fn new(mode: &str, panel: &str, interval_seconds: u64, now: Time) -> Self {
        Self {
            schema: PANEL_SCHEMA.into(),
            version: PANEL_VERSION,
            started_at: Some(now),
            heartbeat_at: Some(now),
            mode: mode.into(),
            panel: panel.into(),
            interval_seconds,
            ..Self::default()
        }
    }

    /// Reads and validates a status file.
    pub fn load(path: &Path) -> Result<Self> {
        let status: Self = storage::read_json(path)?;
        ensure!(
            status.schema == PANEL_SCHEMA && status.version == PANEL_VERSION,
            "unsupported panel status format"
        );
        Ok(status)
    }

    /// All refreshes since start.
    pub fn refreshes(&self) -> u64 {
        self.full_refreshes + self.partial_refreshes
    }

    /// Records `event`, keeping the last [`PANEL_EVENTS`].
    pub fn push(&mut self, event: PanelEvent) {
        self.events.push_front(event);
        self.events.truncate(PANEL_EVENTS);
    }
}

/// DING requests of the collector, over all stops.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct RequestStats {
    /// Requests in the last five minutes.
    pub last_5_minutes: u64,
    /// Requests in the last hour.
    pub last_hour: u64,
    /// Failed requests in the last hour.
    pub failures_last_hour: u64,
    /// Requests since start.
    pub total: u64,
    /// Failed requests since start.
    pub failures_total: u64,
}

/// Sliding one-hour window of request outcomes behind `RequestStats`.
#[derive(Debug, Default)]
pub struct RequestLog {
    recent: std::collections::VecDeque<(Time, bool)>,
    total: u64,
    failures_total: u64,
}

impl RequestLog {
    /// Records a request at `at` that succeeded or not.
    pub fn record(&mut self, at: Time, ok: bool) {
        self.recent.push_back((at, ok));
        self.total += 1;
        self.failures_total += u64::from(!ok);
    }

    /// Counts up to `now`, dropping entries older than an hour.
    pub fn stats(&mut self, now: Time) -> RequestStats {
        let hour = now - TimeDelta::hours(1);
        while self.recent.front().is_some_and(|(at, _)| *at <= hour) {
            self.recent.pop_front();
        }
        let five = now - TimeDelta::minutes(5);
        RequestStats {
            last_5_minutes: self.recent.iter().filter(|(at, _)| *at > five).count() as u64,
            last_hour: self.recent.len() as u64,
            failures_last_hour: self.recent.iter().filter(|(_, ok)| !ok).count() as u64,
            total: self.total,
            failures_total: self.failures_total,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
/// How a service is doing.
pub enum State {
    /// Working as intended.
    Healthy,
    /// Working, but with reduced data (fallbacks, recent errors).
    Degraded,
    /// Not working: Docker marks the container unhealthy.
    Unhealthy,
    /// Not running in this setup (the e-paper output is optional).
    Inactive,
}

/// Why a service is in its state; the diagnostics page words it per language.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum Reason {
    /// Nothing to report.
    Ok,
    /// The collector has not written a dataset.
    NoDataset,
    /// The dataset is older than expected.
    DatasetSilent {
        /// Age of the dataset.
        minutes: i64,
    },
    /// Departures are stale: DING is not answering.
    StaleDepartures,
    /// The board shows the offline timetable.
    OfflineTimetable,
    /// Neither DING nor a timetable is available.
    NoTimetable,
    /// Timetable downloads keep failing.
    TimetableChecksFailing {
        /// Failed checks in a row.
        failures: u32,
    },
    /// The panel service has written no status.
    NoStatus,
    /// The panel service has not reported for too long.
    NoHeartbeat {
        /// Minutes since the last heartbeat.
        minutes: i64,
    },
    /// The last refresh failed.
    PanelError {
        /// The error.
        message: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
/// A service's state with its reason, as `--health` prints it.
pub struct Health {
    /// How the service is doing.
    pub state: State,
    #[serde(flatten)]
    /// Why.
    pub reason: Reason,
}

impl Health {
    fn new(state: State, reason: Reason) -> Self {
        Self { state, reason }
    }

    /// Whether Docker should consider the container healthy.
    pub fn passes(&self) -> bool {
        matches!(self.state, State::Healthy | State::Degraded)
    }
}

/// The collector is healthy while it keeps writing snapshots, and degraded
/// while it serves timetable or stale data instead of live departures.
pub fn collector(snapshot: Option<&Snapshot>, now: Time) -> Health {
    let Some(snapshot) = snapshot else {
        return Health::new(State::Unhealthy, Reason::NoDataset);
    };
    let silence = now - snapshot.updated_at;
    if silence > COLLECTOR_SILENCE {
        let minutes = silence.num_minutes();
        return Health::new(State::Unhealthy, Reason::DatasetSilent { minutes });
    }
    let boards = &snapshot.boards;
    if boards
        .iter()
        .any(|board| board.source == Source::Unavailable)
    {
        return Health::new(State::Degraded, Reason::NoTimetable);
    }
    if boards.iter().any(|board| board.source == Source::Timetable) {
        return Health::new(State::Degraded, Reason::OfflineTimetable);
    }
    if boards.iter().any(|board| now >= board.stale_at) {
        return Health::new(State::Degraded, Reason::StaleDepartures);
    }
    if snapshot.timetable.consecutive_failures > 0 {
        let failures = snapshot.timetable.consecutive_failures;
        return Health::new(State::Degraded, Reason::TimetableChecksFailing { failures });
    }
    Health::new(State::Healthy, Reason::Ok)
}

/// The panel service is inactive without a status file (web-only setups),
/// unhealthy when its heartbeat stops, and degraded after a panel error.
pub fn panel(status: Option<&PanelStatus>, now: Time) -> Health {
    let Some(status) = status else {
        return Health::new(State::Inactive, Reason::NoStatus);
    };
    let interval = TimeDelta::seconds(status.interval_seconds.min(3600) as i64);
    let silence = status.heartbeat_at.map_or(TimeDelta::MAX, |at| now - at);
    if silence > interval + PANEL_GRACE {
        let minutes = if silence == TimeDelta::MAX {
            0
        } else {
            silence.num_minutes()
        };
        return Health::new(State::Unhealthy, Reason::NoHeartbeat { minutes });
    }
    if let Some(message) = &status.last_error {
        let message = message.clone();
        return Health::new(State::Degraded, Reason::PanelError { message });
    }
    Health::new(State::Healthy, Reason::Ok)
}

/// Ends a `--health` check: prints the verdict and exits 0 when it passes.
pub fn exit_with(health: &Health) -> ! {
    let verdict = serde_json::to_string(health).unwrap_or_default();
    if health.passes() {
        println!("{verdict}");
        std::process::exit(0);
    }
    eprintln!("{verdict}");
    std::process::exit(1);
}

/// Whether the command line asks for the health check.
pub fn requested() -> bool {
    std::env::args().nth(1).as_deref() == Some("--health")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::{Language, Palette},
        model::{Board, DATA_SCHEMA, DATA_VERSION, Pull, TimetableStatus},
    };

    fn snapshot(now: Time) -> Snapshot {
        Snapshot {
            schema: DATA_SCHEMA.into(),
            version: DATA_VERSION,
            language: Language::De,
            palette: Palette::Tricolor,
            rotation_seconds: 20,
            panel: Default::default(),
            default_board: 0,
            started_at: now,
            updated_at: now,
            timetable: TimetableStatus::default(),
            boards: vec![Board {
                id: "de:08421:1350".into(),
                name: "Ulm".into(),
                walk_minutes: None,
                walk_lead_minutes: crate::config::DEFAULT_WALK_LEAD_MINUTES,
                run_minutes: crate::config::DEFAULT_RUN_MINUTES,
                too_late: Default::default(),
                source: Source::Ding,
                stale_at: now + TimeDelta::minutes(5),
                timetable_through: None,
                lines: vec![],
                departures: vec![],
                notices: vec![],
                pull: Pull::default(),
                live_missing: Vec::new(),
            }],
            requests: RequestStats::default(),
            sources: Default::default(),
        }
    }

    #[test]
    fn collector_health_follows_its_data() {
        let now: Time = "2026-12-11T22:00:00Z".parse().unwrap();
        let fresh = snapshot(now);
        assert_eq!(collector(Some(&fresh), now).state, State::Healthy);
        assert_eq!(collector(None, now).reason, Reason::NoDataset);

        let silent = collector(Some(&fresh), now + TimeDelta::minutes(20));
        assert_eq!(silent.state, State::Unhealthy);
        assert_eq!(silent.reason, Reason::DatasetSilent { minutes: 20 });
        assert!(!silent.passes());

        let mut offline = fresh.clone();
        offline.boards[0].source = Source::Timetable;
        let health = collector(Some(&offline), now);
        assert!(
            health.passes(),
            "a timetable fallback still serves the board"
        );
        assert_eq!(
            (health.state, health.reason),
            (State::Degraded, Reason::OfflineTimetable)
        );

        let mut stale = fresh.clone();
        stale.boards[0].stale_at = now;
        assert_eq!(collector(Some(&stale), now).reason, Reason::StaleDepartures);

        let mut failing = fresh;
        failing.timetable.consecutive_failures = 2;
        assert_eq!(
            collector(Some(&failing), now).reason,
            Reason::TimetableChecksFailing { failures: 2 }
        );
    }

    #[test]
    fn panel_health_follows_its_heartbeat() {
        let now: Time = "2026-12-11T22:00:00Z".parse().unwrap();
        assert_eq!(panel(None, now).state, State::Inactive);
        assert!(!panel(None, now).passes());

        let status = PanelStatus::new("full", "waveshare-7.5-b-v2", 180, now);
        assert_eq!(
            panel(Some(&status), now + TimeDelta::minutes(12)).state,
            State::Healthy
        );
        let silent = panel(Some(&status), now + TimeDelta::minutes(14));
        assert_eq!(silent.reason, Reason::NoHeartbeat { minutes: 14 });

        let mut failed = status.clone();
        failed.last_error = Some("busy timeout".into());
        assert_eq!(panel(Some(&failed), now).state, State::Degraded);

        let mut never = status;
        never.heartbeat_at = None;
        assert_eq!(
            panel(Some(&never), now).reason,
            Reason::NoHeartbeat { minutes: 0 }
        );
    }

    #[test]
    fn panel_status_round_trips_and_rejects_other_formats() {
        let directory = std::env::temp_dir().join(format!("ding-panel-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("status.json");
        let mut status = PanelStatus::new(
            "partial",
            "waveshare-7.5-b-v2",
            60,
            "2026-12-11T22:00:00Z".parse().unwrap(),
        );
        status.full_refreshes = 2;
        status.partial_refreshes = 5;
        storage::write_json(&path, &status).unwrap();
        let loaded = PanelStatus::load(&path).unwrap();
        assert_eq!(loaded, status);
        assert_eq!(loaded.refreshes(), 7);
        status.schema = "other".into();
        storage::write_json(&path, &status).unwrap();
        assert!(PanelStatus::load(&path).is_err());
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn request_log_counts_the_last_five_minutes_and_hour() {
        let now: Time = "2026-12-11T22:00:00Z".parse().unwrap();
        let mut log = RequestLog::default();
        for (minutes_ago, ok) in [(90, true), (50, false), (30, true), (4, true), (1, false)] {
            log.record(now - TimeDelta::minutes(minutes_ago), ok);
        }
        let stats = log.stats(now);
        assert_eq!(
            stats,
            RequestStats {
                last_5_minutes: 2,
                last_hour: 4,
                failures_last_hour: 2,
                total: 5,
                failures_total: 2,
            }
        );
        // Entries older than an hour are dropped for good.
        assert_eq!(log.recent.len(), 4);
        assert_eq!(log.stats(now + TimeDelta::hours(2)).last_hour, 0);
        assert_eq!(log.stats(now + TimeDelta::hours(2)).total, 5);
    }

    #[test]
    fn health_serializes_with_its_reason() {
        let health = Health::new(State::Unhealthy, Reason::NoHeartbeat { minutes: 3 });
        assert_eq!(
            serde_json::to_value(&health).unwrap(),
            serde_json::json!({"state": "unhealthy", "reason": "no_heartbeat", "minutes": 3})
        );
    }
}

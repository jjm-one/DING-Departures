// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! The e-paper service: draws the board on a Waveshare panel over SPI.
//!
//! Each round it reads the collector's dataset, draws the board for the
//! panel, plans the refresh with [`ding_departures::refresh`] and drives
//! the panel. It writes a status file for the diagnostics and the Docker
//! health check (`--health`).

use anyhow::{Context, Result, ensure};
use chrono::Utc;
use ding_departures::{
    config::clock_ready,
    health::{self, PanelStatus},
    model::{Snapshot, Time},
    panel::{Driver, LinuxIo, Model, Partial, Pins, Refresh},
    refresh::{
        Planner, Setup, Step, content,
        timing::{FULL_MINIMUM, PARTIAL_MINIMUM, pace, poll_seconds},
    },
    render::Resolution,
    storage,
};
use serde::{Deserialize, Serialize};
use std::{
    env, fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const LAST_REFRESH_VERSION: u16 = 1;

/// When the last refresh started, kept across restarts so a restart never
/// refreshes the panel sooner than the minimum interval allows.
#[derive(Serialize, Deserialize)]
struct LastRefresh {
    version: u16,
    at: Time,
}

/// Settings from the environment (see docs/configuration.md).
struct Config {
    model: Model,
    /// Partial refresh is available and switched on.
    partial: bool,
    /// Shortest interval between refreshes, in seconds.
    minimum: u64,
    data: PathBuf,
    state: PathBuf,
    status: PathBuf,
}

impl Config {
    /// Resolves the panel model, refresh mode, and shared-file paths.
    fn from_env() -> Result<Self> {
        let model = Model::parse(&value("EPD_PANEL", Model::DEFAULT.name()))?;
        let (partial, minimum) = refresh_mode(
            &value("EPD_REFRESH", "auto"),
            &value("EPD_INTERVAL_SECONDS", ""),
            model,
        )?;
        Ok(Self {
            model,
            partial,
            minimum,
            data: PathBuf::from(value("BOARD_DATASET", storage::DATASET)),
            state: PathBuf::from(value("EPD_STATE", "/panel/last-refresh.json")),
            status: PathBuf::from(value("EPD_STATUS", health::PANEL_STATUS)),
        })
    }

    /// Passes hardware-independent refresh settings to the planner.
    fn setup(&self) -> Setup {
        Setup {
            model: self.model,
            partial: self.partial,
            minimum: self.minimum,
        }
    }

    /// Opens SPI and the GPIO lines named by `EPD_*`.
    fn open(&self) -> Result<Driver<LinuxIo>> {
        let power = value("EPD_POWER_GPIO", "18");
        let pins = Pins {
            reset: gpio("EPD_RESET_GPIO", "17")?,
            dc: gpio("EPD_DC_GPIO", "25")?,
            busy: gpio("EPD_BUSY_GPIO", "24")?,
            power: if power == "none" {
                None
            } else {
                Some(power.parse().context("invalid EPD_POWER_GPIO")?)
            },
        };
        let spi = value("EPD_SPI_PATH", "/dev/epd-spi");
        let gpio = value("EPD_GPIO_PATH", "/dev/gpiochip0");
        let io = LinuxIo::open(Path::new(&spi), Path::new(&gpio), pins)?;
        Ok(Driver::new(io, self.model))
    }

    fn describe(&self) -> String {
        let model = self.model;
        let Resolution { width, height } = model.resolution();
        let full = match model.fast_seconds() {
            Some(fast) => format!(
                "full refresh about {fast} s (hourly {} s)",
                model.refresh_seconds().0
            ),
            None => format!("full refresh about {} s", model.refresh_seconds().0),
        };
        let partial = match (self.partial, model.refresh_seconds().1) {
            (true, Some(seconds)) => format!("black-and-white partial refresh about {seconds} s"),
            (false, Some(_)) => "partial refresh switched off".into(),
            _ => "no partial refresh".into(),
        };
        format!(
            "Panel {} ({width} × {height}): {full}, {partial}; every {} s at most",
            model.name(),
            self.minimum
        )
    }
}

fn main() -> Result<()> {
    if health::requested() {
        let status = PanelStatus::load(Path::new(&value("EPD_STATUS", health::PANEL_STATUS))).ok();
        health::exit_with(&health::panel(status.as_ref(), Utc::now()));
    }
    if ding_departures::print_version()? {
        return Ok(());
    }
    let stop = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(signal_hook::consts::SIGTERM, stop.clone())?;
    signal_hook::flag::register(signal_hook::consts::SIGINT, stop.clone())?;
    let config = Config::from_env()?;
    eprintln!("{}", config.describe());
    if let Some(parent) = config.state.parent() {
        fs::create_dir_all(parent)?;
    }
    // Status for the diagnostics and the health check; the heartbeat is
    // written at most once a minute to spare the SD card.
    let mode = if config.partial { "partial" } else { "full" };
    let mut status = PanelStatus::new(mode, config.model.name(), config.minimum, Utc::now());
    storage::write_json(&config.status, &status)?;
    let mut heartbeat = Instant::now();
    while !clock_ready() && !stop.load(Ordering::Relaxed) {
        pause(&stop, 2);
    }
    if let Ok(previous) = storage::read_json::<LastRefresh>(&config.state)
        && previous.version == LAST_REFRESH_VERSION
    {
        let age = (Utc::now() - previous.at).num_seconds().max(0) as u64;
        pause(&stop, FULL_MINIMUM.max(config.minimum).saturating_sub(age));
    }
    if stop.load(Ordering::Relaxed) {
        return Ok(());
    }
    let mut display = config.open()?;
    listen_for_button()?;
    let mut panel = Planner::default();
    while !stop.load(Ordering::Relaxed) {
        if PRESSED.swap(false, Ordering::Relaxed) {
            eprintln!("Button pressed: next stop");
            panel.press();
        }
        if heartbeat.elapsed() >= Duration::from_secs(60) {
            status.heartbeat_at = Some(Utc::now());
            storage::write_json(&config.status, &status)?;
            heartbeat = Instant::now();
        }
        if !clock_ready() {
            pause(&stop, 2);
            continue;
        }
        let snapshot = match storage::snapshot(&config.data) {
            Ok(snapshot) => snapshot,
            Err(error) => {
                if config.data.exists() {
                    eprintln!("No usable board snapshot: {error:#}");
                }
                pause(&stop, 5);
                continue;
            }
        };
        // Draw in a palette the panel can show: red becomes grey or black.
        let palette = config.model.palette(snapshot.palette);
        if status.palette != Some(palette) {
            if palette != snapshot.palette {
                eprintln!(
                    "{} cannot show the {:?} palette; drawing {palette:?} instead",
                    config.model.name(),
                    snapshot.palette
                );
            }
            status.palette = Some(palette);
        }
        let decision = panel.decide(&snapshot, Utc::now(), palette, config.setup());
        if decision.step == Step::Wait {
            if decision.target.is_empty() {
                status.unchanged += 1;
            }
            pause(&stop, poll_seconds(Utc::now()));
            continue;
        }
        let clean = panel.clean(config.model, Utc::now());
        let started_at = Utc::now();
        let started = Instant::now();
        storage::write_json(
            &config.state,
            &LastRefresh {
                version: LAST_REFRESH_VERSION,
                at: started_at,
            },
        )?;
        let result = match &decision.step {
            Step::Partial { frame, regions } => {
                let before = panel.shown().unwrap_or_default();
                display.draw(frame, Refresh::Partial(Partial { regions, before }))
            }
            _ if clean => display.draw(&decision.target, Refresh::Full),
            _ => display.draw(&decision.target, Refresh::Fast),
        };
        if let Err(error) = result {
            status.last_error = Some(format!("{error:#}"));
            status.heartbeat_at = Some(Utc::now());
            let _ = storage::write_json(&config.status, &status);
            return Err(error);
        }
        storage::write_json(
            &config.state,
            &LastRefresh {
                version: LAST_REFRESH_VERSION,
                at: Utc::now(),
            },
        )?;
        let full = decision.step == Step::Full;
        let view = decision.view;
        let shown = decision.data.clone();
        let kind = panel.record(decision, started_at, clean);
        let board = &shown.boards[view];
        let now = Utc::now();
        if full {
            status.full_refreshes += 1;
        } else {
            status.partial_refreshes += 1;
        }
        status.last_refresh_at = Some(now);
        status.last_refresh_ms = Some(started.elapsed().as_millis() as u64);
        status.last_station = Some(board.name.clone());
        status.last_error = None;
        status.heartbeat_at = Some(now);
        storage::write_json(&config.status, &status)?;
        heartbeat = Instant::now();
        eprintln!("{kind}: {}", board.name);
        wait_for_next(&stop, &config, &panel, &shown, view, started_at);
    }
    Ok(())
}

/// Waits until the next refresh. Every minute from 15 minutes before
/// leaving; otherwise every 2:30 or 5 minutes, brought forward to the next
/// minute by new data, by a departure coming within 25 or 15 minutes, or by
/// red from new data that has waited long enough. `snapshot` is the data
/// shown, without the dropped rows.
fn wait_for_next(
    stop: &AtomicBool,
    config: &Config,
    panel: &Planner,
    snapshot: &Snapshot,
    view: usize,
    started_at: Time,
) {
    let board = &snapshot.boards[view];
    let now = Utc::now();
    let interval = pace(board, now).max(config.minimum);
    let wake = panel.next_wake(config.setup(), snapshot, view, started_at, now);
    let wait = (wake - now).num_seconds().max(0) as u64;
    if interval <= 60 {
        pause(stop, wait);
        return;
    }
    let shown = content(board, now);
    let woke = pause_until_change(stop, wait, || {
        storage::snapshot(&config.data).is_ok_and(|snapshot| {
            let snapshot = panel.visible(&snapshot);
            let now = Utc::now();
            snapshot
                .boards
                .iter()
                .find(|candidate| candidate.id == board.id)
                .is_some_and(|board| {
                    pace(board, now).max(config.minimum) < interval || content(board, now) != shown
                })
        })
    });
    if woke {
        pause(stop, poll_seconds(Utc::now()));
    }
}

fn value(name: &str, fallback: &str) -> String {
    env::var(name).unwrap_or_else(|_| fallback.into())
}

fn gpio(name: &str, fallback: &str) -> Result<u32> {
    value(name, fallback)
        .parse()
        .with_context(|| format!("invalid {name}"))
}

/// Parses `EPD_REFRESH` and `EPD_INTERVAL_SECONDS` for `model` into
/// (partial refresh, seconds between refreshes). `auto` uses partial refresh
/// where the panel has it. With partial refresh the interval defaults to 60 s
/// and may be as short as 30 s; full refreshes alone default to and require at
/// least 180 s. Both are capped at an hour.
fn refresh_mode(refresh: &str, interval: &str, model: Model) -> Result<(bool, u64)> {
    let partial = match refresh.trim() {
        "" | "auto" => model.partial(),
        "full" => false,
        "partial" => {
            ensure!(
                model.partial(),
                "{} has no partial refresh; use EPD_REFRESH=auto or full",
                model.name()
            );
            true
        }
        _ => anyhow::bail!("EPD_REFRESH must be auto, partial or full"),
    };
    let floor = if partial {
        PARTIAL_MINIMUM
    } else {
        FULL_MINIMUM
    };
    let seconds = if interval.is_empty() {
        if partial { 60 } else { FULL_MINIMUM }
    } else {
        interval.parse().context("invalid EPD_INTERVAL_SECONDS")?
    };
    ensure!(
        (floor..=3600).contains(&seconds),
        "EPD_INTERVAL_SECONDS must be at least {floor} and at most 3600"
    );
    Ok((partial, seconds))
}

/// Pauses like [`pause`], checking `changed` every ten seconds; returns
/// early, with `true`, once it holds.
fn pause_until_change(stop: &AtomicBool, seconds: u64, changed: impl Fn() -> bool) -> bool {
    let mut left = seconds;
    while left > 0 && !stop.load(Ordering::Relaxed) && !PRESSED.load(Ordering::Relaxed) {
        let step = left.min(10);
        pause(stop, step);
        left -= step;
        if changed() {
            return true;
        }
    }
    false
}

/// Set by the button thread; ends any pause.
static PRESSED: AtomicBool = AtomicBool::new(false);

/// Watches the button on `EPD_BUTTON_GPIO` (if set): a press, connecting
/// the pin to ground, switches to the next stop.
fn listen_for_button() -> Result<()> {
    let pin = value("EPD_BUTTON_GPIO", "none");
    if pin == "none" || pin.is_empty() {
        return Ok(());
    }
    let pin: u32 = pin.parse().context("invalid EPD_BUTTON_GPIO")?;
    let chip = value("EPD_GPIO_PATH", "/dev/gpiochip0");
    let request = gpiocdev::Request::builder()
        .on_chip(&chip)
        .with_consumer("ding-station-display button")
        .with_line(pin)
        .as_input()
        .as_active_low()
        .with_bias(gpiocdev::line::Bias::PullUp)
        .with_edge_detection(gpiocdev::line::EdgeDetection::RisingEdge)
        .request()
        .with_context(|| format!("requesting button GPIO {pin}"))?;
    eprintln!("Button on GPIO {pin} switches stops");
    thread::spawn(move || {
        let mut last = None::<Instant>;
        while let Ok(_event) = request.read_edge_event() {
            // Contacts bounce: one press per 300 ms.
            if last.is_none_or(|at| at.elapsed() >= Duration::from_millis(300)) {
                last = Some(Instant::now());
                PRESSED.store(true, Ordering::Relaxed);
            }
        }
        eprintln!("Button GPIO {pin} stopped reporting");
    });
    Ok(())
}

fn pause(stop: &AtomicBool, seconds: u64) {
    for _ in 0..seconds * 10 {
        if stop.load(Ordering::Relaxed) || PRESSED.load(Ordering::Relaxed) {
            return;
        }
        thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refresh_modes_have_their_own_defaults_and_floors() {
        let mono = Model::MonoV2;
        assert_eq!(refresh_mode("full", "", mono).unwrap(), (false, 180));
        assert_eq!(refresh_mode("partial", "", mono).unwrap(), (true, 60));
        assert_eq!(refresh_mode("full", "600", mono).unwrap(), (false, 600));
        assert_eq!(refresh_mode("partial", "30", mono).unwrap(), (true, 30));
        for (mode, interval) in [
            ("full", "179"),
            ("partial", "29"),
            ("full", "3601"),
            ("full", "soon"),
            ("sometimes", ""),
        ] {
            assert!(
                refresh_mode(mode, interval, mono).is_err(),
                "{mode} {interval}"
            );
        }
    }

    #[test]
    fn auto_uses_partial_refresh_where_the_panel_has_it() {
        assert_eq!(
            refresh_mode("auto", "", Model::ColorV1).unwrap(),
            (false, 180)
        );
        assert_eq!(refresh_mode("", "", Model::MonoV1).unwrap(), (false, 180));
        assert_eq!(
            refresh_mode("auto", "", Model::ColorV2).unwrap(),
            (true, 60)
        );
        assert_eq!(refresh_mode("auto", "", Model::MonoV2).unwrap(), (true, 60));
        // Asking for partial refresh on a panel without it is a mistake.
        assert!(refresh_mode("partial", "", Model::ColorV1).is_err());
        assert!(refresh_mode("partial", "60", Model::MonoV1).is_err());
    }
}

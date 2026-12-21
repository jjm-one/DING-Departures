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
    config::Palette,
    config::clock_ready,
    health::{self, PanelAction, PanelCommand, PanelEvent, PanelStatus},
    model::{Snapshot, Time},
    panel::{Driver, LinuxIo, Model, Partial, PartialCycle, PartialMode, Pins, Refresh, Region},
    refresh::{
        CLEAN_INTERVAL, MAX_PARTIALS, MAX_WINDOWS, Planner, Setup, Step, content, simulate,
        timing::{FULL_MINIMUM, PARTIAL_MINIMUM, poll_seconds},
        windows,
    },
    render::{BLACK, Resolution, WHITE},
    storage,
};
use serde::{Deserialize, Serialize};
use std::{
    env, fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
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
    /// How partial refreshes send their data (`EPD_PARTIAL_MODE`).
    partial_mode: PartialMode,
    /// Whether partial windows share a set-up (`EPD_PARTIAL_CYCLE`).
    partial_cycle: PartialCycle,
    /// Partial refreshes before a full one (`EPD_MAX_PARTIALS`).
    max_partials: u8,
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
            partial_mode: {
                let mode = value("EPD_PARTIAL_MODE", "previous");
                PartialMode::parse(&mode).with_context(|| {
                    format!("EPD_PARTIAL_MODE must be previous, white or inverted, not {mode:?}")
                })?
            },
            max_partials: {
                let value = value("EPD_MAX_PARTIALS", &MAX_PARTIALS.to_string());
                value
                    .trim()
                    .parse::<u8>()
                    .ok()
                    .filter(|count| (1..=240).contains(count))
                    .with_context(|| format!("EPD_MAX_PARTIALS must be 1 to 240, not {value:?}"))?
            },
            partial_cycle: {
                let cycle = value("EPD_PARTIAL_CYCLE", "window");
                PartialCycle::parse(&cycle).with_context(|| {
                    format!("EPD_PARTIAL_CYCLE must be window or shared, not {cycle:?}")
                })?
            },
        })
    }

    /// Where the diagnostics page leaves requests.
    fn command(&self) -> PathBuf {
        PathBuf::from(value("EPD_COMMAND", health::PANEL_COMMAND))
    }

    /// Passes hardware-independent refresh settings to the planner.
    fn setup(&self) -> Setup {
        Setup {
            model: self.model,
            partial: self.partial,
            minimum: self.minimum,
            max_partials: self.max_partials,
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
    status.supports_partial = config.model.partial();
    status.wiring = Some(wiring());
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
    let command_path = config.command();
    // Requests from before this start are not for this run. The board owns
    // the request file; this service only reads it.
    let mut handled = storage::read_json::<PanelCommand>(&command_path)
        .ok()
        .map(|command| command.requested_at);
    watch_for_commands(command_path.clone());
    display.partial_mode = config.partial_mode;
    display.partial_cycle = config.partial_cycle;
    status.partial_mode = Some(config.partial_mode.name().into());
    status.partial_cycle = Some(config.partial_cycle.name().into());
    status.max_partials = Some(config.max_partials);
    let plans: Arc<Mutex<Option<Planned>>> = Arc::default();
    let mut last_partial: Option<LastPartial> = None;
    let mut panel = Planner::default();
    // A manual full refresh: thorough (`true`) or fast.
    let mut forced_clean: Option<bool> = None;
    let mut last_test: Option<Instant> = None;
    while !stop.load(Ordering::Relaxed) {
        if PRESSED.swap(false, Ordering::Relaxed) {
            eprintln!("Button pressed: next stop");
            panel.press();
        }
        if COMMAND.swap(false, Ordering::Relaxed)
            && let Some(command) = take_command(&command_path, &mut handled)
        {
            eprintln!(
                "Requested on the diagnostics page: {}",
                command.action.name()
            );
            let mut event = PanelEvent {
                at: Some(Utc::now()),
                kind: command.action.name().into(),
                manual: true,
                ..PanelEvent::default()
            };
            match command.action {
                PanelAction::Next => panel.press(),
                PanelAction::Full | PanelAction::Fast => {
                    panel.force_full();
                    forced_clean = Some(command.action == PanelAction::Full);
                    status.pending = Some(command.clone());
                    event.kind = format!("{}-requested", command.action.name());
                }
                PanelAction::Clear => {
                    let started = Instant::now();
                    match display.clear() {
                        Ok(()) => {
                            let white = vec![WHITE; config.model.resolution().pixels()];
                            panel.cleared(white, Utc::now());
                            forced_clean = None;
                            status.pending = None;
                            event.ms = Some(started.elapsed().as_millis() as u64);
                            event.busy_ms = Some(display.busy_ms());
                            status.full_refreshes += 1;
                            status.last_full_at = event.at;
                            status.partials_since_full = 0;
                        }
                        Err(error) => event.error = Some(format!("{error:#}")),
                    }
                }
                PanelAction::PartialTest
                | PanelAction::PartialCard
                | PanelAction::PartialReplay => {
                    let (default_mode, default_cycle) =
                        (display.partial_mode, display.partial_cycle);
                    if let Some(mode) = command.mode.as_deref().and_then(PartialMode::parse) {
                        display.partial_mode = mode;
                    }
                    if let Some(cycle) = command.cycle.as_deref().and_then(PartialCycle::parse) {
                        display.partial_cycle = cycle;
                    }
                    event.mode = Some(display.partial_mode.name().into());
                    event.cycle = Some(display.partial_cycle.name().into());
                    let test = if !config.model.partial() {
                        Err(anyhow::anyhow!(
                            "{} has no partial refresh",
                            config.model.name()
                        ))
                    } else if last_test.is_some_and(|at| at.elapsed() < TEST_REST) {
                        Err(anyhow::anyhow!(
                            "a partial test ran less than {} s ago",
                            TEST_REST.as_secs()
                        ))
                    } else {
                        last_test = Some(Instant::now());
                        match command.action {
                            PanelAction::PartialCard => {
                                partial_card(&mut display, &panel, config.model.resolution(), &stop)
                            }
                            PanelAction::PartialReplay => {
                                partial_replay(&mut display, last_partial.as_ref(), &stop)
                            }
                            _ => {
                                partial_test(&mut display, &panel, config.model.resolution(), &stop)
                            }
                        }
                    };
                    display.partial_mode = default_mode;
                    display.partial_cycle = default_cycle;
                    match test {
                        Ok(report) => {
                            event.ms = Some(report.ms);
                            event.busy_ms = Some(report.busy_ms);
                            event.windows = Some(report.windows);
                            event.pixels = Some(report.pixels);
                            event.windows_busy_ms = report.windows_busy;
                            status.partial_refreshes += 2;
                            status.partials_since_full += 2;
                            status.last_kind = Some(command.action.name().into());
                            status.last_busy_ms = Some(report.busy_ms);
                            status.last_partial_at = event.at;
                            eprintln!(
                                "{}: {} windows, {} ms, BUSY {} ms, mode {}",
                                command.action.name(),
                                report.windows,
                                report.ms,
                                report.busy_ms,
                                event.mode.as_deref().unwrap_or("?")
                            );
                        }
                        Err(error) => {
                            eprintln!("{}: {error:#}", command.action.name());
                            event.error = Some(format!("{error:#}"));
                        }
                    }
                }
            }
            status.push(event);
            storage::write_json(&config.status, &status)?;
        }
        // Countdowns for the diagnostics, worked out in the background.
        if let Some(planned) = lock(&plans).take() {
            [
                status.next_partial_at,
                status.next_fast_at,
                status.next_full_at,
            ] = planned.times;
            status.planned_until = Some(planned.until);
            storage::write_json(&config.status, &status)?;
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
        // Every minute: the board for the coming minute is drawn and planned
        // in the seconds before it, and shown from its first second.
        let at = if config.partial {
            ahead(Utc::now())
        } else {
            Utc::now()
        };
        let decision = panel.decide(&snapshot, at, palette, config.setup());
        if decision.step == Step::Wait {
            if decision.target.is_empty() {
                status.unchanged += 1;
            }
            let now = Utc::now();
            let seconds = if config.partial {
                // The next change within the minute, or the next minute.
                let minute = prepare_in(now, poll_seconds(now));
                panel
                    .within_minute(config.setup(), &decision.data, decision.view, now)
                    .map_or(minute, |at| {
                        minute.min((at - now).num_seconds().max(0) as u64)
                    })
            } else {
                poll_seconds(now)
            };
            status.next_refresh_at = Some(
                panel
                    .forced()
                    .then(|| panel.full_allowed_at())
                    .flatten()
                    .unwrap_or_else(|| Utc::now() + chrono::TimeDelta::seconds(seconds as i64)),
            );
            pause(&stop, seconds);
            continue;
        }
        let manual = decision.step == Step::Full && panel.forced();
        let clean = match forced_clean.filter(|_| manual) {
            Some(clean) => clean || !config.model.fast(),
            None => panel.clean(config.model, at),
        };
        wait_until(&stop, at);
        let started_at = Utc::now().max(at);
        let started = Instant::now();
        storage::write_json(
            &config.state,
            &LastRefresh {
                version: LAST_REFRESH_VERSION,
                at: started_at,
            },
        )?;
        let (windows, pixels) = match &decision.step {
            Step::Partial { regions, .. } => (
                Some(regions.len()),
                Some(regions.iter().map(|region| region.pixels()).sum()),
            ),
            _ => (None, None),
        };
        let kind = match (&decision.step, clean) {
            (Step::Partial { .. }, _) => "partial",
            (_, true) => "full",
            (_, false) => "fast",
        };
        let result = match &decision.step {
            Step::Partial { frame, regions } => {
                let before = panel.shown().unwrap_or_default();
                display.draw(frame, Refresh::Partial(Partial { regions, before }))
            }
            _ if clean => display.draw(&decision.target, Refresh::Full),
            _ => display.draw(&decision.target, Refresh::Fast),
        };
        let mut event = PanelEvent {
            at: Some(Utc::now()),
            kind: kind.into(),
            ms: Some(started.elapsed().as_millis() as u64),
            busy_ms: Some(display.busy_ms()),
            windows,
            pixels,
            mode: None,
            cycle: None,
            windows_busy_ms: Vec::new(),
            manual,
            station: decision
                .data
                .boards
                .get(decision.view)
                .map(|board| board.name.clone()),
            error: None,
        };
        if let Err(error) = result {
            event.error = Some(format!("{error:#}"));
            status.push(event);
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
        if let Step::Partial { frame, regions } = &decision.step {
            last_partial = panel.shown().map(|before| LastPartial {
                before: before.to_vec(),
                after: frame.clone(),
                regions: regions.clone(),
            });
        }
        event.mode = (!full).then(|| display.partial_mode.name().into());
        event.cycle = (!full).then(|| display.partial_cycle.name().into());
        event.windows_busy_ms = display.windows_busy_ms().to_vec();
        let view = decision.view;
        let shown = decision.data.clone();
        let described = panel.record(decision, started_at, clean);
        let board = &shown.boards[view];
        let now = Utc::now();
        if full {
            status.full_refreshes += 1;
            status.fast_refreshes += u64::from(!clean);
            status.last_full_at = Some(now);
            status.partials_since_full = 0;
            if manual {
                status.pending = None;
                forced_clean = None;
            }
        } else {
            status.partial_refreshes += 1;
            status.partials_since_full += 1;
            status.last_partial_at = Some(now);
        }
        status.last_kind = Some(kind.into());
        status.last_busy_ms = event.busy_ms;
        status.last_refresh_at = Some(now);
        status.last_refresh_ms = Some(started.elapsed().as_millis() as u64);
        status.last_station = Some(board.name.clone());
        status.last_error = None;
        status.heartbeat_at = Some(now);
        status.push(event);
        let wake = panel.next_wake(config.setup(), &shown, view, started_at, now);
        status.next_refresh_at = Some(wake);
        status.full_allowed_at = panel.full_allowed_at();
        status.clean_due_at = panel
            .last_clean()
            .map(|at| at + chrono::TimeDelta::from_std(CLEAN_INTERVAL).unwrap_or_default());
        plan_ahead(&plans, &panel, &snapshot, config.setup(), palette, wake);
        storage::write_json(&config.status, &status)?;
        heartbeat = Instant::now();
        eprintln!(
            "{described}: {} (BUSY {} ms)",
            board.name,
            display.busy_ms()
        );
        wait_for_next(&stop, &config, &panel, &shown, view, wake);
    }
    Ok(())
}

/// Seconds before a minute in which its board is drawn and planned, so the
/// refresh starts on the minute.
const PREPARE: i64 = 10;

/// The time to draw the board for: the coming minute in the last
/// [`PREPARE`] seconds before it, otherwise `now`.
fn ahead(now: Time) -> Time {
    let into_minute = now.timestamp().rem_euclid(60);
    if into_minute >= 60 - PREPARE {
        Time::from_timestamp(now.timestamp() - into_minute + 60, 0).unwrap_or(now)
    } else {
        now
    }
}

/// `seconds` until a refresh slot (one second into a minute), brought
/// forward so the board is prepared [`PREPARE`] seconds before the minute.
fn prepare_in(now: Time, seconds: u64) -> u64 {
    let slot = now.timestamp() + seconds as i64;
    let minute = slot - slot.rem_euclid(60);
    (minute - PREPARE - now.timestamp()).max(0) as u64
}

/// Sleeps until `at` (a prepared minute), at most [`PREPARE`] seconds.
fn wait_until(stop: &AtomicBool, at: Time) {
    let left = (at - Utc::now())
        .num_milliseconds()
        .clamp(0, PREPARE * 1000);
    let until = Instant::now() + Duration::from_millis(left as u64);
    while Instant::now() < until && !stop.load(Ordering::Relaxed) {
        thread::sleep(Duration::from_millis(20).min(until - Instant::now()));
    }
}

/// Least time between two partial tests.
const TEST_REST: Duration = Duration::from_secs(20);

/// What a partial test did.
struct TestReport {
    /// BUSY of each window, showing then restoring.
    windows_busy: Vec<u64>,
    windows: usize,
    pixels: usize,
    ms: u64,
    busy_ms: u64,
}

/// The last planned partial refresh: what the windows showed before and
/// after.
struct LastPartial {
    before: Vec<u8>,
    after: Vec<u8>,
    regions: Vec<Region>,
}

/// Draws `test` over `shown` in partial windows, holds it for `hold`
/// seconds and restores `shown`, both with partial refreshes.
fn show_and_restore(
    display: &mut Driver<LinuxIo>,
    shown: &[u8],
    test: &[u8],
    regions: &[Region],
    hold: u64,
    stop: &AtomicBool,
) -> Result<TestReport> {
    let started = Instant::now();
    display.draw(
        test,
        Refresh::Partial(Partial {
            regions,
            before: shown,
        }),
    )?;
    let mut busy = display.busy_ms();
    let mut windows_busy = display.windows_busy_ms().to_vec();
    pause(stop, hold);
    display.draw(
        shown,
        Refresh::Partial(Partial {
            regions,
            before: test,
        }),
    )?;
    busy += display.busy_ms();
    windows_busy.extend_from_slice(display.windows_busy_ms());
    Ok(TestReport {
        windows_busy,
        windows: regions.len(),
        pixels: regions.iter().map(|region| region.pixels()).sum(),
        ms: started.elapsed().as_millis() as u64,
        busy_ms: busy,
    })
}

/// Places to try a test window, clear of red: the list, then the header
/// and the foot.
fn test_places(resolution: Resolution, height: usize) -> [(usize, usize); 6] {
    [
        (resolution.width * 3 / 8, resolution.height / 2),
        (resolution.width / 8, resolution.height * 5 / 8),
        (resolution.width / 2, resolution.height * 3 / 4),
        (resolution.width / 8, resolution.height / 4),
        (resolution.width / 2, resolution.height / 8),
        (0, resolution.height.saturating_sub(height)),
    ]
}

/// Shows that partial refresh works both ways: inverts a black-and-white
/// window of what the panel shows (black turning white and white black),
/// holds it for three seconds, and restores it. The planner's picture of
/// the panel stays right.
fn partial_test(
    display: &mut Driver<LinuxIo>,
    panel: &Planner,
    resolution: Resolution,
    stop: &AtomicBool,
) -> Result<TestReport> {
    let shown = panel
        .shown()
        .context("nothing on the panel yet; wait for the first refresh")?
        .to_vec();
    let (window, height) = (resolution.width / 4 / 8 * 8, resolution.height / 8);
    for (left, top) in test_places(resolution, height) {
        let left = left / 8 * 8;
        let right = (left + window).min(resolution.width);
        let bottom = (top + height).min(resolution.height);
        let mut test = shown.clone();
        let mut clean = true;
        for y in top..bottom {
            for pixel in &mut test[y * resolution.width + left..y * resolution.width + right] {
                *pixel = match *pixel {
                    BLACK => WHITE,
                    WHITE => BLACK,
                    _ => {
                        clean = false;
                        *pixel
                    }
                };
            }
        }
        if !clean {
            continue;
        }
        let Some(regions) = windows(&shown, &test, resolution, MAX_WINDOWS) else {
            continue;
        };
        if regions.is_empty() {
            continue;
        }
        return show_and_restore(display, &shown, &test, &regions, 3, stop);
    }
    anyhow::bail!("no black-and-white window to test; try after the next refresh")
}

/// Shows that partial refresh draws and removes new content: a card with
/// a frame, stripes and the time over part of the board for five seconds.
fn partial_card(
    display: &mut Driver<LinuxIo>,
    panel: &Planner,
    resolution: Resolution,
    stop: &AtomicBool,
) -> Result<TestReport> {
    let shown = panel
        .shown()
        .context("nothing on the panel yet; wait for the first refresh")?
        .to_vec();
    let (width, height) = (resolution.width / 2 / 8 * 8, 96.min(resolution.height));
    let time = Utc::now()
        .with_timezone(&chrono_tz::Europe::Berlin)
        .format("%H:%M:%S")
        .to_string();
    let card = ding_departures::render::test_card(
        width,
        height,
        &[
            "Teilaktualisierung · partial refresh",
            &format!("Test {time}"),
        ],
    );
    for (left, top) in test_places(resolution, height) {
        let left = left.min(resolution.width - width) / 8 * 8;
        let top = top.min(resolution.height - height);
        let mut test = shown.clone();
        for y in 0..height {
            let row = (top + y) * resolution.width + left;
            test[row..row + width].copy_from_slice(&card[y * width..(y + 1) * width]);
        }
        let Some(regions) = windows(&shown, &test, resolution, MAX_WINDOWS) else {
            continue;
        };
        if regions.is_empty() {
            continue;
        }
        return show_and_restore(display, &shown, &test, &regions, 5, stop);
    }
    anyhow::bail!("no place clear of red for the test card; try after the next refresh")
}

/// Undoes the last planned partial refresh and makes it again: what
/// changed then should change back and forth now.
fn partial_replay(
    display: &mut Driver<LinuxIo>,
    last: Option<&LastPartial>,
    stop: &AtomicBool,
) -> Result<TestReport> {
    let last = last.context("no partial refresh since the service started")?;
    show_and_restore(display, &last.after, &last.before, &last.regions, 3, stop)
}

/// The countdowns' source: when each kind of refresh comes next.
struct Planned {
    times: [Option<Time>; 3],
    until: Time,
}

/// Works out in the background when the next partial, fast full and
/// thorough full refresh will be, from `wake` on for up to an hour.
fn plan_ahead(
    plans: &Arc<Mutex<Option<Planned>>>,
    panel: &Planner,
    snapshot: &Snapshot,
    setup: Setup,
    palette: Palette,
    wake: Time,
) {
    // One at a time: on a slow Pi a run may take longer than a minute.
    static PLANNING: AtomicBool = AtomicBool::new(false);
    if PLANNING.swap(true, Ordering::AcqRel) {
        return;
    }
    let (plans, panel, snapshot) = (plans.clone(), panel.clone(), snapshot.clone());
    thread::spawn(move || {
        let until = wake + chrono::TimeDelta::hours(1);
        let times = simulate::upcoming(&panel, &snapshot, setup, palette, wake, until);
        *lock(&plans) = Some(Planned { times, until });
        PLANNING.store(false, Ordering::Release);
    });
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

/// Devices and GPIO lines, for the diagnostics.
fn wiring() -> String {
    format!(
        "SPI {} · GPIO {} · RST {} · DC {} · BUSY {} · PWR {} · {} {}",
        value("EPD_SPI_PATH", "/dev/epd-spi"),
        value("EPD_GPIO_PATH", "/dev/gpiochip0"),
        value("EPD_RESET_GPIO", "17"),
        value("EPD_DC_GPIO", "25"),
        value("EPD_BUSY_GPIO", "24"),
        value("EPD_POWER_GPIO", "18"),
        "Button",
        value("EPD_BUTTON_GPIO", "none"),
    )
}

/// Set by the command watcher; ends any pause.
static COMMAND: AtomicBool = AtomicBool::new(false);

/// Checks every second whether the diagnostics page left a new request.
fn watch_for_commands(path: PathBuf) {
    thread::spawn(move || {
        let mut seen = fs::metadata(&path).and_then(|meta| meta.modified()).ok();
        loop {
            let modified = fs::metadata(&path).and_then(|meta| meta.modified()).ok();
            if modified.is_some() && modified != seen {
                seen = modified;
                COMMAND.store(true, Ordering::Relaxed);
            }
            thread::sleep(Duration::from_secs(1));
        }
    });
}

/// Reads a new request; one already handled, or older than ten minutes,
/// is dropped. The file stays: it belongs to the board.
fn take_command(path: &Path, handled: &mut Option<Time>) -> Option<PanelCommand> {
    let command = match storage::read_json::<PanelCommand>(path) {
        Ok(command) => command,
        Err(error) => {
            eprintln!("Ignoring the panel request: {error:#}");
            return None;
        }
    };
    if *handled == Some(command.requested_at)
        || Utc::now() - command.requested_at > chrono::TimeDelta::minutes(10)
    {
        return None;
    }
    *handled = Some(command.requested_at);
    Some(command)
}

/// Waits until the next refresh. Every minute from 15 minutes before
/// leaving; otherwise every 2:30 or 5 minutes, brought forward to the next
/// minute by new data, by a departure coming within 25 or 15 minutes, or by
/// red from new data that has waited long enough. `snapshot` is the data
/// shown, without the dropped rows; `wake` the planner's next wake.
fn wait_for_next(
    stop: &AtomicBool,
    config: &Config,
    panel: &Planner,
    snapshot: &Snapshot,
    view: usize,
    wake: Time,
) {
    let board = &snapshot.boards[view];
    let now = Utc::now();
    let interval = config.setup().interval(board, now);
    let wait = (wake - now).num_seconds().max(0) as u64;
    if config.partial {
        // A change within the minute goes at once; the minute's refresh is
        // prepared ahead.
        let seconds = match panel.within_minute(config.setup(), snapshot, view, now) {
            Some(at) if at <= wake => (at - now).num_seconds().max(0) as u64,
            _ => prepare_in(now, wait),
        };
        pause(stop, seconds);
        return;
    }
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
                    config.setup().interval(board, now) < interval || content(board, now) != shown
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
    while left > 0 && !stop.load(Ordering::Relaxed) && !woken() {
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

/// A button press or a request ends a pause.
fn woken() -> bool {
    PRESSED.load(Ordering::Relaxed) || COMMAND.load(Ordering::Relaxed)
}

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
        if stop.load(Ordering::Relaxed) || woken() {
            return;
        }
        thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minutes_are_prepared_ahead_and_drawn_on_the_minute() {
        let at = |text: &str| -> Time { text.parse().unwrap() };
        // In the last ten seconds: the coming minute.
        assert_eq!(
            ahead(at("2026-12-17T16:20:50Z")),
            at("2026-12-17T16:21:00Z")
        );
        assert_eq!(
            ahead(at("2026-12-17T16:20:59Z")),
            at("2026-12-17T16:21:00Z")
        );
        // Otherwise now (a late start, a request from the page).
        assert_eq!(
            ahead(at("2026-12-17T16:20:30Z")),
            at("2026-12-17T16:20:30Z")
        );
        // A slot at 16:21:01 is prepared from 16:20:50.
        let now = at("2026-12-17T16:20:05Z");
        assert_eq!(prepare_in(now, 56), 45);
        assert_eq!(prepare_in(at("2026-12-17T16:20:55Z"), 6), 0);
    }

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

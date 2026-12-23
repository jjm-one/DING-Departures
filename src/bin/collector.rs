// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! The collector: fetches departures from DING for every configured stop,
//! falls back to the offline timetable, and writes the dataset the web and
//! panel services draw.
//!
//! It polls each stop adaptively (more often shortly before you need to
//! leave), backs off when DING fails or throttles, and refreshes the offline
//! timetable daily. `--health` reports on the dataset it wrote.

use anyhow::{Context, Result};
use chrono::{TimeDelta, Utc};
use ding_departures::{
    config::{SETTINGS_PATH, Settings, Station, clock_ready},
    feed,
    health::{self, RequestLog},
    model::{
        Board, DATA_SCHEMA, DATA_VERSION, Departure, Pull, Snapshot, Source, Time, TimetableStatus,
    },
    storage,
    timetable::{self, Cache, Schedule},
};
use std::{
    env, fs,
    path::{Path, PathBuf},
    sync::mpsc::{self, TryRecvError},
    thread,
    time::{Duration, Instant},
};

fn path(variable: &str, fallback: &str) -> PathBuf {
    env::var_os(variable)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(fallback))
}

/// Chooses a polling interval from the next usable departure and walking time.
fn poll_seconds(rows: &[Departure], now: Time, walk: Option<u16>) -> u64 {
    let ride = rows
        .iter()
        .filter(|row| !row.cancelled)
        .map(|row| (row.effective() - now).num_seconds())
        .filter(|seconds| *seconds > 0);
    let minutes = i64::from(walk.unwrap_or(0)) * 60;
    let mut due = 300;
    for seconds in ride {
        let target = seconds - minutes;
        if (0..=300).contains(&target) {
            return 30;
        }
        if target > 300 {
            due = due.min((target - 300).max(30));
        }
        if seconds <= 2100 {
            due = due.min(90);
        } else {
            due = due.min((seconds - 2100).max(30));
        }
    }
    due as u64
}

/// Seconds of a minute at which DING is asked, so the panel, which draws
/// each minute from ten seconds before it, has answers at most some 20
/// seconds old (and, every 30 seconds, from :10 too).
const PHASE: i64 = 40;

/// `interval` moved to the last [`PHASE`] mark before it ends (marks every
/// 30 seconds below a minute, else every minute), or the next one where
/// that would halve it: so between half the interval and half a period
/// more.
fn aligned(now: Time, interval: u64) -> u64 {
    let period: i64 = if interval < 60 { 30 } else { 60 };
    let phase = PHASE.rem_euclid(period);
    let target = now.timestamp() + interval as i64;
    let mut mark = (target - phase).div_euclid(period) * period + phase;
    if mark - now.timestamp() < (interval as i64 + 1) / 2 {
        mark += period;
    }
    (mark - now.timestamp()) as u64
}

/// Builds a station board from the cached timetable or an unavailable status.
fn offline(
    station: &Station,
    walk: Option<u16>,
    schedule: Option<&Schedule>,
    now: Time,
    pull: Pull,
) -> Board {
    let (lines, departures) = schedule
        .map(|schedule| schedule.upcoming(station, now))
        .unwrap_or_default();
    Board {
        id: station.id.clone(),
        name: station
            .title(schedule.map(|schedule| schedule.name.as_str()))
            .to_owned(),
        walk_minutes: walk,
        walk_lead_minutes: station.walk_lead_minutes(),
        run_minutes: station.run_minutes(),
        too_late: station.too_late(),
        source: if schedule.is_some() {
            Source::Timetable
        } else {
            Source::Unavailable
        },
        stale_at: now + TimeDelta::minutes(2),
        timetable_through: schedule.map(|schedule| schedule.ends),
        lines,
        departures,
        notices: Vec::new(),
        pull,
        live_missing: Vec::new(),
    }
}

/// Updates the dataset timestamps and timetable status before the atomic write.
fn save(
    data_path: &Path,
    snapshot: &mut Snapshot,
    cache: &Cache,
    status: &TimetableStatus,
) -> Result<()> {
    snapshot.updated_at = Utc::now();
    snapshot.timetable = TimetableStatus {
        checked_at: cache.checked_at,
        cached_stops: cache.stations.len(),
        ..status.clone()
    };
    storage::write_json(data_path, snapshot)
}

/// SWU's live times for its own services, laid over DING's departures.
/// Optional: without SWU the boards show DING's times.
#[derive(Default)]
struct Swu {
    /// SWU stop numbers by DING stop ID, and when to read the list again.
    index: Option<(std::collections::BTreeMap<String, u32>, Instant)>,
    /// No SWU requests before this, after a failure.
    paused_until: Option<Instant>,
}

impl Swu {
    const INDEX_AGE: Duration = Duration::from_secs(24 * 3600);
    const INDEX_RETRY: Duration = Duration::from_secs(3600);
    const PAUSE: Duration = Duration::from_secs(300);

    /// SWU's departures for DING stop `id`; none without SWU. Each answer
    /// counts towards SWU's health in `sources`. The flag says the stop is
    /// in SWU's network but SWU's live times are missing now.
    fn passages(
        &mut self,
        client: &reqwest::blocking::Client,
        id: &str,
        sources: &mut ding_departures::monitor::Sources,
    ) -> (Vec<feed::swu::Passage>, bool) {
        if self
            .index
            .as_ref()
            .is_none_or(|(_, next)| Instant::now() >= *next)
        {
            // A failed read keeps an empty list for an hour: the DING number
            // is tried meanwhile.
            let index = match feed::swu_stops(client) {
                Ok(payload) => feed::swu::stop_index(&payload),
                Err(error) => {
                    eprintln!("SWU stop list: {error:#}");
                    Default::default()
                }
            };
            let next = Instant::now()
                + if index.is_empty() {
                    Self::INDEX_RETRY
                } else {
                    Self::INDEX_AGE
                };
            self.index = Some((index, next));
        }
        // Stops outside SWU's network rely on DING alone.
        let Some(number) = feed::swu::stop_number(id, self.index.as_ref().map(|(index, _)| index))
        else {
            return (Vec::new(), false);
        };
        let down = |sources: &ding_departures::monitor::Sources| {
            matches!(
                sources.swu.state,
                ding_departures::monitor::State::Down | ding_departures::monitor::State::NoLiveData
            )
        };
        if self
            .paused_until
            .is_some_and(|until| Instant::now() < until)
            || sources.swu_pause(Utc::now()).is_some()
        {
            return (Vec::new(), true);
        }
        match feed::swu_departures(client, number) {
            Ok(payload) => {
                let rows = payload["StopPassage"]["DepartureData"]
                    .as_array()
                    .map_or(0, Vec::len);
                sources.swu_answer(rows, Utc::now());
                (feed::swu::passages(&payload, id), down(sources))
            }
            Err(error) => {
                sources.swu.failure(Utc::now(), &format!("{error:#}"));
                eprintln!("{id}: {error:#}; SWU paused for {}s", Self::PAUSE.as_secs());
                self.paused_until = Some(Instant::now() + Self::PAUSE);
                (Vec::new(), true)
            }
        }
    }
}

fn main() -> Result<()> {
    if health::requested() {
        let snapshot = storage::snapshot(&path("BOARD_DATASET", storage::DATASET)).ok();
        health::exit_with(&health::collector(snapshot.as_ref(), Utc::now()));
    }
    if ding_departures::print_version()? {
        return Ok(());
    }
    let config = Settings::load(&path("BOARD_CONFIG", SETTINGS_PATH))?;
    if !clock_ready() {
        eprintln!("Waiting for the Pi host to synchronize its clock");
        while !clock_ready() {
            thread::sleep(Duration::from_secs(2));
        }
    }
    let data_path = path("BOARD_DATASET", storage::DATASET);
    let cache_path = path("BOARD_TIMETABLE", storage::TIMETABLE);
    if let Some(parent) = data_path.parent() {
        fs::create_dir_all(parent)?;
    }
    if let Some(parent) = cache_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut cache = Cache::load(&cache_path);
    let mut ids: Vec<_> = config
        .stations
        .iter()
        .map(|station| station.id.clone())
        .collect();
    ids.sort_unstable();
    let client = feed::client().context("building HTTPS client")?;
    let mut failover = feed::Failover::from_env();
    // Lines each stop advertises (not just those with a departure soon),
    // asked for once a day; an unusable answer is tried again in an hour.
    type Advertised = (Instant, Vec<(String, Vec<String>)>);
    let mut advertised: std::collections::HashMap<String, Advertised> =
        std::collections::HashMap::new();
    let previous = storage::snapshot(&data_path).ok();
    let start = Utc::now();
    let tick = Instant::now();
    let mut due: Vec<_> = (0..config.stations.len())
        .map(|index| tick + Duration::from_secs(index as u64 * 2))
        .collect();
    let boards = config
        .stations
        .iter()
        .map(|station| {
            let succeeded_at = previous
                .as_ref()
                .and_then(|data| data.boards.iter().find(|board| board.id == station.id))
                .and_then(|board| board.pull.succeeded_at);
            offline(
                station,
                station.effective_walk_minutes(),
                cache.stations.get(&station.id),
                start,
                Pull {
                    succeeded_at,
                    ..Pull::default()
                },
            )
        })
        .collect();
    let mut snapshot = Snapshot {
        schema: DATA_SCHEMA.into(),
        version: DATA_VERSION,
        language: config.display.language,
        palette: config.display.palette,
        rotation_seconds: config.display.rotation_seconds,
        panel: config.display.panel,
        default_board: config
            .stations
            .iter()
            .position(|station| station.default)
            .unwrap_or(0),
        started_at: start,
        updated_at: start,
        timetable: TimetableStatus::default(),
        boards,
        requests: Default::default(),
        sources: Default::default(),
    };
    let mut next_cache = tick;
    let mut next_offline = tick;
    let mut network_available = tick;
    let mut status = TimetableStatus::default();
    let mut requests = RequestLog::default();
    let mut job = None::<mpsc::Receiver<Result<Cache>>>;
    let mut swu = Swu::default();
    let mut sources = ding_departures::monitor::Sources::default();
    save(&data_path, &mut snapshot, &cache, &status)?;
    loop {
        let mut changed = false;
        if let Some(receiver) = &job {
            let finished = match receiver.try_recv() {
                Ok(result) => Some(result),
                Err(TryRecvError::Disconnected) => {
                    Some(Err(anyhow::anyhow!("timetable worker stopped")))
                }
                Err(TryRecvError::Empty) => None,
            };
            if let Some(result) = finished {
                job = None;
                changed = true;
                status.fetching = false;
                match result {
                    Ok(incoming) => {
                        cache = incoming;
                        let through = cache.stations.values().map(|s| s.ends).max();
                        eprintln!(
                            "Offline timetable checked: {} stops, valid through {}",
                            cache.stations.len(),
                            through.map_or_else(|| "—".into(), |date| date.to_string())
                        );
                        status.error = None;
                        status.consecutive_failures = 0;
                        // Re-evaluated right below against the new check time.
                        next_cache = Instant::now();
                        next_offline = Instant::now();
                    }
                    Err(error) => {
                        status.consecutive_failures = status.consecutive_failures.saturating_add(1);
                        let delay = timetable::retry_delay(status.consecutive_failures);
                        eprintln!(
                            "GTFS refresh failed ({} in a row), retry in {} min: {error:#}",
                            status.consecutive_failures,
                            delay.as_secs() / 60
                        );
                        status.error = Some(format!("GTFS refresh failed: {error:#}"));
                        status.next_check_at = Some(Utc::now() + TimeDelta::from_std(delay)?);
                        next_cache = Instant::now() + delay;
                    }
                }
            }
        }
        let tick = Instant::now();
        if job.is_none() && tick >= next_cache {
            let wait = cache.due_in(&ids, Utc::now());
            if !wait.is_zero() {
                // Wake at least hourly to re-check against the wall clock.
                next_cache = tick + wait.min(timetable::RECHECK_LIMIT);
                let interval = TimeDelta::from_std(timetable::REFRESH_INTERVAL)?;
                let next_check_at = cache.checked_at.map(|checked| checked + interval);
                changed |= status.next_check_at != next_check_at;
                status.next_check_at = next_check_at;
            } else {
                let (sender, receiver) = mpsc::sync_channel(1);
                let (client, path, cached, ids) = (
                    client.clone(),
                    cache_path.clone(),
                    cache.clone(),
                    ids.clone(),
                );
                thread::spawn(move || {
                    let _ = sender.send(timetable::refresh(&client, &path, &cached, &ids));
                });
                job = Some(receiver);
                status.fetching = true;
                status.next_check_at = None;
                changed = true;
            }
        }
        let renew_offline = tick >= next_offline;
        if renew_offline {
            next_offline = tick + Duration::from_secs(30);
        }
        for (index, station) in config.stations.iter().enumerate() {
            let schedule = cache.stations.get(&station.id);
            let walk = station.effective_walk_minutes();
            let tick = Instant::now();
            let board = &mut snapshot.boards[index];
            if tick < due[index].max(network_available) {
                let now = Utc::now();
                if (renew_offline && board.source != Source::Ding)
                    || (board.source == Source::Ding && now >= board.stale_at)
                {
                    *board = offline(station, walk, schedule, now, board.pull.clone());
                    changed = true;
                }
                continue;
            }
            let mut pull = board.pull.clone();
            pull.attempts += 1;
            pull.attempted_at = Some(Utc::now());
            // Departures DING sent on in the last minutes stay until SWU's
            // times are laid over them (see `swu::sharpen`). If DING does not
            // answer usefully, the EFA server of Baden-Württemberg does.
            let result =
                failover.fetch(&client, station, config.display.language, Utc::now, |now| {
                    now - feed::swu::GRACE
                });
            let now = Utc::now();
            pull.elapsed_ms = Some(tick.elapsed().as_millis() as u64);
            requests.record(now, result.is_ok());
            match &result {
                Ok(feed::Fetched { fallback: true, .. }) => sources
                    .ding
                    .failure(now, "not answering; EFA-BW used instead"),
                Ok(_) => sources.ding.success(now),
                Err(failure) => sources.ding.failure(now, &failure.message),
            }
            let interval;
            match result {
                Ok(feed::Fetched { mut live, fallback }) => {
                    pull.answer.fallback = fallback;
                    if !fallback {
                        let stale = advertised
                            .get(&station.id)
                            .is_none_or(|(at, _)| Instant::now() >= *at);
                        if stale {
                            let found = feed::serving_lines(
                                &client,
                                feed::DING_BASE,
                                &station.id,
                                config.display.language,
                            )
                            .map(|payload| feed::parse_serving_lines(&payload))
                            .unwrap_or_default();
                            let found: Vec<_> = found.into_iter().collect();
                            let wait = if found.is_empty() { 3600 } else { 86_400 };
                            advertised.insert(
                                station.id.clone(),
                                (Instant::now() + Duration::from_secs(wait), found),
                            );
                        }
                    }
                    if let Some((_, found)) = advertised.get(&station.id) {
                        let known = found
                            .iter()
                            .filter(|(line, directions)| {
                                directions
                                    .iter()
                                    .any(|direction| station.matches(line, direction))
                            })
                            .map(|(line, _)| line.clone());
                        live.lines = ding_departures::model::sorted_lines(
                            live.lines
                                .iter()
                                .cloned()
                                .chain(known)
                                .collect::<std::collections::BTreeSet<_>>(),
                        );
                    }
                    let (passages, swu_missing) = if live.departures.is_empty() {
                        (Vec::new(), false)
                    } else {
                        swu.passages(&client, &station.id, &mut sources)
                    };
                    let merged = feed::swu::sharpen(&mut live.departures, &passages, now);
                    let quality = live.quality;
                    pull.answer.rejected = quality.rejected as u32;
                    pull.answer.duplicates = quality.duplicates as u32;
                    pull.answer.ignored_predictions = quality.ignored_predictions as u32;
                    pull.answer.swu_merged = merged as u32;
                    pull.answer.serving_lines = advertised
                        .get(&station.id)
                        .filter(|(_, found)| !found.is_empty())
                        .map(|(_, found)| found.len() as u32);
                    let scheduled;
                    let rows = if live.departures.is_empty() && schedule.is_some() {
                        scheduled = schedule
                            .map(|schedule| schedule.upcoming(station, now).1)
                            .unwrap_or_default();
                        &scheduled
                    } else {
                        &live.departures
                    };
                    interval = aligned(Utc::now(), poll_seconds(rows, now, walk));
                    pull.succeeded_at = Some(now);
                    pull.successes += 1;
                    pull.consecutive_failures = 0;
                    pull.error = None;
                    *board = Board {
                        id: station.id.clone(),
                        name: station.title(live.name.as_deref()).to_owned(),
                        walk_minutes: walk,
                        walk_lead_minutes: station.walk_lead_minutes(),
                        run_minutes: station.run_minutes(),
                        too_late: station.too_late(),
                        source: Source::Ding,
                        stale_at: now + TimeDelta::seconds((interval + 60) as i64),
                        timetable_through: schedule.map(|schedule| schedule.ends),
                        lines: live.lines,
                        departures: live.departures,
                        notices: live.notices,
                        pull,
                        live_missing: if swu_missing {
                            vec!["SWU".into()]
                        } else {
                            Vec::new()
                        },
                    };
                    network_available = Instant::now() + Duration::from_secs(1);
                }
                Err(failure) => {
                    pull.answer = Default::default();
                    pull.consecutive_failures = pull.consecutive_failures.saturating_add(1);
                    let backoff = (60u64 << (pull.consecutive_failures - 1).min(4)).min(900);
                    interval = backoff.max(
                        failure
                            .retry_after
                            .unwrap_or_default()
                            .as_secs()
                            .min(7 * 86400),
                    );
                    network_available = Instant::now()
                        + Duration::from_secs(if failure.throttle { interval } else { 1 });
                    eprintln!("{}: {}; retry in {interval}s", station.id, failure.message);
                    pull.error = Some(failure.message);
                    *board = offline(station, walk, schedule, now, pull);
                }
            }
            due[index] = Instant::now() + Duration::from_secs(interval);
            board.pull.next_at = Some(now + TimeDelta::seconds(interval as i64));
            changed = true;
        }
        if changed {
            snapshot.requests = requests.stats(Utc::now());
            snapshot.sources = sources.clone();
            save(&data_path, &mut snapshot, &cache, &status)?;
        }
        let mut wake = due
            .iter()
            .copied()
            .min()
            .unwrap_or(tick)
            .max(network_available);
        if snapshot
            .boards
            .iter()
            .any(|board| board.source != Source::Ding)
        {
            wake = wake.min(next_offline);
        }
        let wall_now = Utc::now();
        for board in snapshot
            .boards
            .iter()
            .filter(|board| board.source == Source::Ding)
        {
            let until_stale = (board.stale_at - wall_now).to_std().unwrap_or_default();
            wake = wake.min(Instant::now() + until_stale);
        }
        wake = wake.min(if job.is_some() {
            Instant::now() + Duration::from_secs(1)
        } else {
            next_cache
        });
        thread::sleep(
            wake.saturating_duration_since(Instant::now())
                .max(Duration::from_millis(100)),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_due_keeps_dings_requests_five_minutes_apart() {
        let now: Time = "2026-12-20T02:00:05Z".parse().unwrap();
        // Night: no departures, or only ones hours away.
        assert_eq!(poll_seconds(&[], now, Some(5)), 300);
        let later = |minutes: i64| departure(now, minutes * 60, false);
        assert_eq!(poll_seconds(&[later(180)], now, Some(5)), 300);
        // The panel's minute refreshes do not change that: aligned, the
        // requests stay at least four minutes apart.
        let interval = aligned(now, poll_seconds(&[later(180)], now, Some(5)));
        assert!((241..=300).contains(&interval), "{interval}");
        // Leaving soon: every half minute.
        assert_eq!(poll_seconds(&[later(8)], now, Some(5)), 30);
    }

    #[test]
    fn requests_land_shortly_before_the_panel_draws() {
        let at = |text: &str| -> Time { text.parse().unwrap() };
        let into = |now: Time, seconds: u64| (now.timestamp() + seconds as i64).rem_euclid(60);
        for now in [
            "2026-12-17T16:20:05Z",
            "2026-12-17T16:20:39Z",
            "2026-12-17T16:20:41Z",
        ] {
            let now = at(now);
            // A minute: about a minute later, at :40.
            let minute = aligned(now, 60);
            assert!((30..=90).contains(&minute), "{minute}");
            assert_eq!(into(now, minute), 40);
            // Every 30 seconds: at :10 or :40.
            let half = aligned(now, 30);
            assert!((15..=45).contains(&half), "{half}");
            assert_eq!(into(now, half) % 30, 10);
            // Five minutes: at :40, within the last minute.
            let five = aligned(now, 300);
            // Throttled while nothing is due: still about five minutes.
            assert!((241..=300).contains(&five), "{five}");
            assert_eq!(into(now, five), 40);
        }
    }
    #[test]
    fn adaptive_polling_uses_leave_by_when_enabled() {
        let now = Utc::now();
        let row = |minutes| Departure {
            line: "2".into(),
            destination: "Ulm".into(),
            platform: "A".into(),
            vehicle: None,
            planned_at: now + TimeDelta::minutes(minutes),
            predicted_at: None,
            cancelled: false,
            fleet: None,
            drive: None,
        };
        assert_eq!(poll_seconds(&[row(8)], now, Some(4)), 30);
        assert_eq!(poll_seconds(&[row(8)], now, None), 90);
        assert_eq!(poll_seconds(&[row(50)], now, None), 300);
    }

    fn departure(now: Time, seconds: i64, cancelled: bool) -> Departure {
        Departure {
            line: "2".into(),
            destination: "Ulm".into(),
            platform: "A".into(),
            vehicle: None,
            planned_at: now + TimeDelta::seconds(seconds),
            predicted_at: None,
            cancelled,
            fleet: None,
            drive: None,
        }
    }

    #[test]
    fn polling_slows_down_when_nothing_is_due() {
        let now = Utc::now();
        // Nothing upcoming, or only cancelled and past trips: five minutes.
        assert_eq!(poll_seconds(&[], now, Some(5)), 300);
        let ignored = [departure(now, -60, false), departure(now, 120, true)];
        assert_eq!(poll_seconds(&ignored, now, Some(5)), 300);
        // A departure just beyond 35 minutes: poll again when it enters the window.
        assert_eq!(
            poll_seconds(&[departure(now, 36 * 60, false)], now, None),
            60
        );
        // Leaving time 7 minutes ahead: wake when it is 5 minutes ahead.
        assert_eq!(
            poll_seconds(&[departure(now, 12 * 60, false)], now, Some(5)),
            90
        );
        assert_eq!(
            poll_seconds(&[departure(now, 9 * 60, false)], now, Some(5)),
            30
        );
        // The soonest departure decides.
        let rows = [
            departure(now, 50 * 60, false),
            departure(now, 20 * 60, false),
        ];
        assert_eq!(poll_seconds(&rows, now, None), 90);
        // Without a walk, a departure within five minutes is urgent itself.
        assert_eq!(
            poll_seconds(&[departure(now, 4 * 60, false)], now, None),
            30
        );
    }

    #[test]
    fn offline_board_names_the_source_and_goes_stale_quickly() {
        let config =
            ding_departures::config::Settings::parse(br#"{"schema":"ding-departures.stations","version":2,"stations":[{"id":"de:08421:1350"}]}"#)
                .unwrap();
        let station = &config.stations[0];
        let now = Utc::now();
        let board = offline(station, Some(4), None, now, Pull::default());
        assert_eq!(board.source, Source::Unavailable);
        assert_eq!(board.name, "de:08421:1350");
        assert_eq!(board.walk_minutes, Some(4));
        assert_eq!(board.stale_at, now + TimeDelta::minutes(2));
        assert!(board.departures.is_empty() && board.timetable_through.is_none());
    }
}

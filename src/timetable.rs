// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! The offline timetable: NVBW's GTFS feed for DING, reduced to the stops
//! asked for. Reading the feed needs the `gtfs` feature; a stop's
//! [`Schedule`] works everywhere, the browser app included.

use crate::{
    config::Station,
    model::{Departure, Time, Vehicle, sorted_lines},
};
use chrono::{Datelike, NaiveDate, TimeDelta, TimeZone, Utc};
use chrono_tz::Europe::Berlin;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
#[cfg(feature = "gtfs")]
use {
    crate::storage,
    anyhow::{Context, Result, ensure},
    serde::de::DeserializeOwned,
    std::{
        collections::{HashMap, HashSet},
        io::{Read, Seek},
        path::Path,
        time::Duration,
    },
    zip::ZipArchive,
};
#[cfg(feature = "collector")]
use {
    reqwest::{StatusCode, blocking::Client, header},
    std::{
        fs::{self, File},
        io::Write,
    },
};

#[cfg(feature = "gtfs")]
/// NVBW's GTFS timetable for DING.
pub const GTFS_URL: &str = "https://www.nvbw.de/fileadmin/user_upload/service/open_data/fahrplandaten_mit_liniennetz/ding.zip";
#[cfg(feature = "gtfs")]
/// Largest archive accepted.
pub const ARCHIVE_LIMIT: u64 = 192 * 1024 * 1024;
#[cfg(feature = "gtfs")]
const TABLE_LIMIT: u64 = 160 * 1024 * 1024;
#[cfg(feature = "gtfs")]
const CACHE_SCHEMA: &str = "ding-station-display.timetable";
#[cfg(feature = "gtfs")]
/// How often NVBW is asked for a new timetable. Unchanged files cost only a 304.
pub const REFRESH_INTERVAL: Duration = Duration::from_secs(24 * 3600);
#[cfg(feature = "collector")]
/// Upper bound for one check, so a stalled check cannot delay the next one.
/// Generous because the archive is large and a Pi may be on weak Wi-Fi.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30 * 60);
#[cfg(feature = "collector")]
/// Longest wait between checks, so that clock jumps (NTP sync on a Pi without
/// RTC) and host suspends are noticed within this time.
pub const RECHECK_LIMIT: Duration = Duration::from_secs(3600);
#[cfg(feature = "gtfs")]
const CACHE_VERSION: u16 = 1;

#[cfg(feature = "gtfs")]
#[derive(Clone, Debug, Deserialize, Serialize)]
/// The offline timetable for the configured stops, cached between runs.
pub struct Cache {
    schema: String,
    version: u16,
    /// Last check for a new timetable.
    pub checked_at: Option<Time>,
    requested: Vec<String>,
    etag: Option<String>,
    modified: Option<String>,
    /// Schedules by stop ID.
    pub stations: BTreeMap<String, Schedule>,
}

#[cfg(feature = "gtfs")]
impl Default for Cache {
    fn default() -> Self {
        Self {
            schema: CACHE_SCHEMA.to_owned(),
            version: CACHE_VERSION,
            checked_at: None,
            requested: Vec::new(),
            etag: None,
            modified: None,
            stations: BTreeMap::new(),
        }
    }
}

#[cfg(feature = "gtfs")]
impl Cache {
    /// Reads the cache, or an empty one if it is missing or unusable.
    pub fn load(path: &Path) -> Self {
        storage::read_json::<Self>(path)
            .ok()
            .filter(|cache| cache.schema == CACHE_SCHEMA && cache.version == CACHE_VERSION)
            .unwrap_or_default()
    }

    /// Time until the next check is due; zero when it is due now. A check
    /// timestamp in the future (the clock was ahead) counts as stale.
    pub fn due_in(&self, ids: &[String], now: Time) -> Duration {
        let Some(checked) = self.checked_at.filter(|_| self.requested == ids) else {
            return Duration::ZERO;
        };
        let age = (now - checked).num_seconds();
        let interval = REFRESH_INTERVAL.as_secs() as i64;
        if (0..interval).contains(&age) {
            Duration::from_secs((interval - age) as u64)
        } else {
            Duration::ZERO
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
/// The timetable of one stop.
pub struct Schedule {
    /// Stop name.
    pub name: String,
    /// Last service day covered.
    pub ends: NaiveDate,
    calls: Vec<Call>,
    calendar: BTreeMap<String, Calendar>,
    exceptions: BTreeMap<NaiveDate, BTreeMap<String, bool>>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Call {
    service: String,
    seconds: u32,
    line: String,
    destination: String,
    platform: String,
    vehicle: Option<Vehicle>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Calendar {
    start: NaiveDate,
    end: NaiveDate,
    days: [bool; 7],
}

#[cfg(feature = "gtfs")]
#[derive(Deserialize)]
struct StopRow {
    stop_id: String,
    stop_name: String,
    #[serde(default)]
    parent_station: String,
    #[serde(default)]
    platform_code: String,
}
#[cfg(feature = "gtfs")]
#[derive(Deserialize)]
struct RouteRow {
    route_id: String,
    #[serde(default)]
    route_short_name: String,
    #[serde(default)]
    route_long_name: String,
    route_type: u16,
}
#[cfg(feature = "gtfs")]
#[derive(Deserialize)]
struct TripRow {
    trip_id: String,
    route_id: String,
    service_id: String,
    #[serde(default)]
    trip_headsign: String,
}
#[cfg(feature = "gtfs")]
#[derive(Deserialize)]
struct TimeRow {
    trip_id: String,
    stop_id: String,
    departure_time: String,
    #[serde(default)]
    pickup_type: String,
    #[serde(default)]
    stop_headsign: String,
}
#[cfg(feature = "gtfs")]
#[derive(Deserialize)]
struct CalendarRow {
    service_id: String,
    start_date: String,
    end_date: String,
    monday: u8,
    tuesday: u8,
    wednesday: u8,
    thursday: u8,
    friday: u8,
    saturday: u8,
    sunday: u8,
}
#[cfg(feature = "gtfs")]
#[derive(Deserialize)]
struct ExceptionRow {
    service_id: String,
    date: String,
    exception_type: u8,
}

#[cfg(feature = "gtfs")]
fn read_table<T: DeserializeOwned>(
    archive: &mut ZipArchive<impl Read + Seek>,
    name: &str,
    required: bool,
    mut visitor: impl FnMut(T) -> Result<()>,
) -> Result<()> {
    match archive.by_name(name) {
        Ok(file) => {
            ensure!(
                file.size() <= TABLE_LIMIT,
                "GTFS table exceeds limit: {name}"
            );
            let mut reader = csv::Reader::from_reader(file.take(TABLE_LIMIT + 1));
            for row in reader.deserialize() {
                visitor(row.with_context(|| format!("invalid {name} row"))?)?;
            }
        }
        Err(zip::result::ZipError::FileNotFound) if !required => {}
        Err(error) => return Err(error).with_context(|| format!("opening GTFS {name}")),
    }
    Ok(())
}

#[cfg(feature = "gtfs")]
fn date(value: &str) -> Result<NaiveDate> {
    Ok(NaiveDate::parse_from_str(value, "%Y%m%d")?)
}

#[cfg(feature = "gtfs")]
fn parse_seconds(value: &str) -> Option<u32> {
    let mut parts = value.split(':').map(str::parse::<u32>);
    let (h, m, s) = (
        parts.next()?.ok()?,
        parts.next()?.ok()?,
        parts.next()?.ok()?,
    );
    (h < 96 && m < 60 && s < 60 && parts.next().is_none()).then(|| h * 3600 + m * 60 + s)
}

#[cfg(feature = "gtfs")]
/// Reads the timetables of the stops `ids` from a GTFS archive.
pub fn load_archive(input: impl Read + Seek, ids: &[String]) -> Result<BTreeMap<String, Schedule>> {
    let mut archive = ZipArchive::new(input)?;
    let wanted: HashSet<_> = ids.iter().map(String::as_str).collect();
    let mut platforms = HashMap::new();
    let mut names = BTreeMap::new();
    read_table(&mut archive, "stops.txt", true, |row: StopRow| {
        let prefix = row
            .stop_id
            .splitn(4, ':')
            .take(3)
            .collect::<Vec<_>>()
            .join(":");
        let choices = [
            row.stop_id.as_str(),
            row.parent_station.as_str(),
            prefix.as_str(),
        ];
        if let Some(id) = choices.into_iter().find(|id| wanted.contains(id)) {
            let label = if row.platform_code.is_empty() {
                "–".to_owned()
            } else {
                row.platform_code
            };
            if id == row.stop_id {
                names.insert(id.to_owned(), row.stop_name);
            } else {
                names.entry(id.to_owned()).or_insert_with(|| {
                    row.stop_name
                        .split(" Bstg")
                        .next()
                        .unwrap_or(&row.stop_name)
                        .to_owned()
                });
            }
            platforms.insert(row.stop_id.clone(), (id.to_owned(), label));
        }
        Ok(())
    })?;
    let mut routes = HashMap::new();
    read_table(&mut archive, "routes.txt", true, |row: RouteRow| {
        let vehicle = match row.route_type {
            0 | 900..=999 => Some(Vehicle::Tram),
            3 | 700..=799 => Some(Vehicle::Bus),
            2 | 100..=199 => Some(Vehicle::Train),
            _ => None,
        };
        let name = if row.route_short_name.is_empty() {
            row.route_long_name
        } else {
            row.route_short_name
        };
        routes.insert(row.route_id, (name, vehicle));
        Ok(())
    })?;
    let mut trips = HashMap::new();
    read_table(&mut archive, "trips.txt", true, |row: TripRow| {
        trips.insert(row.trip_id.clone(), row);
        Ok(())
    })?;
    let mut calls: BTreeMap<String, Vec<Call>> = BTreeMap::new();
    read_table(&mut archive, "stop_times.txt", true, |row: TimeRow| {
        let Some((id, platform)) = platforms.get(&row.stop_id) else {
            return Ok(());
        };
        let Some(seconds) = parse_seconds(&row.departure_time) else {
            return Ok(());
        };
        if row.pickup_type == "1" {
            return Ok(());
        }
        let Some(trip) = trips.get(&row.trip_id) else {
            return Ok(());
        };
        let Some((line, vehicle)) = routes.get(&trip.route_id) else {
            return Ok(());
        };
        let destination = if row.stop_headsign.is_empty() {
            trip.trip_headsign.clone()
        } else {
            row.stop_headsign
        };
        calls.entry(id.clone()).or_default().push(Call {
            service: trip.service_id.clone(),
            seconds,
            line: line.clone(),
            destination,
            platform: platform.clone(),
            vehicle: *vehicle,
        });
        Ok(())
    })?;
    let services: HashSet<_> = calls
        .values()
        .flatten()
        .map(|call| call.service.as_str())
        .collect();
    let mut all_calendar = BTreeMap::new();
    let mut all_exceptions: BTreeMap<NaiveDate, BTreeMap<String, bool>> = BTreeMap::new();
    read_table(&mut archive, "calendar.txt", false, |row: CalendarRow| {
        if services.contains(row.service_id.as_str()) {
            let days = [
                row.monday,
                row.tuesday,
                row.wednesday,
                row.thursday,
                row.friday,
                row.saturday,
                row.sunday,
            ]
            .map(|day| day == 1);
            all_calendar.insert(
                row.service_id,
                Calendar {
                    start: date(&row.start_date)?,
                    end: date(&row.end_date)?,
                    days,
                },
            );
        }
        Ok(())
    })?;
    read_table(
        &mut archive,
        "calendar_dates.txt",
        false,
        |row: ExceptionRow| {
            if services.contains(row.service_id.as_str()) {
                all_exceptions
                    .entry(date(&row.date)?)
                    .or_default()
                    .insert(row.service_id, row.exception_type == 1);
            }
            Ok(())
        },
    )?;
    let mut result = BTreeMap::new();
    for (id, calls) in calls {
        let used: HashSet<_> = calls.iter().map(|call| call.service.as_str()).collect();
        let calendar: BTreeMap<_, _> = all_calendar
            .iter()
            .filter(|(key, _)| used.contains(key.as_str()))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        let exceptions: BTreeMap<_, _> = all_exceptions
            .iter()
            .filter_map(|(date, rules)| {
                let rules: BTreeMap<_, _> = rules
                    .iter()
                    .filter(|(key, _)| used.contains(key.as_str()))
                    .map(|(key, value)| (key.clone(), *value))
                    .collect();
                (!rules.is_empty()).then_some((*date, rules))
            })
            .collect();
        if let Some(ends) = calendar
            .values()
            .map(|entry| entry.end)
            .chain(exceptions.keys().copied())
            .max()
        {
            let name = names.remove(&id).unwrap_or_else(|| id.clone());
            result.insert(
                id,
                Schedule {
                    name,
                    ends,
                    calls,
                    calendar,
                    exceptions,
                },
            );
        }
    }
    Ok(result)
}

#[cfg(feature = "collector")]
/// Wait after the n-th consecutive failed check: 5, 10, 20, 40 minutes, then hourly.
/// Short at first because the first check often runs before the Pi's network is up.
pub fn retry_delay(failures: u32) -> Duration {
    Duration::from_secs((300u64 << failures.saturating_sub(1).min(4)).min(3600))
}

#[cfg(feature = "collector")]
/// Checks for a new timetable and returns the updated cache.
pub fn refresh(client: &Client, path: &Path, cached: &Cache, ids: &[String]) -> Result<Cache> {
    let mut request = client.get(GTFS_URL).timeout(DOWNLOAD_TIMEOUT);
    if cached.requested == ids {
        if let Some(tag) = &cached.etag {
            request = request.header(header::IF_NONE_MATCH, tag);
        }
        if let Some(modified) = &cached.modified {
            request = request.header(header::IF_MODIFIED_SINCE, modified);
        }
    }
    let response = request.send().context("downloading timetable")?;
    let mut cache = cached.clone();
    if response.status() != StatusCode::NOT_MODIFIED {
        let response = response.error_for_status()?;
        cache.etag = response
            .headers()
            .get(header::ETAG)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        cache.modified = response
            .headers()
            .get(header::LAST_MODIFIED)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let download = path.with_extension("download");
        let imported = (|| {
            let mut archive = File::create(&download)?;
            let length = std::io::copy(&mut response.take(ARCHIVE_LIMIT + 1), &mut archive)?;
            ensure!(
                length <= ARCHIVE_LIMIT,
                "timetable archive larger than configured limit"
            );
            archive.flush()?;
            load_archive(File::open(&download)?, ids)
        })();
        let _ = fs::remove_file(download);
        let stations = imported?;
        ensure!(
            !stations.is_empty(),
            "none of the configured stops exist in the GTFS archive"
        );
        cache.stations.retain(|id, _| ids.contains(id));
        cache.stations.extend(stations);
        cache.requested = ids.to_vec();
    } else {
        ensure!(
            cache.requested == ids,
            "unexpected unmodified timetable response"
        );
    }
    cache.checked_at = Some(Utc::now());
    storage::write_json(path, &cache)?;
    Ok(cache)
}

impl Schedule {
    /// The schedule for the days `from` to `to` only: services running on
    /// none of them are left out, so it stays small enough to send to and
    /// keep in a browser.
    pub fn window(&self, from: NaiveDate, to: NaiveDate) -> Self {
        let runs = |service: &str, day: NaiveDate| {
            self.exceptions
                .get(&day)
                .and_then(|rules| rules.get(service))
                .copied()
                .unwrap_or_else(|| {
                    self.calendar.get(service).is_some_and(|rule| {
                        rule.start <= day
                            && day <= rule.end
                            && rule.days[day.weekday().num_days_from_monday() as usize]
                    })
                })
        };
        let services: BTreeSet<&str> = self
            .calls
            .iter()
            .map(|call| call.service.as_str())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter(|service| {
                from.iter_days()
                    .take_while(|day| *day <= to)
                    .any(|day| runs(service, day))
            })
            .collect();
        Self {
            name: self.name.clone(),
            ends: self.ends.min(to),
            calls: self
                .calls
                .iter()
                .filter(|call| services.contains(call.service.as_str()))
                .cloned()
                .collect(),
            calendar: self
                .calendar
                .iter()
                .filter(|(service, _)| services.contains(service.as_str()))
                .map(|(service, rule)| (service.clone(), rule.clone()))
                .collect(),
            exceptions: self
                .exceptions
                .range(from..=to)
                .filter_map(|(day, rules)| {
                    let rules: BTreeMap<String, bool> = rules
                        .iter()
                        .filter(|(service, _)| services.contains(service.as_str()))
                        .map(|(service, runs)| (service.clone(), *runs))
                        .collect();
                    (!rules.is_empty()).then_some((*day, rules))
                })
                .collect(),
        }
    }

    /// Whether the schedule still covers the local day of `now`.
    pub fn covers(&self, now: Time) -> bool {
        self.ends >= now.with_timezone(&Berlin).date_naive()
    }

    /// Departures in the schedule.
    pub fn calls(&self) -> usize {
        self.calls.len()
    }

    /// Lines and upcoming departures at `station` from `now`.
    pub fn upcoming(&self, station: &Station, now: Time) -> (Vec<String>, Vec<Departure>) {
        let matching: Vec<_> = self
            .calls
            .iter()
            .filter(|call| station.matches(&call.line, &call.destination))
            .collect();
        let lines = sorted_lines(matching.iter().map(|call| call.line.clone()));
        let mut rows = Vec::new();
        let today = now.with_timezone(&Berlin).date_naive();
        let extra = matching
            .iter()
            .map(|call| call.seconds / 86400)
            .max()
            .unwrap_or(0);
        for offset in -i64::from(extra)..=2 {
            let day = today + TimeDelta::days(offset);
            if day > self.ends {
                continue;
            }
            // GTFS times start at local noon minus 12 hours, including on DST boundaries.
            let noon = Berlin
                .from_local_datetime(&day.and_hms_opt(12, 0, 0).unwrap())
                .single()
                .unwrap();
            let start = noon.with_timezone(&Utc) - TimeDelta::hours(12);
            let weekday = day.weekday().num_days_from_monday() as usize;
            let exceptions = self.exceptions.get(&day);
            for call in &matching {
                let active = exceptions
                    .and_then(|rules| rules.get(&call.service))
                    .copied()
                    .unwrap_or_else(|| {
                        self.calendar.get(&call.service).is_some_and(|rule| {
                            rule.start <= day && day <= rule.end && rule.days[weekday]
                        })
                    });
                let planned_at = start + TimeDelta::seconds(i64::from(call.seconds));
                if !active || planned_at <= now {
                    continue;
                }
                rows.push(Departure {
                    line: call.line.clone(),
                    destination: call.destination.clone(),
                    platform: call.platform.clone(),
                    vehicle: call.vehicle,
                    planned_at,
                    predicted_at: None,
                    cancelled: false,
                    fleet: None,
                    drive: None,
                });
            }
        }
        rows.sort_by(Departure::chronological);
        rows.truncate(60);
        (lines, rows)
    }
}

#[cfg(all(test, feature = "collector"))]
mod tests {
    use super::*;
    #[test]
    fn after_midnight_service_and_exception() {
        let service = NaiveDate::from_ymd_opt(2026, 12, 11).unwrap();
        let mut schedule = Schedule {
            name: "Ulm".into(),
            ends: service,
            calls: vec![Call {
                service: "night".into(),
                seconds: parse_seconds("25:40:00").unwrap(),
                line: "N2".into(),
                destination: "Ulm".into(),
                platform: "C".into(),
                vehicle: Some(Vehicle::Bus),
            }],
            calendar: BTreeMap::from([(
                "night".into(),
                Calendar {
                    start: service,
                    end: service,
                    days: [false, false, false, false, true, false, false],
                },
            )]),
            exceptions: BTreeMap::new(),
        };
        let config =
            crate::config::Settings::parse(br#"{"schema":"ding-departures.stations","version":2,"stations":[{"id":"de:08421:1019"}]}"#).unwrap();
        let now = "2026-12-11T23:10:00Z".parse().unwrap();
        assert_eq!(
            crate::model::clock(schedule.upcoming(&config.stations[0], now).1[0].planned_at),
            "01:40"
        );
        schedule
            .exceptions
            .insert(service, BTreeMap::from([("night".into(), false)]));
        assert!(schedule.upcoming(&config.stations[0], now).1.is_empty());
    }

    #[test]
    fn regional_archive_import_filters_by_parent_and_pickup_type() {
        use std::{io::Cursor, io::Write};
        use zip::{ZipWriter, write::SimpleFileOptions};

        let mut archive = ZipWriter::new(Cursor::new(Vec::new()));
        for (name, data) in [
            (
                "stops.txt",
                "stop_id,stop_name,parent_station,platform_code\nde:08421:1350_Parent,Ulm Ehinger Tor,,\nde:08421:1350:1:A,Ulm Ehinger Tor Bstg A,de:08421:1350_Parent,A\nde:08421:1019:1:A,Ulm Stadtwerke,de:08421:1019_Parent,B\n",
            ),
            (
                "routes.txt",
                "route_id,route_short_name,route_long_name,route_type\nr,2,Kuhberg,0\n",
            ),
            (
                "trips.txt",
                "trip_id,route_id,service_id,trip_headsign\nt,r,s,Kuhberg\n",
            ),
            (
                "stop_times.txt",
                "trip_id,stop_id,departure_time,pickup_type,stop_headsign\nt,de:08421:1350:1:A,25:40:00,0,Kuhberg\nt,de:08421:1350:1:A,26:30:00,1,Kuhberg\nt,de:08421:1019:1:A,25:55:00,0,Kuhberg\n",
            ),
            (
                "calendar_dates.txt",
                "service_id,date,exception_type\ns,20261211,1\n",
            ),
        ] {
            archive
                .start_file(name, SimpleFileOptions::default())
                .unwrap();
            archive.write_all(data.as_bytes()).unwrap();
        }
        let imported = load_archive(archive.finish().unwrap(), &["de:08421:1350".into()]).unwrap();
        assert_eq!(imported.len(), 1);
        let schedule = &imported["de:08421:1350"];
        assert_eq!(schedule.name, "Ulm Ehinger Tor");
        let station = Station {
            id: "de:08421:1350".into(),
            name: None,
            lines: BTreeMap::new(),
            leave_in: None,
            default: false,
            walk_lead: crate::config::DEFAULT_WALK_LEAD_MINUTES,
            run: crate::config::DEFAULT_RUN_MINUTES,
        };
        let now = "2026-12-11T23:10:00Z".parse().unwrap();
        let (lines, departures) = schedule.upcoming(&station, now);
        assert_eq!(lines, ["2"]);
        assert_eq!(departures.len(), 1);
        assert_eq!(departures[0].platform, "A");
        assert_eq!(departures[0].vehicle, Some(Vehicle::Tram));
        assert_eq!(crate::model::clock(departures[0].planned_at), "01:40");
    }

    #[test]
    fn rejects_invalid_gtfs_durations() {
        for value in ["", "12:70:00", "-1:23:00", "96:00:00", "11:4:2:0", "xyz"] {
            assert!(parse_seconds(value).is_none(), "{value}");
        }
        assert_eq!(parse_seconds("25:40:00"), Some(92_400));
    }

    #[test]
    fn daily_check_requires_the_same_station_set_and_a_sane_clock() {
        let now: Time = "2026-12-12T00:00:00Z".parse().unwrap();
        let ids = ["de:08421:1350".to_owned()];
        let cache = Cache {
            checked_at: Some(now - TimeDelta::hours(23)),
            requested: ids.to_vec(),
            ..Cache::default()
        };
        assert_eq!(cache.due_in(&ids, now), Duration::from_secs(3600));
        assert_eq!(cache.due_in(&["de:08421:1019".into()], now), Duration::ZERO);
        assert_eq!(
            cache.due_in(&ids, now + TimeDelta::hours(1)),
            Duration::ZERO
        );
        assert_eq!(
            cache.due_in(&ids, now + TimeDelta::days(30)),
            Duration::ZERO
        );
        // Checked "in the future" because the clock was ahead: refresh now.
        assert_eq!(
            cache.due_in(&ids, now - TimeDelta::hours(25)),
            Duration::ZERO
        );
        assert_eq!(Cache::default().due_in(&ids, now), Duration::ZERO);
    }

    #[test]
    fn failed_checks_retry_quickly_then_hourly() {
        let minutes: Vec<_> = (1..=7).map(|n| retry_delay(n).as_secs() / 60).collect();
        assert_eq!(minutes, [5, 10, 20, 40, 60, 60, 60]);
        assert_eq!(retry_delay(u32::MAX).as_secs(), 3600);
    }

    fn gtfs(files: &[(&str, &str)]) -> std::io::Cursor<Vec<u8>> {
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (name, content) in files {
            writer.start_file(*name, options).unwrap();
            writer.write_all(content.as_bytes()).unwrap();
        }
        let mut cursor = writer.finish().unwrap();
        cursor.set_position(0);
        cursor
    }

    /// A small DING-like feed: two stops, platforms matched by parent station
    /// and by ID prefix, and the edge cases the importer must handle.
    fn sample_feed() -> std::io::Cursor<Vec<u8>> {
        gtfs(&[
            (
                "stops.txt",
                "stop_id,stop_name,parent_station,platform_code\n\
                 de:08421:1350,Ulm Ehinger Tor,,\n\
                 de:08421:1350:1:A,Ulm Ehinger Tor Bstg A,de:08421:1350,A\n\
                 de:08421:1350:2:B,Ulm Ehinger Tor Bstg B,,B\n\
                 de:08421:1019:1:3,Ulm Uni Süd Bstg 3,,\n\
                 de:08421:9999:1:1,Elsewhere,,1\n",
            ),
            (
                "routes.txt",
                "route_id,route_short_name,route_long_name,route_type\n\
                 r2,2,,0\n\
                 r5,,Linie 5,3\n\
                 r9,9,,4\n",
            ),
            (
                "trips.txt",
                "route_id,service_id,trip_id,trip_headsign\n\
                 r2,wd,t1,Kuhberg\n\
                 r5,wd,t2,Wiblingen\n\
                 r2,wd,t3,Kuhberg\n\
                 r9,wd,t4,Ferry\n\
                 r2,wd,t5,Eselsberg\n",
            ),
            (
                "stop_times.txt",
                "trip_id,stop_id,departure_time,pickup_type,stop_headsign\n\
                 t1,de:08421:1350:1:A,08:00:00,,\n\
                 t2,de:08421:1350:2:B,25:10:00,,Wiblingen Tannenplatz\n\
                 t3,de:08421:1350:1:A,09:00:00,1,\n\
                 t4,de:08421:9999:1:1,10:00:00,,\n\
                 t1,de:08421:1350:1:A,soon,,\n\
                 t5,de:08421:1019:1:3,12:00:00,,\n",
            ),
            (
                "calendar.txt",
                "service_id,monday,tuesday,wednesday,thursday,friday,saturday,sunday,start_date,end_date\n\
                 wd,1,1,1,1,1,0,0,20261201,20261231\n",
            ),
            (
                "calendar_dates.txt",
                "service_id,date,exception_type\n\
                 wd,20261224,2\n\
                 wd,20270105,1\n",
            ),
        ])
    }

    #[test]
    fn a_window_keeps_only_services_running_in_it() {
        let ids = ["de:08421:1350".to_owned()];
        let tor = load_archive(sample_feed(), &ids)
            .unwrap()
            .remove(&ids[0])
            .unwrap();
        let day = |d| NaiveDate::from_ymd_opt(2026, 12, d).unwrap();
        // Weekdays in December: the service runs, without the exception in
        // January, which lies outside.
        let week = tor.window(day(14), day(20));
        assert_eq!((week.calls(), week.ends), (2, day(20)));
        assert!(week.exceptions.is_empty());
        assert!(week.calendar.contains_key("wd"));
        // Christmas Eve and the weekend after: not running at all.
        let holiday = tor.window(day(24), day(24));
        assert_eq!(holiday.calls(), 0);
        assert!(holiday.calendar.is_empty());
        // The same departures as the whole schedule within the window.
        let config = crate::config::Settings::parse(
            br#"{"schema":"ding-departures.stations","version":2,"stations":[{"id":"de:08421:1350"}]}"#,
        )
        .unwrap();
        let now = "2026-12-15T06:00:00Z".parse().unwrap();
        let rows = |schedule: &Schedule| {
            schedule
                .upcoming(&config.stations[0], now)
                .1
                .iter()
                .map(|row| row.planned_at)
                .collect::<Vec<_>>()
        };
        assert_eq!(rows(&tor)[..4], rows(&week)[..4]);
        assert!(week.covers(now) && !week.covers("2026-12-21T06:00:00Z".parse().unwrap()));
    }

    #[test]
    fn gtfs_import_maps_platforms_routes_and_calendars() {
        let ids = ["de:08421:1019".to_owned(), "de:08421:1350".to_owned()];
        let stations = load_archive(sample_feed(), &ids).unwrap();
        assert_eq!(stations.len(), 2);

        let tor = &stations["de:08421:1350"];
        assert_eq!(tor.name, "Ulm Ehinger Tor");
        // The last service date includes the added exception in January.
        assert_eq!(tor.ends, NaiveDate::from_ymd_opt(2027, 1, 5).unwrap());
        // Pickup type 1 and the unparsable time are dropped.
        assert_eq!(tor.calls.len(), 2);
        let tram = tor.calls.iter().find(|call| call.line == "2").unwrap();
        assert_eq!(
            (tram.platform.as_str(), tram.vehicle),
            ("A", Some(Vehicle::Tram))
        );
        assert_eq!(tram.destination, "Kuhberg");
        let bus = tor
            .calls
            .iter()
            .find(|call| call.line == "Linie 5")
            .unwrap();
        assert_eq!(
            (bus.platform.as_str(), bus.vehicle),
            ("B", Some(Vehicle::Bus))
        );
        assert_eq!(bus.destination, "Wiblingen Tannenplatz");
        assert_eq!(bus.seconds, 25 * 3600 + 10 * 60);

        // Without a row of its own, the stop takes a platform name minus "Bstg".
        let uni = &stations["de:08421:1019"];
        assert_eq!(uni.name, "Ulm Uni Süd");
        assert_eq!(uni.calls[0].platform, "–");
    }

    #[test]
    fn gtfs_import_requires_core_tables_and_skips_unrequested_stops() {
        let only_unknown = load_archive(sample_feed(), &["de:00000:0".to_owned()]).unwrap();
        assert!(only_unknown.is_empty());
        let missing = gtfs(&[("stops.txt", "stop_id,stop_name\n")]);
        assert!(load_archive(missing, &["de:08421:1350".to_owned()]).is_err());
    }

    #[test]
    fn imported_schedule_follows_weekdays_and_exceptions() {
        let ids = ["de:08421:1350".to_owned()];
        let stations = load_archive(sample_feed(), &ids).unwrap();
        let schedule = &stations["de:08421:1350"];
        let config =
            crate::config::Settings::parse(br#"{"schema":"ding-departures.stations","version":2,"stations":[{"id":"de:08421:1350"}]}"#).unwrap();
        let station = &config.stations[0];
        let at = |text: &str| text.parse::<Time>().unwrap();

        // Monday 06:00 local: the 08:00 tram, then the 01:10 bus after midnight.
        let (lines, rows) = schedule.upcoming(station, at("2026-12-14T05:00:00Z"));
        assert_eq!(lines, ["2", "Linie 5"]);
        assert_eq!(rows[0].planned_at, at("2026-12-14T07:00:00Z"));
        assert_eq!(rows[1].planned_at, at("2026-12-15T00:10:00Z"));
        assert_eq!(rows[1].line, "Linie 5");

        // Christmas Eve is removed by an exception: next is the 25th at 08:00.
        let (_, rows) = schedule.upcoming(station, at("2026-12-24T05:00:00Z"));
        assert_eq!(rows[0].planned_at, at("2026-12-25T07:00:00Z"));

        // Saturday: no weekend service; the lookahead (today + 2 days) reaches
        // Monday's first tram.
        let (_, rows) = schedule.upcoming(station, at("2026-12-19T05:00:00Z"));
        assert_eq!(rows[0].planned_at, at("2026-12-21T07:00:00Z"));
    }

    #[test]
    fn cache_with_another_schema_or_version_starts_empty() {
        let directory = std::env::temp_dir().join(format!("ding-cache-{}", std::process::id()));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("timetable.json");
        let mut cache = Cache {
            checked_at: Some(Utc::now()),
            requested: vec!["de:08421:1350".into()],
            ..Cache::default()
        };
        storage::write_json(&path, &cache).unwrap();
        assert_eq!(Cache::load(&path).requested, cache.requested);
        cache.version += 1;
        storage::write_json(&path, &cache).unwrap();
        assert!(Cache::load(&path).requested.is_empty());
        assert!(
            Cache::load(&directory.join("missing.json"))
                .checked_at
                .is_none()
        );
        fs::remove_dir_all(directory).unwrap();
    }
}

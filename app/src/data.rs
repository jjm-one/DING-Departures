// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! Departures per stop: turning DING's answers into boards, and when to ask
//! again.

use crate::settings::SavedStop;
use chrono::TimeDelta;
use ding_departures::{
    config::{Language, Palette, Station},
    feed,
    model::{Board, DATA_SCHEMA, DATA_VERSION, Pull, Snapshot, Source, Time},
    timetable::Schedule,
};
use serde_json::Value;
use std::{borrow::Cow, rc::Rc};

/// A stop's timetable for offline boards, as the relay sends it.
#[derive(Clone, Debug)]
pub struct Offline {
    /// The schedule, for some two weeks from yesterday.
    pub schedule: Rc<Schedule>,
    /// When the relay read it from the timetable.
    pub generated_at: Option<Time>,
}

impl Offline {
    /// Reads the relay's answer (`/api/v1/timetable`).
    pub fn parse(json: &Value) -> anyhow::Result<Self> {
        Ok(Self {
            schedule: Rc::new(serde_json::from_value(json["schedule"].clone())?),
            generated_at: json["generated_at"].as_str().and_then(|at| at.parse().ok()),
        })
    }
}

/// Data older than this shows as stale on the board.
pub const STALE_AFTER: TimeDelta = TimeDelta::minutes(3);

/// What the app knows about one stop.
#[derive(Clone, Debug, Default)]
pub struct StopState {
    /// The last good board.
    pub board: Option<Board>,
    /// Unfiltered services and directions advertised by the last valid answer.
    pub services: Option<std::collections::BTreeMap<String, Vec<String>>>,
    /// A small last answer for applying filters without another request.
    pub last_payload: Option<Value>,
    /// Requests and their outcome.
    pub pull: Pull,
    /// Whether a request is running.
    pub loading: bool,
    /// Size of the last answer, in bytes.
    pub bytes: usize,
    /// The relay served an older answer because DING could not be asked.
    pub relayed_stale: bool,
    /// Not before this time, as the relay asked.
    pub retry_at: Option<Time>,
    /// SWU's live times for this stop, from the last answer.
    pub swu: Vec<ding_departures::feed::swu::Passage>,
    /// SWU does not serve this stop: not asked again.
    pub no_swu: bool,
    /// Why the last SWU request failed.
    pub swu_error: Option<String>,
    /// Departures that took SWU's time on the last board.
    pub swu_matched: usize,
    /// The relay knows this stop in SWU's network: it answered other than
    /// "not SWU's".
    pub swu_covered: bool,
    /// The stop's timetable, for boards while DING and the relay fail.
    pub offline: Option<Offline>,
    /// When the timetable was last asked for (page clock, ms).
    pub offline_asked_ms: Option<f64>,
    /// Whether a timetable request runs.
    pub offline_loading: bool,
    /// Why the last timetable request failed.
    pub offline_error: Option<String>,
}

impl StopState {
    /// Lays SWU's live times over the board's DING departures, then drops
    /// those gone by `now`. Every board from `board` goes through here.
    /// `swu_down`: the relay reports SWU down or without live data.
    pub fn sharpen(&mut self, board: &mut Board, now: Time, swu_down: bool) {
        self.swu_matched =
            ding_departures::feed::swu::sharpen(&mut board.departures, &self.swu, now);
        board.live_missing = if self.swu_missing(swu_down) {
            vec!["SWU".into()]
        } else {
            Vec::new()
        };
    }

    /// A stop in SWU's network without SWU's live times now. Stops outside
    /// it never miss them.
    pub fn swu_missing(&self, swu_down: bool) -> bool {
        self.swu_covered && !self.no_swu && (swu_down || self.swu_error.is_some())
    }
}

/// How often a stop's timetable is asked for again: it covers two weeks.
pub const OFFLINE_REFRESH_MS: f64 = 12.0 * 3600.0 * 1000.0;
/// After a failed timetable request.
pub const OFFLINE_RETRY_MS: f64 = 10.0 * 60.0 * 1000.0;

impl StopState {
    /// Whether to ask for the stop's timetable now (`now_ms`: page clock).
    pub fn offline_due(&self, now_ms: f64) -> bool {
        if self.offline_loading {
            return false;
        }
        let wait = if self.offline.is_some() && self.offline_error.is_none() {
            OFFLINE_REFRESH_MS
        } else {
            OFFLINE_RETRY_MS
        };
        self.offline_asked_ms
            .is_none_or(|asked| now_ms - asked >= wait)
    }

    /// The board to show at `now`: the live one while it is current; one
    /// from the stop's timetable (marked offline) when there is no live
    /// board or the last request failed; otherwise the last live one, which
    /// reads "as scheduled" until the next answer (a tab coming back from
    /// the background, say).
    pub fn shown(
        &self,
        stop: &SavedStop,
        walk_lead_minutes: u16,
        run_minutes: u16,
        now: Time,
    ) -> Option<Cow<'_, Board>> {
        if let Some(board) = self.board.as_ref().filter(|board| now < board.stale_at) {
            return Some(Cow::Borrowed(board));
        }
        let failing = self.board.is_none() || self.pull.consecutive_failures > 0;
        if let Some(offline) = self
            .offline
            .as_ref()
            .filter(|offline| failing && offline.schedule.covers(now))
        {
            let station = station(stop, walk_lead_minutes, run_minutes);
            let (lines, departures) = offline.schedule.upcoming(&station, now);
            let live = self.board.as_ref();
            return Some(Cow::Owned(Board {
                id: stop.id.clone(),
                name: stop.title(),
                walk_minutes: stop.effective_walk_minutes(),
                walk_lead_minutes,
                run_minutes,
                too_late: stop.too_late,
                source: Source::Timetable,
                stale_at: now + TimeDelta::days(1),
                timetable_through: Some(offline.schedule.ends),
                lines,
                departures,
                notices: live.map(|board| board.notices.clone()).unwrap_or_default(),
                pull: live.map_or_else(|| self.pull.clone(), |board| board.pull.clone()),
                live_missing: Vec::new(),
            }));
        }
        self.board.as_ref().map(Cow::Borrowed)
    }
}

/// The station settings DING's answers and the timetable are read with.
pub fn station(stop: &SavedStop, walk_lead_minutes: u16, run_minutes: u16) -> Station {
    Station {
        id: stop.id.clone(),
        name: Some(stop.title()),
        lines: stop
            .lines
            .iter()
            .map(|(line, directions)| {
                (
                    ding_departures::config::service_key(line),
                    directions
                        .iter()
                        .map(|direction| ding_departures::config::service_key(direction))
                        .collect(),
                )
            })
            .collect(),
        leave_in: stop
            .walk_minutes
            .map(|minutes| ding_departures::config::LeaveIn {
                minutes,
                walk_lead_minutes: Some(walk_lead_minutes),
                enabled: stop.show_leave_in.unwrap_or(true),
                too_late: stop.too_late,
            }),
        default: false,
        walk_lead: walk_lead_minutes,
        run: run_minutes,
    }
}

/// Builds the board for `stop` from DING's departure monitor answer,
/// fetched by the relay at `fetched_at`. It keeps departures DING sent on
/// in the last minutes, for `StopState::sharpen` to revive with SWU's times
/// or drop.
pub fn board(
    stop: &SavedStop,
    walk_lead_minutes: u16,
    run_minutes: u16,
    payload: &Value,
    fetched_at: Time,
    now: Time,
) -> anyhow::Result<Board> {
    let station = station(stop, walk_lead_minutes, run_minutes);
    let live = feed::parse_from(payload, &station, now, now - feed::swu::GRACE)?;
    Ok(Board {
        id: stop.id.clone(),
        name: stop.title(),
        walk_minutes: stop.effective_walk_minutes(),
        walk_lead_minutes,
        run_minutes,
        too_late: stop.too_late,
        source: Source::Ding,
        stale_at: fetched_at + STALE_AFTER,
        timetable_through: None,
        lines: live.lines,
        departures: live.departures,
        notices: live.notices,
        pull: Pull {
            answer: ding_departures::model::Answer {
                rejected: live.quality.rejected as u32,
                duplicates: live.quality.duplicates as u32,
                ignored_predictions: live.quality.ignored_predictions as u32,
                ..Default::default()
            },
            ..Pull::default()
        },
        live_missing: Vec::new(),
    })
}

/// A dataset with one board, as the renderer expects it.
pub fn snapshot(board: &Board, language: Language, now: Time) -> Snapshot {
    Snapshot {
        schema: DATA_SCHEMA.into(),
        version: DATA_VERSION,
        language,
        palette: Palette::Tricolor,
        rotation_seconds: 20,
        panel: Default::default(),
        default_board: 0,
        started_at: now,
        updated_at: board.pull.succeeded_at.unwrap_or(now),
        timetable: Default::default(),
        boards: vec![board.clone()],
        requests: Default::default(),
        sources: Default::default(),
    }
}

/// Seconds until the next departure to leave for, or to catch without a
/// walk.
fn lead(board: &Board, now: Time) -> Option<i64> {
    let walk = TimeDelta::minutes(i64::from(board.walk_minutes.unwrap_or(0)));
    board
        .departures
        .iter()
        .filter(|row| !row.cancelled && row.effective() > now)
        .map(|row| (row.effective() - walk - now).num_seconds())
        .find(|seconds| *seconds > -60)
}

impl StopState {
    /// How often to ask while the stop is on screen, by the time until
    /// leaving: within 20 minutes every minute on the board (two on the
    /// overview), then 2, 5 and 15 minutes as departures move further away
    /// or there are none. A wait never runs past the moment the next
    /// departure comes within 20 minutes. Failures double the wait, up to
    /// 15 minutes. The relay's own wait (`retry_at`) comes on top.
    pub fn interval(&self, now: Time, on_board: bool) -> TimeDelta {
        let lead = self.board.as_ref().and_then(|board| lead(board, now));
        let tier: i64 = match lead {
            None => 15 * 60,
            Some(seconds) if seconds < 20 * 60 => {
                if on_board {
                    60
                } else {
                    2 * 60
                }
            }
            Some(seconds) if seconds < 45 * 60 => 2 * 60,
            Some(seconds) if seconds < 90 * 60 => 5 * 60,
            Some(_) => 15 * 60,
        };
        let base = match lead {
            Some(seconds) if seconds >= 20 * 60 => tier.min((seconds - 20 * 60).max(60)),
            _ => tier,
        };
        let failures = self.pull.consecutive_failures.min(4);
        TimeDelta::seconds((base << failures).min(15 * 60))
    }

    /// Whether to ask now.
    pub fn due(&self, now: Time, on_board: bool) -> bool {
        if self.loading || self.retry_at.is_some_and(|at| at > now) {
            return false;
        }
        self.pull
            .attempted_at
            .is_none_or(|last| now - last >= self.interval(now, on_board))
    }

    /// Notes the start of a request.
    pub fn started(&mut self, now: Time) {
        self.loading = true;
        self.pull.attempted_at = Some(now);
        self.pull.attempts += 1;
    }

    /// Notes a good answer; `refresh_at` is when the relay's copy goes stale.
    pub fn succeeded(
        &mut self,
        mut board: Board,
        fetched_at: Time,
        elapsed_ms: u64,
        bytes: usize,
        stale: bool,
        refresh_at: Option<Time>,
    ) {
        self.loading = false;
        self.retry_at = refresh_at;
        self.bytes = bytes;
        self.relayed_stale = stale;
        self.pull.succeeded_at = Some(fetched_at);
        self.pull.elapsed_ms = Some(elapsed_ms);
        self.pull.successes += 1;
        self.pull.consecutive_failures = 0;
        self.pull.error = None;
        self.pull.answer = board.pull.answer;
        board.pull = self.pull.clone();
        self.board = Some(board);
        // Stale once the next answer is overdue by STALE_AFTER, so quiet
        // stops polled every 15 minutes do not read stale in between.
        let next = refresh_at
            .unwrap_or(fetched_at)
            .max(fetched_at + self.interval(fetched_at, false));
        if let Some(board) = &mut self.board {
            board.stale_at = board.stale_at.max(next + STALE_AFTER);
        }
    }

    /// Notes a failure; `retry` is the relay's wish when to ask again.
    pub fn failed(&mut self, error: String, elapsed_ms: u64, retry: Option<Time>) {
        self.loading = false;
        self.retry_at = retry;
        self.pull.elapsed_ms = Some(elapsed_ms);
        self.pull.consecutive_failures = self.pull.consecutive_failures.saturating_add(1);
        self.pull.error = Some(error);
        if let Some(board) = &mut self.board {
            board.pull = self.pull.clone();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEAD: u16 = ding_departures::config::DEFAULT_WALK_LEAD_MINUTES;
    const RUN: u16 = ding_departures::config::DEFAULT_RUN_MINUTES;

    fn stop() -> SavedStop {
        SavedStop {
            id: "de:08421:1350".into(),
            name: "Ehinger Tor".into(),
            place: Some("Ulm".into()),
            walk_minutes: Some(5),
            walk_lead_minutes: None,
            vehicles: Vec::new(),
            too_late: Default::default(),
            lines: Default::default(),
            show_leave_in: None,
        }
    }

    /// A departure monitor event of `rapidJSON`: `planned` and `real` are UTC
    /// times like `2026-12-13T12:04:00Z`.
    fn event(line: &str, direction: &str, class: u8, planned: &str, real: Option<&str>) -> Value {
        let mut event = serde_json::json!({
            "realtimeStatus": if real.is_some() { vec!["MONITORED"] } else { vec![] },
            "isRealtimeControlled": real.is_some(),
            "location": {"id": "de:08421:1350:1:A", "properties": {"platform": "A"}},
            "departureTimePlanned": planned,
            "transportation": {
                "number": line,
                "destination": {"name": direction},
                "product": {"class": class}
            }
        });
        if let Some(real) = real {
            event["departureTimeEstimated"] = real.into();
        }
        event
    }

    fn monitor(events: Vec<Value>) -> Value {
        serde_json::json!({
            "locations": [{"id": "de:08421:1350", "name": "Ulm, Ehinger Tor",
                           "disassembledName": "Ehinger Tor"}],
            "stopEvents": events
        })
    }

    /// Tram 2 to Kuhberg, `minutes` past 13:00 local time on 13 Dec 2026.
    fn payload(minutes: &[u32]) -> Value {
        monitor(
            minutes
                .iter()
                .map(|minute| {
                    event(
                        "2",
                        "Kuhberg",
                        4,
                        &format!("2026-12-13T12:{minute:02}:00Z"),
                        None,
                    )
                })
                .collect(),
        )
    }

    /// Monday 14 December 2026, 15:12:30 at Ehinger Tor: DING's answer and
    /// SWU's real answer from that afternoon.
    #[test]
    fn the_offline_timetable_stands_in_when_dings_answers_fail() {
        let now: Time = "2026-12-17T11:30:00Z".parse().unwrap();
        let answer = serde_json::json!({
            "api_version": 1, "stop": "de:08421:1350", "generated_at": now,
            "schedule": {
                "name": "Ulm Ehinger Tor", "ends": "2026-12-30",
                "calls": [
                    {"service": "daily", "seconds": 46_800, "line": "2", "destination": "Kuhberg",
                     "platform": "A", "vehicle": "tram"},
                    {"service": "daily", "seconds": 50_400, "line": "4", "destination": "Böfingen",
                     "platform": "B", "vehicle": "tram"}
                ],
                "calendar": {"daily": {"start": "2026-12-01", "end": "2026-12-30",
                    "days": [true, true, true, true, true, true, true]}},
                "exceptions": {}
            }
        });
        let offline = Offline::parse(&answer).unwrap();
        assert_eq!(offline.generated_at, Some(now));
        let mut state = StopState {
            offline: Some(offline),
            ..StopState::default()
        };
        // Nothing from DING yet: the timetable, 13:00 and 14:00 local time.
        let shown = state.shown(&stop(), LEAD, RUN, now).unwrap();
        assert_eq!(shown.source, Source::Timetable);
        assert_eq!(shown.timetable_through, Some("2026-12-30".parse().unwrap()));
        let lines: Vec<&str> = shown
            .departures
            .iter()
            .take(2)
            .map(|row| row.line.as_str())
            .collect();
        assert_eq!(lines, ["2", "4"]);
        assert!(
            shown
                .departures
                .iter()
                .all(|row| row.predicted_at.is_none())
        );
        // A current live board wins.
        let ding = monitor(Vec::new());
        let live = board(&stop(), LEAD, RUN, &ding, now, now).unwrap();
        state.succeeded(live, now, 10, 100, false, None);
        assert_eq!(
            state.shown(&stop(), LEAD, RUN, now).unwrap().source,
            Source::Ding
        );
        // Stale but not failing (a tab back from the background): the last
        // live board until the next answer.
        let later = now + TimeDelta::hours(1);
        assert_eq!(
            state.shown(&stop(), LEAD, RUN, later).unwrap().source,
            Source::Ding
        );
        // Stale and failing: the timetable again; past its end: the last
        // live board.
        state.failed("offline".into(), 10, None);
        assert_eq!(
            state.shown(&stop(), LEAD, RUN, later).unwrap().source,
            Source::Timetable
        );
        let january: Time = "2027-01-02T12:00:00Z".parse().unwrap();
        assert_eq!(
            state.shown(&stop(), LEAD, RUN, january).unwrap().source,
            Source::Ding
        );
    }

    #[test]
    fn only_stops_in_swus_network_miss_swu_live_times() {
        let ding = monitor(Vec::new());
        let now: Time = "2026-12-14T14:12:30Z".parse().unwrap();
        let marked = |state: &mut StopState, swu_down| {
            let mut board = board(&stop(), LEAD, RUN, &ding, now, now).unwrap();
            state.sharpen(&mut board, now, swu_down);
            board.live_missing
        };
        // Outside SWU's network, or not known yet: DING alone, no marker.
        let mut outside = StopState {
            no_swu: true,
            ..StopState::default()
        };
        assert!(marked(&mut outside, true).is_empty());
        assert!(marked(&mut StopState::default(), true).is_empty());
        // In SWU's network: marked while SWU is down or the stop's request
        // fails, not otherwise.
        let mut inside = StopState {
            swu_covered: true,
            ..StopState::default()
        };
        assert!(marked(&mut inside, false).is_empty());
        assert_eq!(marked(&mut inside, true), ["SWU"]);
        inside.swu_error = Some("SWU has no live data at the moment".into());
        assert_eq!(marked(&mut inside, false), ["SWU"]);
        let mut board = board(&stop(), LEAD, RUN, &ding, now, now).unwrap();
        inside.sharpen(&mut board, now, false);
        assert_eq!(board.live_label(Language::De), "Live · ohne SWU");
        assert_eq!(board.live_label(Language::En), "Live · no SWU");
    }

    #[test]
    fn swu_times_reach_the_board_and_revive_departures_ding_dropped() {
        let now: Time = "2026-12-14T14:12:30Z".parse().unwrap();
        let row = |line: &str, platform: &str, minute: u32, real: Option<u32>| {
            let utc = |minute: u32| format!("2026-12-14T14:{minute:02}:00Z");
            let mut row = event(line, "Ziel", 5, &utc(minute), real.map(utc).as_deref());
            row["location"]["properties"]["platform"] = platform.into();
            row
        };
        let ding = monitor(vec![
            // DING has line 12 gone at 15:12 and line 2 at 15:12.
            row("12", "E", 9, Some(12)),
            row("2", "C", 12, None),
            row("4", "D", 14, None),
            row("38", "A", 20, None),
        ]);
        let swu: Value = serde_json::from_str(r#"{"StopPassage":{"ServiceCategory":"Departures","UpdateInterval":"15 seconds","ContentScope":"Standard","StopNumber":1350,"StopCode":"EHI","StopName":"Ehinger Tor","Limit":5,"OrderedBy":"DepartureTime ascending","State":"ok","CurrentTimestamp":"2026-12-14T15:13:58+01:00","DepartureData":[{"StopPointNumber":"04","StopPointCode":"de:08421:1350:1:E_Bau","PlatformName":"E","VehicleNumber":461,"VehicleCategory":5,"RouteNumber":12,"RouteName":"12","Status":1,"DepartureDirectionText":"Unterweiler","DepartureTimeScheduled":"2026-12-14T15:09:00+01:00","DepartureTimeActual":"2026-12-14T15:13:01+01:00","DepartureCountdown":-57,"DepartureDeviation":241},{"StopPointNumber":"03","StopPointCode":"de:08421:1350:1:B","PlatformName":"B","VehicleNumber":191,"VehicleCategory":5,"RouteNumber":7,"RouteName":"7","Status":1,"DepartureDirectionText":"Jungingen","DepartureTimeScheduled":"2026-12-14T15:11:00+01:00","DepartureTimeActual":"2026-12-14T15:13:19+01:00","DepartureCountdown":-39,"DepartureDeviation":139},{"StopPointNumber":"04","StopPointCode":"de:08421:1350:1:E_Bau","PlatformName":"E","VehicleNumber":186,"VehicleCategory":5,"RouteNumber":7,"RouteName":"7","Status":1,"DepartureDirectionText":"Kasernstraße","DepartureTimeScheduled":"2026-12-14T15:11:00+01:00","DepartureTimeActual":"2026-12-14T15:13:24+01:00","DepartureCountdown":-34,"DepartureDeviation":144},{"StopPointNumber":"01","StopPointCode":"de:08421:1350:1:C","PlatformName":"C","VehicleNumber":60,"VehicleCategory":1,"RouteNumber":2,"RouteName":"2","Status":1,"DepartureDirectionText":"Science Park II","DepartureTimeScheduled":"2026-12-14T15:12:00+01:00","DepartureTimeActual":"2026-12-14T15:13:27+01:00","DepartureCountdown":-31,"DepartureDeviation":87},{"StopPointNumber":"02","StopPointCode":"de:08421:1350:1:D","PlatformName":"D","VehicleNumber":629,"VehicleCategory":5,"RouteNumber":4,"RouteName":"4","Status":1,"DepartureDirectionText":"Wiblingen","DepartureTimeScheduled":"2026-12-14T15:14:00+01:00","DepartureTimeActual":"2026-12-14T15:14:00+01:00","DepartureCountdown":2,"DepartureDeviation":0}]}}"#).unwrap();
        // Without SWU, DING's own view: lines 12 and 2 have gone.
        let mut plain = StopState::default();
        let mut alone = board(&stop(), LEAD, RUN, &ding, now, now).unwrap();
        plain.sharpen(&mut alone, now, false);
        let lines: Vec<_> = alone
            .departures
            .iter()
            .map(|row| row.line.as_str())
            .collect();
        assert_eq!(lines, ["4", "38"]);
        // With SWU, as the app does it: both are back, to the second.
        let mut state = StopState {
            swu: ding_departures::feed::swu::passages(&swu, "de:08421:1350"),
            ..StopState::default()
        };
        let mut board = board(&stop(), LEAD, RUN, &ding, now, now).unwrap();
        state.sharpen(&mut board, now, false);
        assert_eq!(state.swu_matched, 3);
        let shown: Vec<_> = board
            .departures
            .iter()
            .map(|row| (row.line.as_str(), row.delay_minutes()))
            .collect();
        assert_eq!(
            shown,
            [
                ("12", Some(4)),
                ("2", Some(1)),
                ("4", Some(0)),
                ("38", None)
            ]
        );
        let local = |row: &ding_departures::model::Departure| {
            row.effective()
                .with_timezone(&chrono::FixedOffset::east_opt(3600).unwrap())
                .format("%H:%M:%S")
                .to_string()
        };
        assert_eq!(local(&board.departures[0]), "15:13:01");
        assert_eq!(local(&board.departures[1]), "15:13:27");
    }

    #[test]
    fn answers_become_boards_with_the_chosen_walk() {
        // 13:00 local is 12:00 UTC in December.
        let now: Time = "2026-12-13T12:00:00Z".parse().unwrap();
        let board = board(&stop(), LEAD, RUN, &payload(&[4, 30]), now, now).unwrap();
        assert_eq!(board.name, "Ulm · Ehinger Tor");
        assert_eq!(board.walk_minutes, Some(5));
        assert_eq!(board.departures.len(), 2);
        assert_eq!(board.stale_at, now + STALE_AFTER);
        let data = snapshot(&board, Language::En, now);
        data.validate().unwrap();
        // A different stop in the answer is refused.
        let other = SavedStop {
            id: "de:08421:1202".into(),
            ..stop()
        };
        assert!(super::board(&other, LEAD, RUN, &payload(&[4]), now, now).is_err());
    }

    #[test]
    fn direction_filters_keep_only_matching_departures_and_disable_walk() {
        let now: Time = "2026-12-13T12:00:00Z".parse().unwrap();
        let mut stop = stop();
        stop.show_leave_in = Some(false);
        stop.lines.insert("2".into(), vec!["Kuhberg".into()]);
        let mut answer = payload(&[4, 30, 45]);
        answer["stopEvents"][1]["transportation"]["destination"]["name"] = "Böfingen".into();
        answer["stopEvents"][2]["transportation"]["number"] = "5".into();
        let result = board(&stop, LEAD, RUN, &answer, now, now).unwrap();
        assert_eq!(stop.walk_minutes, Some(5));
        assert_eq!(result.walk_minutes, None);
        assert_eq!(result.departures.len(), 1);
        assert_eq!(result.departures[0].destination, "Kuhberg");
        let catalog = feed::service_catalog(&answer);
        assert_eq!(catalog["2"], ["Böfingen", "Kuhberg"]);
        assert_eq!(catalog["5"], ["Kuhberg"]);
    }

    #[test]
    fn requests_follow_the_next_departure_and_back_off() {
        let now: Time = "2026-12-13T12:00:00Z".parse().unwrap();
        let mut state = StopState::default();
        assert!(state.due(now, true));
        state.started(now);
        assert!(!state.due(now + TimeDelta::minutes(5), true));
        // Leaving in 9 minutes: every minute on the board, every two on the
        // overview.
        let soon = board(&stop(), LEAD, RUN, &payload(&[14]), now, now).unwrap();
        state.succeeded(soon.clone(), now, 120, 2048, false, None);
        assert_eq!(state.interval(now, true), TimeDelta::seconds(60));
        assert_eq!(state.interval(now, false), TimeDelta::seconds(120));
        assert!(state.due(now + TimeDelta::seconds(60), true));
        assert_eq!(state.board.as_ref().unwrap().pull.successes, 1);
        // The relay's wait until its copy goes stale is kept.
        state.succeeded(
            soon,
            now,
            120,
            2048,
            false,
            Some(now + TimeDelta::seconds(90)),
        );
        assert!(!state.due(now + TimeDelta::seconds(60), true));
        assert!(state.due(now + TimeDelta::seconds(90), true));
        // The walk is 5 minutes. Leaving in 30 minutes: every two minutes,
        // but never past 20 minutes before leaving; in 50, every five;
        // nothing to leave for: 15 minutes.
        let tier = |minute: u32| {
            let mut state = StopState::default();
            state.succeeded(
                board(&stop(), LEAD, RUN, &payload(&[minute]), now, now).unwrap(),
                now,
                1,
                1,
                false,
                None,
            );
            state.interval(now, true).num_seconds()
        };
        assert_eq!(tier(35), 2 * 60);
        assert_eq!(tier(26), 60);
        assert_eq!(tier(55), 5 * 60);
        assert_eq!(
            StopState::default().interval(now, true).num_seconds(),
            15 * 60
        );
        // Failures double the interval, up to 15 minutes, and the relay's
        // wish to wait is kept.
        let later = board(&stop(), LEAD, RUN, &payload(&[40]), now, now).unwrap();
        state.succeeded(later, now, 120, 2048, false, None);
        assert_eq!(state.interval(now, true), TimeDelta::seconds(120));
        state.started(now);
        state.failed("HTTP 503".into(), 30, Some(now + TimeDelta::seconds(90)));
        assert_eq!(state.interval(now, true), TimeDelta::seconds(240));
        assert!(!state.due(now + TimeDelta::seconds(60), true));
        for _ in 0..5 {
            state.failed("HTTP 503".into(), 30, None);
        }
        assert_eq!(state.interval(now, true), TimeDelta::seconds(15 * 60));
        assert_eq!(state.board.as_ref().unwrap().pull.consecutive_failures, 6);
        // A quiet stop polled every 15 minutes does not read stale between
        // polls: stale only once the next answer is 3 minutes overdue.
        let mut quiet = StopState::default();
        quiet.succeeded(
            board(&stop(), LEAD, RUN, &payload(&[]), now, now).unwrap(),
            now,
            1,
            1,
            false,
            None,
        );
        assert_eq!(
            quiet.board.as_ref().unwrap().stale_at,
            now + TimeDelta::minutes(15) + STALE_AFTER
        );
    }
}

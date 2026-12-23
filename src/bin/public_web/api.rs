// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! The relay endpoints (departures, SWU, stop search, status) and the
//! background source checks.

use super::*;

#[derive(Deserialize)]
pub(super) struct StopQuery {
    pub(super) stop: Option<String>,
    /// `de` (the default) or `en`: the language DING is asked for.
    lang: Option<String>,
}

/// The language a request asks for: `en`, or `de` for anything else.
pub(super) fn language(lang: Option<&str>) -> Language {
    match lang {
        Some("en") => Language::En,
        _ => Language::De,
    }
}

/// Whether `id` looks like a DING stop ID (`de:08421:1202`).
pub(super) fn valid_stop(id: &str) -> bool {
    (3..=80).contains(&id.len())
        && id.contains(':')
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b":_-".contains(&byte))
}

/// Returns a fresh departure answer or tries the relay with stale data as fallback.
pub(super) async fn departures(
    State(server): State<Arc<Server>>,
    Query(query): Query<StopQuery>,
    headers: HeaderMap,
) -> Response {
    let Some(stop) = query.stop.filter(|stop| valid_stop(stop)) else {
        return failure(StatusCode::BAD_REQUEST, "Invalid stop", None);
    };
    let language = language(query.lang.as_deref());
    // Answers differ by language, so each has its own cache entry.
    let key = format!("{}:{stop}", feed::language_code(language));
    let (cached, other) = {
        let cache = lock(&server.departures);
        let other = format!("{}:{stop}", language.pick("en", "de"));
        (
            cache.entries.get(&key).cloned(),
            cache.entries.get(&other).cloned(),
        )
    };
    if let Some(answer) = cached.as_ref().filter(|answer| answer.fresh()) {
        lock(&server.counters).cache_hits += 1;
        return json_answer(answer, &headers, Outcome::Hit, answer.refresh_after());
    }
    // Without a fresh answer: the last one in this language, or else the
    // stop's answer in the other language, until DING may be asked again.
    let stale = |server: &Server, retry: u64, message: &str| match cached
        .as_ref()
        .filter(|answer| answer.kept())
        .or(other.as_ref().filter(|answer| answer.kept()))
    {
        Some(answer) => {
            lock(&server.counters).stale_answers += 1;
            json_answer(answer, &headers, Outcome::Stale, retry)
        }
        None => failure(StatusCode::SERVICE_UNAVAILABLE, message, Some(retry)),
    };
    match server
        .relay(
            Endpoint::Departures,
            key,
            &feed::departures_query(&stop, language),
        )
        .await
    {
        Upstream::Answer(answer) => {
            json_answer(&answer, &headers, Outcome::Fetched, answer.refresh_after())
        }
        Upstream::Busy(retry) => stale(&server, retry, "DING is busy; try again shortly"),
        Upstream::Throttled(retry) => {
            stale(&server, retry, "Stop was just asked for; try again shortly")
        }
        Upstream::Failed(message, retry) => stale(&server, retry, &message),
    }
}

/// SWU's live departures for a DING stop, for the app to lay over DING's
/// times. 404 for stops SWU does not serve.
pub(super) async fn swu(
    State(server): State<Arc<Server>>,
    Query(query): Query<StopQuery>,
    headers: HeaderMap,
) -> Response {
    let Some(stop) = query.stop.filter(|stop| valid_stop(stop)) else {
        return failure(StatusCode::BAD_REQUEST, "Invalid stop", None);
    };
    let number = server.swu_url.as_ref().and_then(|_| {
        let index = lock(&server.swu_index);
        feed::swu::stop_number(&stop, Some(&index))
    });
    let Some(number) = number else {
        return failure(StatusCode::NOT_FOUND, "No SWU data for this stop", None);
    };
    let cached = lock(&server.swu).entries.get(&stop).cloned();
    if let Some(answer) = cached.as_ref().filter(|answer| answer.fresh()) {
        lock(&server.counters).cache_hits += 1;
        return json_answer(answer, &headers, Outcome::Hit, answer.refresh_after());
    }
    // While SWU has no live data anywhere, one request per pause is enough.
    if let Some(retry) = lock(&server.sources).swu_pause(Utc::now()) {
        return failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "SWU has no live data at the moment",
            Some(retry),
        );
    }
    let stale = |server: &Server, retry: u64, message: &str| match cached
        .as_ref()
        .filter(|answer| answer.kept())
    {
        Some(answer) => {
            lock(&server.counters).stale_answers += 1;
            json_answer(answer, &headers, Outcome::Stale, retry)
        }
        None => failure(StatusCode::SERVICE_UNAVAILABLE, message, Some(retry)),
    };
    let number = number.to_string();
    let limit = feed::swu::LIMIT.to_string();
    match server
        .relay(
            Endpoint::Swu,
            stop,
            &[("StopNumber", &number), ("Limit", &limit)],
        )
        .await
    {
        Upstream::Answer(answer) => {
            json_answer(&answer, &headers, Outcome::Fetched, answer.refresh_after())
        }
        Upstream::Busy(retry) => stale(&server, retry, "SWU is busy; try again shortly"),
        Upstream::Throttled(retry) => {
            stale(&server, retry, "Stop was just asked for; try again shortly")
        }
        Upstream::Failed(message, retry) => stale(&server, retry, &message),
    }
}

/// Checks DING and SWU every `every` seconds: DING with a stop search when
/// no request reached it meanwhile, SWU with its vehicle list, which shows
/// how many vehicles are on a trip.
pub(super) async fn check_sources(server: std::sync::Weak<Server>, every: u64) {
    let every = Duration::from_secs(every);
    loop {
        tokio::time::sleep(every).await;
        let Some(server) = server.upgrade() else {
            break;
        };
        let now = Utc::now();
        let quiet = {
            let sources = lock(&server.sources);
            let last = sources
                .health
                .ding
                .last_ok
                .max(sources.health.ding.last_failure);
            last.is_none_or(|last| (now - last).to_std().unwrap_or_default() >= every)
        };
        if quiet {
            let result = server
                .fetch(
                    "DING",
                    &server.stops_url,
                    &feed::stops_query("Ulm Hauptbahnhof", Language::De),
                    feed::LIMIT,
                )
                .await;
            lock(&server.sources).record(Endpoint::Stops, &result, Utc::now());
        }
        if let Some(departures) = &server.swu_url {
            let url = departures.replace(feed::swu::DEPARTURES_PATH, "/vehicle/trip/Trip");
            let result = server
                .fetch("SWU", &url, &[], feed::swu::RESPONSE_LIMIT)
                .await;
            let mut sources = lock(&server.sources);
            match result {
                Ok(body) => {
                    sources.swu_vehicles = serde_json::from_slice::<serde_json::Value>(&body)
                        .ok()
                        .and_then(|payload| {
                            ding_departures::monitor::swu_vehicles_on_trips(&payload)
                        });
                    sources.swu_vehicles_at = Some(Utc::now());
                }
                Err((message, _)) => sources.health.swu.failure(Utc::now(), &message),
            }
        }
    }
}

/// Reads SWU's stop list daily (hourly after a failure), so Neu-Ulm and
/// other stops map to SWU's numbers. Until then the DING number is used.
pub(super) async fn refresh_swu_index(server: std::sync::Weak<Server>) {
    loop {
        let Some(strong) = server.upgrade() else {
            break;
        };
        let Some(url) = strong.swu_stops_url.clone() else {
            break;
        };
        let result = strong
            .fetch("SWU", &url, &[], feed::swu::RESPONSE_LIMIT)
            .await
            .ok()
            .and_then(|body| serde_json::from_slice::<serde_json::Value>(&body).ok())
            .map(|payload| feed::swu::stop_index(&payload))
            .filter(|index| !index.is_empty());
        let wait = match result {
            Some(index) => {
                eprintln!("SWU stop list: {} stops", index.len());
                *lock(&strong.swu_index) = index;
                24 * 3600
            }
            None => {
                eprintln!("SWU stop list unavailable; using DING stop numbers");
                3600
            }
        };
        drop(strong);
        tokio::time::sleep(Duration::from_secs(wait)).await;
    }
}

/// Reads SWU's vehicle list daily (hourly after a failure) for the
/// electric and hybrid vehicles in it.
pub(super) async fn refresh_swu_fleet(server: std::sync::Weak<Server>) {
    loop {
        let Some(strong) = server.upgrade() else {
            break;
        };
        let Some(url) = strong.swu_fleet_url.clone() else {
            break;
        };
        let result = strong
            .fetch(
                "SWU",
                &url,
                &[("ContentScope", "extended")],
                feed::swu::RESPONSE_LIMIT,
            )
            .await
            .ok()
            .and_then(|body| serde_json::from_slice::<serde_json::Value>(&body).ok())
            .map(|payload| feed::swu::fleet(&payload))
            .filter(|fleet| !fleet.is_empty());
        let wait = match result {
            Some(fleet) => {
                eprintln!("SWU vehicle list: {} electric or hybrid", fleet.len());
                *lock(&strong.swu_fleet) = fleet;
                24 * 3600
            }
            None => 3600,
        };
        drop(strong);
        tokio::time::sleep(Duration::from_secs(wait)).await;
    }
}

/// The electric and hybrid vehicles by number, for the board's vehicle list.
pub(super) async fn swu_vehicles(State(server): State<Arc<Server>>) -> Response {
    let vehicles: std::collections::BTreeMap<String, feed::swu::Drive> = lock(&server.swu_fleet)
        .iter()
        .map(|(number, drive)| (number.to_string(), *drive))
        .collect();
    let mut response = axum::Json(serde_json::json!({ "vehicles": vehicles })).into_response();
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=3600"),
    );
    response
}

#[derive(Deserialize)]
pub(super) struct SearchQuery {
    q: Option<String>,
    /// `de` (the default) or `en`.
    lang: Option<String>,
}

/// Normalizes stop search input and shares results by language and query.
pub(super) async fn stops(
    State(server): State<Arc<Server>>,
    Query(query): Query<SearchQuery>,
    headers: HeaderMap,
) -> Response {
    let name: String = query
        .q
        .unwrap_or_default()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let length = name.chars().count();
    if !(2..=60).contains(&length) || name.chars().any(char::is_control) {
        return failure(StatusCode::BAD_REQUEST, "Search for 2–60 characters", None);
    }
    let language = language(query.lang.as_deref());
    let key = format!("{}:{}", feed::language_code(language), name.to_lowercase());
    if let Some(answer) = lock(&server.stops)
        .entries
        .get(&key)
        .filter(|answer| answer.fresh())
        .cloned()
    {
        lock(&server.counters).cache_hits += 1;
        return json_answer(&answer, &headers, Outcome::Hit, answer.refresh_after());
    }
    match server
        .relay(Endpoint::Stops, key, &feed::stops_query(&name, language))
        .await
    {
        Upstream::Answer(answer) => {
            json_answer(&answer, &headers, Outcome::Fetched, answer.refresh_after())
        }
        Upstream::Busy(retry) | Upstream::Throttled(retry) => failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "DING is busy; try again shortly",
            Some(retry),
        ),
        Upstream::Failed(message, retry) => failure(StatusCode::BAD_GATEWAY, &message, Some(retry)),
    }
}

/// Aggregates for the public diagnostics: counts only, no IDs or addresses.
pub(super) fn usage_summary(usage: &ding_departures::usage::Usage) -> serde_json::Value {
    let distinct: serde_json::Map<_, _> = usage
        .distinct(Utc::now())
        .into_iter()
        .map(|(span, count)| (span.to_owned(), count.into()))
        .collect();
    let last = usage.last.as_ref().map(|window| {
        serde_json::json!({
            "started_at": window.started_at,
            "ended_at": window.ended_at,
            "requests": window.requests,
            "clients": window.clients,
            "per_client": window.per_client,
            "cache_hits": window.cache_hits,
            "stale": window.stale,
            "rate_limited": window.rate_limited,
            "server_errors": window.server_errors,
            "ding_requests": window.ding_requests,
            "swu_requests": window.swu_requests,
            "mean_ms": window.mean_ms,
        })
    });
    serde_json::json!({ "distinct_clients": distinct, "last_window": last })
}

pub(super) async fn status(State(server): State<Arc<Server>>) -> Response {
    let counters = serde_json::to_value(&*lock(&server.counters)).unwrap_or_default();
    let left = |until: &Mutex<Option<Instant>>| {
        lock(until)
            .and_then(|until| until.checked_duration_since(Instant::now()))
            .map(|left| left.as_secs())
    };
    let backoff = left(&server.ding_budget.backoff_until);
    let swu_backoff = left(&server.swu_budget.backoff_until);
    let sources = {
        let sources = lock(&server.sources);
        serde_json::json!({
            "ding": sources.health.ding,
            "swu": sources.health.swu,
            "swu_vehicles_on_trips": sources.swu_vehicles,
            "swu_vehicles_checked_at": sources.swu_vehicles_at,
            "swu_paused_seconds": sources.swu_pause(Utc::now()),
        })
    };
    let body = serde_json::json!({
        "api_version": ding_departures::http_api::VERSION_V1,
        "service": "public-web",
        "version": env!("CARGO_PKG_VERSION"),
        "started_at": server.started_at,
        "uptime_seconds": server.started.elapsed().as_secs(),
        "now": Utc::now(),
        "cached_stops": lock(&server.departures).entries.len(),
        "cached_searches": lock(&server.stops).entries.len(),
        "clients_tracked": lock(&server.clients).len(),
        "upstream_in_flight": UPSTREAM_PARALLEL - server.slots.available_permits(),
        "upstream_backoff_seconds": backoff,
        "swu_backoff_seconds": swu_backoff,
        "swu_enabled": server.swu_url.is_some(),
        "swu_stops_known": lock(&server.swu_index).len(),
        "cached_swu_stops": lock(&server.swu).entries.len(),
        "limits": {
            "departures_fresh_seconds": [60, 2 * 60, 5 * 60, 15 * 60],
            "stop_floor_seconds": STOP_FLOOR.as_secs(),
            "upstream_per_minute": UPSTREAM_PER_MINUTE,
            "client_burst": CLIENT_BURST,
            "client_per_second": CLIENT_PER_SECOND,
        },
        "counters": counters,
        "usage": usage_summary(&lock(&server.usage)),
        "sources": sources,
        "timetable": server.timetable.as_ref().map(Timetable::report),
    });
    ([(header::CACHE_CONTROL, "no-store")], axum::Json(body)).into_response()
}

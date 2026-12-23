// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! The public web app: serves the installable app (WebAssembly; it draws the
//! board and keeps its settings in the browser) and relays two DING requests
//! for it, the stop finder (`/api/stops`) and the departure monitor
//! (`/api/departures`), because DING does not allow browsers to ask
//! directly. Answers are passed on unchanged, cached per stop and query,
//! and limited per client and in total.

#[path = "public_web/api.rs"]
mod api;
#[path = "public_web/cache.rs"]
mod cache;
#[path = "public_web/timetable.rs"]
mod timetable;

use anyhow::{Context, Result, bail};
use api::*;
use axum::{
    Router,
    body::Bytes,
    extract::{ConnectInfo, Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
#[cfg(test)]
use cache::CACHE_BYTES;
use cache::{Answer, Bucket, Budget, CACHE_ENTRIES, Cache};
use chrono::{DateTime, Utc};
use ding_departures::{config::Language, feed, health};
use flate2::{Compression, write::GzEncoder};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    env, fs,
    io::{Read, Write},
    net::{IpAddr, SocketAddr, TcpStream},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};
use timetable::{Timetable, refresh_timetable, timetable};

use tokio::sync::{Semaphore, watch};

/// DING is asked for one stop at most this often, whatever the language.
/// How long the fallback server is asked first once DING has failed.
const FALLBACK_PREFERRED: Duration = Duration::from_secs(60);
const STOP_FLOOR: Duration = Duration::from_secs(60);
/// Departure answers stay fresh for a tier chosen by the stop's next
/// departure (see `departures_ttl`); older ones are still served for this
/// long while DING cannot be asked.
const DEPARTURES_GRACE: Duration = Duration::from_secs(600);
/// Stop finder answers rarely change.
const STOPS_FRESH: Duration = Duration::from_secs(3600);
/// Requests to DING at once, and per minute in total.
const UPSTREAM_PARALLEL: usize = 4;
const UPSTREAM_PER_MINUTE: f64 = 90.0;
/// API requests per client: a burst, then one per second.
const CLIENT_BURST: f64 = 30.0;
const CLIENT_PER_SECOND: f64 = 1.0;
const CLIENTS_TRACKED: usize = 10_000;

const SECURITY_HEADERS: [(&str, &str); 7] = [
    // Ignored by browsers over plain HTTP; binds them to HTTPS behind the proxy.
    ("strict-transport-security", "max-age=15552000"),
    (
        "content-security-policy",
        "default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self'; img-src 'self' blob: data:; connect-src 'self'; font-src 'self'; manifest-src 'self'; worker-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'",
    ),
    ("x-content-type-options", "nosniff"),
    ("referrer-policy", "no-referrer"),
    ("cross-origin-opener-policy", "same-origin"),
    ("cross-origin-resource-policy", "same-origin"),
    (
        "permissions-policy",
        "camera=(), microphone=(), geolocation=(), payment=(), usb=()",
    ),
];

/// A file of the app, read once at start.
struct Asset {
    mime: &'static str,
    plain: Bytes,
    gzip: Option<Bytes>,
    tag: String,
}

/// How long a departure answer stays fresh, by the time until the stop's
/// next departure: the further away, the longer. A refresh is never put off
/// past the moment that departure comes within 20 minutes.
fn departures_ttl(next: Option<chrono::TimeDelta>) -> Duration {
    let Some(lead) = next.map(|lead| lead.num_seconds().max(0) as u64) else {
        return Duration::from_secs(15 * 60);
    };
    let tier = match lead / 60 {
        0..20 => 60,
        20..45 => 2 * 60,
        45..90 => 5 * 60,
        _ => 15 * 60,
    };
    let until_near = lead.saturating_sub(20 * 60);
    Duration::from_secs(tier.min(until_near).max(STOP_FLOOR.as_secs()))
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
enum Endpoint {
    Departures,
    Stops,
    /// SWU's live departures for one stop.
    Swu,
}

impl Endpoint {
    /// Freshness and fallback lifetime of an answer, from its parsed JSON
    /// (`None` where it did not parse).
    fn lifetimes(
        self,
        payload: Option<&serde_json::Value>,
        now: DateTime<Utc>,
    ) -> (Duration, Duration) {
        match self {
            Self::Departures => {
                let next = payload
                    .and_then(|payload| feed::next_departure(payload, now))
                    .map(|at| at - now);
                let fresh = departures_ttl(next);
                (fresh, fresh + DEPARTURES_GRACE)
            }
            Self::Stops => (STOPS_FRESH, STOPS_FRESH),
            Self::Swu => {
                let next = payload
                    .and_then(|payload| feed::swu::next_departure(payload, now))
                    .map(|at| at - now);
                // An empty SWU answer ("no departures found") is more often
                // a gap at SWU than a quiet stop: kept only for the minimum.
                let fresh = match next {
                    Some(_) => departures_ttl(next),
                    None => STOP_FLOOR,
                };
                (fresh, fresh + DEPARTURES_GRACE)
            }
        }
    }

    /// Who answers this endpoint, for messages.
    fn source(self) -> &'static str {
        match self {
            Self::Departures | Self::Stops => "DING",
            Self::Swu => "SWU",
        }
    }
}

type Pending = HashMap<(Endpoint, String), watch::Receiver<Option<Upstream>>>;

/// Counters for `/api/status`.
#[derive(Default, Serialize)]
struct Counters {
    pages: u64,
    files: u64,
    api: u64,
    /// Requests refused for too many requests: all, and those for DING
    /// data (departures, stop search) and for SWU data.
    limited: u64,
    limited_ding: u64,
    limited_swu: u64,
    /// Departure requests answered from cache because the stop was asked
    /// for within the last minute.
    throttled: u64,
    cache_hits: u64,
    stale_answers: u64,
    upstream_requests: u64,
    upstream_failures: u64,
    ding_requests: u64,
    ding_failures: u64,
    swu_requests: u64,
    swu_failures: u64,
    /// Requests to the fallback server (EFA-BW), those that failed, and
    /// answers it gave in place of DING.
    fallback_requests: u64,
    fallback_failures: u64,
    fallback_answers: u64,
    /// DING's last response time and error.
    last_upstream_ms: Option<u64>,
    last_upstream_at: Option<DateTime<Utc>>,
    last_error: Option<String>,
    last_error_at: Option<DateTime<Utc>>,
    /// SWU's last response time and error.
    swu_last_ms: Option<u64>,
    swu_last_at: Option<DateTime<Utc>>,
    swu_last_error: Option<String>,
    swu_last_error_at: Option<DateTime<Utc>>,
}

struct Server {
    assets: HashMap<String, Asset>,
    client: reqwest::Client,
    departures_url: String,
    stops_url: String,
    /// The fallback EFA server's departure and stop finder addresses, asked
    /// when DING fails; `None` with the fallback turned off.
    fallback: Option<(String, String)>,
    /// While DING is failing and the fallback answers, the fallback is asked
    /// first until then; DING is probed again afterwards.
    prefer_fallback_until: Mutex<Option<Instant>>,
    /// SWU's departures address; `None` with SWU turned off.
    swu_url: Option<String>,
    /// SWU's stop list address.
    swu_stops_url: Option<String>,
    /// SWU's vehicle list, and the electric and hybrid vehicles in it.
    swu_fleet_url: Option<String>,
    swu_fleet: Mutex<std::collections::BTreeMap<u32, feed::swu::Drive>>,
    /// SWU stop numbers by DING stop ID; empty until read.
    swu_index: Mutex<std::collections::BTreeMap<String, u32>>,
    proxy: Proxy,
    departures: Mutex<Cache>,
    stops: Mutex<Cache>,
    swu: Mutex<Cache>,
    pending: Mutex<Pending>,
    /// When DING was last asked for each stop.
    asked: Mutex<HashMap<String, Instant>>,
    clients: Mutex<HashMap<IpAddr, Bucket>>,
    ding_budget: Budget,
    /// SWU's own budget and wait, apart from DING's.
    swu_budget: Budget,
    slots: Arc<Semaphore>,
    counters: Mutex<Counters>,
    /// Distinct clients, access log, and metrics.
    usage: Mutex<ding_departures::usage::Usage>,
    /// Whether DING and SWU are up.
    sources: Mutex<Sources>,
    started_at: DateTime<Utc>,
    started: Instant,
    /// The GTFS timetable for offline boards; `None` without a data
    /// directory or with `PUBLIC_WEB_TIMETABLE=off`.
    timetable: Option<Timetable>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

fn gzip(bytes: &[u8]) -> Bytes {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    // Writing to a Vec cannot fail.
    let _ = encoder.write_all(bytes);
    encoder.finish().unwrap_or_default().into()
}

fn mime(path: &Path) -> Option<&'static str> {
    Some(match path.extension()?.to_str()? {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "wasm" => "application/wasm",
        "json" => "application/json",
        "webmanifest" => "application/manifest+json",
        "png" => "image/png",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        "ttf" => "font/ttf",
        "woff2" => "font/woff2",
        "txt" => "text/plain; charset=utf-8",
        _ => return None,
    })
}

/// Reads the built app from `root`.
/// Reads the deployed app files into memory and prepares their HTTP representations.
fn load_assets(root: &Path) -> Result<HashMap<String, Asset>> {
    let mut assets = HashMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let entries =
            fs::read_dir(&directory).with_context(|| format!("reading {}", directory.display()))?;
        for entry in entries {
            let path = entry?.path();
            if path.is_dir() {
                pending.push(path);
                continue;
            }
            let Some(mime) = mime(&path) else { continue };
            let bytes = fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
            let relative = path
                .strip_prefix(root)?
                .to_string_lossy()
                .replace('\\', "/");
            let compressible = !mime.starts_with("image/png") && !mime.starts_with("font/woff2");
            let gzip = compressible.then(|| gzip(&bytes));
            let tag = format!("\"{:016x}\"", fingerprint(&bytes));
            assets.insert(
                format!("/{relative}"),
                Asset {
                    mime,
                    plain: bytes.into(),
                    gzip,
                    tag,
                },
            );
        }
    }
    if !assets.contains_key("/index.html") {
        bail!(
            "{} holds no index.html; build the app first",
            root.display()
        );
    }
    Ok(assets)
}

/// FNV-1a, enough to tell versions of a file apart.
fn fingerprint(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn accepts_gzip(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|coding| {
            let mut parts = coding.split(';');
            parts.next().is_some_and(|name| name.trim() == "gzip")
                && parts.all(|parameter| parameter.trim() != "q=0")
        })
}

fn body(plain: &Bytes, gzip: Option<&Bytes>, headers: &HeaderMap) -> (Option<&'static str>, Bytes) {
    match gzip {
        Some(gzip) if accepts_gzip(headers) && gzip.len() < plain.len() => {
            (Some("gzip"), gzip.clone())
        }
        _ => (None, plain.clone()),
    }
}

/// Serves an app asset with content negotiation and a conditional response.
async fn asset(State(server): State<Arc<Server>>, request: Request) -> Response {
    let path = match request.uri().path() {
        "/" => "/index.html",
        path => path,
    };
    let Some(asset) = server.assets.get(path) else {
        return (StatusCode::NOT_FOUND, "Not found").into_response();
    };
    {
        let mut counters = lock(&server.counters);
        if path == "/index.html" {
            counters.pages += 1;
        } else {
            counters.files += 1;
        }
    }
    let headers = request.headers();
    let unchanged = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.split(',').any(|tag| tag.trim() == asset.tag));
    let mut response = if unchanged {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        let (encoding, bytes) = body(&asset.plain, asset.gzip.as_ref(), headers);
        let mut response = ([(header::CONTENT_TYPE, asset.mime)], bytes).into_response();
        if let Some(encoding) = encoding {
            response
                .headers_mut()
                .insert(header::CONTENT_ENCODING, HeaderValue::from_static(encoding));
        }
        response
    };
    let headers = response.headers_mut();
    // The service worker keeps the app offline; the browser always asks.
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    headers.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    if let Ok(tag) = HeaderValue::from_str(&asset.tag) {
        headers.insert(header::ETAG, tag);
    }
    response
}

struct Proxy {
    peers: Vec<IpAddr>,
    header: &'static str,
}

/// Uses the direct peer unless it belongs to a configured proxy. A trusted proxy
/// must provide an unambiguous client address in the selected header.
fn client_address(proxy: &Proxy, peer: SocketAddr, headers: &HeaderMap) -> IpAddr {
    let peer = peer.ip().to_canonical();
    if proxy.peers.contains(&peer) {
        let mut values = headers.get_all(proxy.header).iter();
        if let Some(value) = values.next().and_then(|value| value.to_str().ok())
            && values.next().is_none()
        {
            let value = if proxy.header == "x-forwarded-for" {
                value.rsplit(',').next().unwrap_or(value)
            } else {
                value
            };
            if let Ok(ip) = value.trim().parse::<IpAddr>() {
                return ip.to_canonical();
            }
        }
    }
    peer
}

fn admit(server: &Server, client: IpAddr) -> bool {
    let now = Instant::now();
    let mut clients = lock(&server.clients);
    if clients.len() >= CLIENTS_TRACKED && !clients.contains_key(&client) {
        // Forget clients whose buckets have refilled.
        clients.retain(|_, bucket| {
            now.saturating_duration_since(bucket.at).as_secs_f64() * CLIENT_PER_SECOND
                < CLIENT_BURST
        });
        if clients.len() >= CLIENTS_TRACKED {
            return false;
        }
    }
    clients
        .entry(client)
        .or_insert_with(|| Bucket::full(CLIENT_BURST, now))
        .take(CLIENT_BURST, CLIENT_PER_SECOND, now)
}

/// API middleware: counts requests and limits them per client.
async fn api_limit(
    State(server): State<Arc<Server>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: Request,
    next: Next,
) -> Response {
    lock(&server.counters).api += 1;
    let client = client_address(&server.proxy, peer, request.headers());
    if !admit(&server, client) {
        let endpoint = request.uri().path().rsplit('/').next().unwrap_or_default();
        let mut counters = lock(&server.counters);
        counters.limited += 1;
        match endpoint {
            "departures" | "stops" => counters.limited_ding += 1,
            "swu" => counters.limited_swu += 1,
            _ => {}
        }
        drop(counters);
        return (
            StatusCode::TOO_MANY_REQUESTS,
            [(header::RETRY_AFTER, "5")],
            "Too many requests",
        )
            .into_response();
    }
    next.run(request).await
}

/// DING's and SWU's health, from every request and a periodic check.
#[derive(Default)]
struct Sources {
    health: ding_departures::monitor::Sources,
    /// Vehicles on a trip in SWU's last vehicle list.
    swu_vehicles: Option<usize>,
    swu_vehicles_at: Option<DateTime<Utc>>,
}

impl Sources {
    fn record(
        &mut self,
        endpoint: Endpoint,
        result: &Result<Bytes, (String, Option<Duration>)>,
        now: DateTime<Utc>,
    ) {
        match (endpoint, result) {
            (Endpoint::Swu, Err((message, _))) => self.health.swu.failure(now, message),
            (Endpoint::Swu, Ok(body)) => {
                let payload = serde_json::from_slice::<serde_json::Value>(body).ok();
                self.record_answer(endpoint, payload.as_ref(), now);
            }
            (_, Ok(_)) => self.health.ding.success(now),
            (_, Err((message, _))) => self.health.ding.failure(now, message),
        }
    }

    /// Records an answer from DING that was no departure list.
    fn record_failure(&mut self, now: DateTime<Utc>, message: &str) {
        self.health.ding.failure(now, message);
    }

    /// Records a successful answer whose JSON is already parsed.
    fn record_answer(
        &mut self,
        endpoint: Endpoint,
        payload: Option<&serde_json::Value>,
        now: DateTime<Utc>,
    ) {
        if endpoint == Endpoint::Swu {
            let rows = payload
                .and_then(|payload| payload["StopPassage"]["DepartureData"].as_array())
                .map_or(0, Vec::len);
            self.health.swu_answer(rows, now);
        } else {
            self.health.ding.success(now);
        }
    }

    /// Whether SWU stop requests pause now, and for how many seconds.
    fn swu_pause(&self, now: DateTime<Utc>) -> Option<u64> {
        self.health.swu_pause(now)
    }
}

/// Where an answer came from, sent as `X-Cache` and kept in the access log.
#[derive(Clone, Copy, PartialEq)]
enum Outcome {
    Hit,
    Fetched,
    Stale,
}

/// Writes each API request to the access log and the usage metrics.
async fn access(State(server): State<Arc<Server>>, request: Request, next: Next) -> Response {
    let started = Instant::now();
    // The full path: nested routers see it without their prefix.
    let uri = request
        .extensions()
        .get::<axum::extract::OriginalUri>()
        .map_or_else(|| request.uri().clone(), |original| original.0.clone());
    let path = uri
        .path_and_query()
        .map_or_else(|| uri.path().to_owned(), |path| path.as_str().to_owned());
    // Long or odd paths are cut, so the log stays one short line each.
    let path: String = path.chars().filter(|c| !c.is_control()).take(200).collect();
    let client = request
        .headers()
        .get("x-client-id")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let response = next.run(request).await;
    let cache = response
        .headers()
        .get("x-cache")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    lock(&server.usage).request(
        &ding_departures::usage::Request {
            path: &path,
            status: response.status().as_u16(),
            elapsed_ms: started.elapsed().as_millis() as u64,
            cache,
            client: client.as_deref(),
        },
        Utc::now(),
    );
    let mut response = response;
    let (ding, swu) = {
        let sources = lock(&server.sources);
        (
            source_header(&sources.health.ding),
            source_header(&sources.health.swu),
        )
    };
    let headers = response.headers_mut();
    if let Ok(value) = HeaderValue::from_str(&ding) {
        headers.insert("x-source-ding", value);
    }
    if server.swu_url.is_some()
        && let Ok(value) = HeaderValue::from_str(&swu)
    {
        headers.insert("x-source-swu", value);
    }
    response
}

/// `state` or `state; since=…` for the `X-Source-*` headers.
fn source_header(source: &ding_departures::monitor::Source) -> String {
    let state = serde_json::to_value(source.state)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default();
    match source.since {
        Some(since) => format!(
            "{state}; since={}",
            since.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
        ),
        None => state,
    }
}

/// `refresh` tells the app how many seconds to wait before asking again.
fn json_answer(answer: &Answer, headers: &HeaderMap, outcome: Outcome, refresh: u64) -> Response {
    let stale = outcome == Outcome::Stale;
    let (encoding, bytes) = body(&answer.plain, Some(&answer.gzip), headers);
    let mut response = ([(header::CONTENT_TYPE, "application/json")], bytes).into_response();
    let headers = response.headers_mut();
    if let Some(encoding) = encoding {
        headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static(encoding));
    }
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    if let Ok(value) = HeaderValue::from_str(&answer.fetched_at.to_rfc3339()) {
        headers.insert("x-fetched-at", value);
    }
    if stale {
        headers.insert("x-stale", HeaderValue::from_static("1"));
    }
    headers.insert("x-refresh-after", HeaderValue::from(refresh.max(1)));
    headers.insert(
        "x-cache",
        HeaderValue::from_static(match outcome {
            Outcome::Hit => "hit",
            Outcome::Fetched => "fetched",
            Outcome::Stale => "stale",
        }),
    );
    response
}

fn failure(status: StatusCode, message: &str, retry: Option<u64>) -> Response {
    let mut response = (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        axum::Json(serde_json::json!({ "api_version": ding_departures::http_api::VERSION_V1, "error": message })),
    )
        .into_response();
    if let Some(seconds) = retry
        && let Ok(value) = HeaderValue::from_str(&seconds.max(1).to_string())
    {
        response.headers_mut().insert(header::RETRY_AFTER, value);
    }
    response
}

#[derive(Clone)]
enum Upstream {
    Answer(Answer),
    /// Not asked: DING asked to wait, or the budget is spent.
    Busy(u64),
    /// Not asked: the stop was asked for within the last minute.
    Throttled(u64),
    Failed(String, u64),
}

impl Server {
    fn note_failure(&self, endpoint: Endpoint, message: &str) {
        let mut counters = lock(&self.counters);
        counters.upstream_failures += 1;
        if endpoint == Endpoint::Swu {
            counters.swu_last_error = Some(message.to_owned());
            counters.swu_last_error_at = Some(Utc::now());
        } else {
            counters.last_error = Some(message.to_owned());
            counters.last_error_at = Some(Utc::now());
        }
    }

    fn cache(&self, endpoint: Endpoint) -> &Mutex<Cache> {
        match endpoint {
            Endpoint::Departures => &self.departures,
            Endpoint::Stops => &self.stops,
            Endpoint::Swu => &self.swu,
        }
    }

    /// The request budget and backoff of the source that answers `endpoint`.
    fn budget(&self, endpoint: Endpoint) -> &Budget {
        match endpoint {
            Endpoint::Swu => &self.swu_budget,
            _ => &self.ding_budget,
        }
    }

    /// Joins an existing request for the same key or starts a bounded upstream request.
    /// The shared task completes even if one viewer disconnects.
    // Errors are only the small `Busy` and `Throttled` variants.
    #[allow(clippy::result_large_err)]
    fn start_request(
        self: &Arc<Self>,
        endpoint: Endpoint,
        key: String,
        query: &[(&str, &str)],
    ) -> Result<watch::Receiver<Option<Upstream>>, Upstream> {
        let mut pending = lock(&self.pending);
        let key = (endpoint, key);
        if let Some(receiver) = pending.get(&key) {
            return Ok(receiver.clone());
        }
        let now = Instant::now();
        if let Some(until) = *lock(&self.budget(endpoint).backoff_until)
            && until > now
        {
            return Err(Upstream::Busy((until - now).as_secs() + 1));
        }
        // Departure keys are `<lang>:<stop>`; the floor is per stop and
        // source. SWU keys are the stop.
        let stop = match endpoint {
            Endpoint::Departures => Some(
                key.1
                    .split_once(':')
                    .map_or(key.1.clone(), |(_, stop)| stop.to_owned()),
            ),
            Endpoint::Swu => Some(format!("swu {}", key.1)),
            Endpoint::Stops => None,
        };
        let stop = stop.as_deref();
        if let Some(stop) = stop
            && let Some(last) = lock(&self.asked).get(stop)
            && let Some(left) = STOP_FLOOR.checked_sub(now.saturating_duration_since(*last))
            && !left.is_zero()
        {
            lock(&self.counters).throttled += 1;
            return Err(Upstream::Throttled(left.as_secs() + 1));
        }
        let permit = self
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| Upstream::Busy(1))?;
        if !lock(&self.budget(endpoint).bucket).take(
            UPSTREAM_PER_MINUTE,
            UPSTREAM_PER_MINUTE / 60.0,
            now,
        ) {
            return Err(Upstream::Busy(2));
        }
        if let Some(stop) = stop {
            let mut asked = lock(&self.asked);
            if asked.len() >= CACHE_ENTRIES {
                asked.retain(|_, at| now.saturating_duration_since(*at) < STOP_FLOOR);
            }
            asked.insert(stop.to_owned(), now);
        }
        let query: Vec<_> = query
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        let server = self.clone();
        let (sender, receiver) = watch::channel(None);
        pending.insert(key.clone(), receiver.clone());
        tokio::spawn(async move {
            let url = match endpoint {
                Endpoint::Departures => server.departures_url.as_str(),
                Endpoint::Stops => server.stops_url.as_str(),
                Endpoint::Swu => server.swu_url.as_deref().unwrap_or_default(),
            };
            let query: Vec<_> = query
                .iter()
                .map(|(name, value)| (name.as_str(), value.as_str()))
                .collect();
            let result = server.ask_with_fallback(endpoint, url, &query).await;
            if let Upstream::Answer(answer) = &result {
                lock(server.cache(endpoint)).insert(key.1.clone(), answer.clone());
            }
            sender.send_replace(Some(result));
            lock(&server.pending).remove(&key);
            drop(permit);
        });
        Ok(receiver)
    }

    async fn relay(
        self: &Arc<Self>,
        endpoint: Endpoint,
        key: String,
        query: &[(&str, &str)],
    ) -> Upstream {
        let mut receiver = match self.start_request(endpoint, key, query) {
            Ok(receiver) => receiver,
            Err(result) => return result,
        };
        match receiver.wait_for(Option::is_some).await {
            Ok(result) => result.as_ref().cloned().unwrap_or(Upstream::Busy(1)),
            Err(_) => Upstream::Busy(1),
        }
    }

    /// Asks DING, and the fallback server when DING fails or while it is
    /// known to be failing; the fallback's answers are not DING's health.
    async fn ask_with_fallback(
        &self,
        endpoint: Endpoint,
        url: &str,
        query: &[(&str, &str)],
    ) -> Upstream {
        let fallback = match (&self.fallback, endpoint) {
            (Some((departures, _)), Endpoint::Departures) => Some(departures.as_str()),
            (Some((_, stops)), Endpoint::Stops) => Some(stops.as_str()),
            _ => None,
        };
        let Some(fallback) = fallback else {
            return self.ask(endpoint, url, query, false).await;
        };
        let preferred =
            lock(&self.prefer_fallback_until).is_some_and(|until| until > Instant::now());
        if preferred {
            let backup = self.ask(endpoint, fallback, query, true).await;
            if matches!(backup, Upstream::Answer(_)) {
                lock(&self.counters).fallback_answers += 1;
                return backup;
            }
            return self.ask(endpoint, url, query, false).await;
        }
        let result = self.ask(endpoint, url, query, false).await;
        if !matches!(result, Upstream::Failed(..)) {
            return result;
        }
        let backup = self.ask(endpoint, fallback, query, true).await;
        if matches!(backup, Upstream::Answer(_)) {
            lock(&self.counters).fallback_answers += 1;
            *lock(&self.prefer_fallback_until) = Some(Instant::now() + FALLBACK_PREFERRED);
            return backup;
        }
        result
    }

    /// Measures an upstream attempt, encodes the answer, and records the relay backoff.
    /// With `fallback`, it is the fallback server that is asked: counted apart
    /// and no part of DING's health or backoff.
    async fn ask(
        &self,
        endpoint: Endpoint,
        url: &str,
        query: &[(&str, &str)],
        fallback: bool,
    ) -> Upstream {
        let started = Instant::now();
        let name = if fallback {
            "EFA-BW"
        } else {
            endpoint.source()
        };
        let result = self.fetch(name, url, query, feed::LIMIT).await;
        let elapsed = started.elapsed().as_millis() as u64;
        {
            let mut counters = lock(&self.counters);
            let counters = &mut *counters;
            counters.upstream_requests += 1;
            let (requests, failures) = match endpoint {
                _ if fallback => (
                    &mut counters.fallback_requests,
                    &mut counters.fallback_failures,
                ),
                Endpoint::Swu => (&mut counters.swu_requests, &mut counters.swu_failures),
                _ => (&mut counters.ding_requests, &mut counters.ding_failures),
            };
            *requests += 1;
            if result.is_err() {
                *failures += 1;
            }
            if endpoint == Endpoint::Swu {
                counters.swu_last_ms = Some(elapsed);
                counters.swu_last_at = Some(Utc::now());
            } else {
                counters.last_upstream_ms = Some(elapsed);
                counters.last_upstream_at = Some(Utc::now());
            }
        }
        if !fallback {
            lock(&self.usage).upstream(endpoint.source(), result.is_ok(), elapsed);
        }
        if result.is_err() && !fallback {
            lock(&self.sources).record(endpoint, &result, Utc::now());
        }
        match result {
            Ok(plain) => {
                let fetched_at = Utc::now();
                // Parsed once, off the async threads, for the lifetimes and
                // the source health.
                match tokio::task::spawn_blocking(move || {
                    let payload = (endpoint != Endpoint::Stops)
                        .then(|| serde_json::from_slice::<serde_json::Value>(&plain).ok())
                        .flatten();
                    let (fresh_for, keep_for) = endpoint.lifetimes(payload.as_ref(), fetched_at);
                    let answer = Answer {
                        at: Instant::now(),
                        fetched_at,
                        gzip: gzip(&plain),
                        plain,
                        fresh_for,
                        keep_for,
                    };
                    (answer, payload)
                })
                .await
                {
                    // An answer without a departure list is no answer.
                    Ok((_, payload))
                        if endpoint == Endpoint::Departures
                            && !payload
                                .as_ref()
                                .is_some_and(|payload| payload["stopEvents"].is_array()) =>
                    {
                        let message = format!("{name} answer was not a departure list");
                        if !fallback {
                            lock(&self.sources).record_failure(Utc::now(), &message);
                            self.note_failure(endpoint, &message);
                        }
                        Upstream::Failed(message, 30)
                    }
                    Ok((answer, payload)) => {
                        if !fallback {
                            lock(&self.sources).record_answer(
                                endpoint,
                                payload.as_ref(),
                                Utc::now(),
                            );
                        }
                        Upstream::Answer(answer)
                    }
                    Err(_) => Upstream::Failed(
                        format!("Could not encode {} response", endpoint.source()),
                        30,
                    ),
                }
            }
            Err((message, retry)) => {
                let deadline = {
                    let mut until = lock(&self.budget(endpoint).backoff_until);
                    if let Some(retry) = retry.filter(|_| !fallback) {
                        *until = (*until).max(Some(Instant::now() + retry));
                    }
                    *until
                };
                let wait = deadline
                    .and_then(|until| until.checked_duration_since(Instant::now()))
                    .map_or(30, |left| left.as_secs() + 1);
                if !fallback {
                    self.note_failure(endpoint, &message);
                }
                Upstream::Failed(message, wait)
            }
        }
    }

    /// Reads a successful JSON response from `source` within `limit` bytes.
    async fn fetch(
        &self,
        source: &str,
        url: &str,
        query: &[(&str, &str)],
        limit: u64,
    ) -> Result<Bytes, (String, Option<Duration>)> {
        let mut response = self
            .client
            .get(url)
            .query(query)
            .send()
            .await
            .map_err(|error| {
                let message = if error.is_timeout() {
                    format!("{source} request timed out")
                } else {
                    format!("{source} connection failed")
                };
                (message, None)
            })?;
        let status = response.status();
        if !status.is_success() {
            let retry = response
                .headers()
                .get(header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| feed::retry_after(value, SystemTime::now()))
                .map(|delay| delay.min(Duration::from_secs(3600)))
                .or((status == StatusCode::TOO_MANY_REQUESTS).then_some(Duration::from_secs(60)));
            return Err((format!("{source} answered HTTP {}", status.as_u16()), retry));
        }
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| (format!("{source} answer broke off"), None))?
        {
            if (body.len() + chunk.len()) as u64 > limit {
                return Err((format!("{source} answer too large"), None));
            }
            body.extend_from_slice(&chunk);
        }
        if serde_json::from_slice::<serde::de::IgnoredAny>(&body).is_err() {
            return Err((format!("{source} answered without JSON"), None));
        }
        Ok(body.into())
    }
}

async fn security(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    for (name, value) in SECURITY_HEADERS {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}

fn listen_address() -> Result<SocketAddr> {
    env::var("PUBLIC_WEB_LISTEN")
        .unwrap_or_else(|_| "127.0.0.1:8090".into())
        .parse()
        .context("PUBLIC_WEB_LISTEN must be ADDRESS:PORT, for example 0.0.0.0:8090")
}

/// `--health`: asks this service's own `/health` endpoint.
fn self_check() -> Result<()> {
    let mut address = listen_address()?;
    if address.ip().is_unspecified() {
        address.set_ip(match address {
            SocketAddr::V4(_) => std::net::Ipv4Addr::LOCALHOST.into(),
            SocketAddr::V6(_) => std::net::Ipv6Addr::LOCALHOST.into(),
        });
    }
    let timeout = Duration::from_secs(5);
    let mut stream = TcpStream::connect_timeout(&address, timeout)
        .with_context(|| format!("cannot connect to {address}"))?;
    stream.set_read_timeout(Some(timeout))?;
    stream.write_all(b"GET /health HTTP/1.0\r\nHost: localhost\r\n\r\n")?;
    let mut reply = String::new();
    stream.take(4096).read_to_string(&mut reply)?;
    anyhow::ensure!(
        reply.starts_with("HTTP/1.1 200") || reply.starts_with("HTTP/1.0 200"),
        "unexpected answer: {}",
        reply.lines().next().unwrap_or("none")
    );
    Ok(())
}

fn client(https_only: bool) -> Result<reqwest::Client> {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    Ok(reqwest::Client::builder()
        .user_agent(concat!(
            env!("CARGO_PKG_NAME"),
            "-public-web/",
            env!("CARGO_PKG_VERSION")
        ))
        .timeout(Duration::from_secs(15))
        .connect_timeout(Duration::from_secs(8))
        .https_only(https_only)
        .redirect(reqwest::redirect::Policy::limited(3))
        .build()?)
}

fn proxy() -> Result<Proxy> {
    let mode = env::var("PUBLIC_WEB_PROXY").unwrap_or_default();
    let setting = env::var("PUBLIC_WEB_TRUSTED_PROXIES").unwrap_or_default();
    parse_proxy(&mode, &setting)
}

/// Selects the trusted forwarding header and validates the immediate peer addresses.
fn parse_proxy(mode: &str, setting: &str) -> Result<Proxy> {
    let header = match mode.trim() {
        "" | "direct" => {
            return Ok(Proxy {
                peers: Vec::new(),
                header: "x-forwarded-for",
            });
        }
        "cloudflare" => "cf-connecting-ip",
        "forwarded" => "x-forwarded-for",
        other => bail!("PUBLIC_WEB_PROXY must be direct, cloudflare or forwarded, got {other:?}"),
    };
    let mut peers = Vec::new();
    for address in setting
        .split(',')
        .map(str::trim)
        .filter(|address| !address.is_empty())
    {
        peers.push(
            address
                .parse::<IpAddr>()
                .context("invalid PUBLIC_WEB_TRUSTED_PROXIES address")?
                .to_canonical(),
        );
    }
    if peers.is_empty() {
        bail!("proxy mode requires PUBLIC_WEB_TRUSTED_PROXIES");
    }
    Ok(Proxy { peers, header })
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    if health::requested() {
        match self_check() {
            Ok(()) => {
                println!(r#"{{"state":"healthy","reason":"ok"}}"#);
                std::process::exit(0)
            }
            Err(error) => {
                eprintln!(
                    r#"{{"state":"unhealthy","reason":{:?}}}"#,
                    format!("{error:#}")
                );
                std::process::exit(1)
            }
        }
    }
    if ding_departures::print_version()? {
        return Ok(());
    }
    let listen = listen_address()?;
    let root = env::var_os("PUBLIC_WEB_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| "/app".into());
    let assets = load_assets(&root)?;
    // For tests: another DING base, such as a local stand-in.
    let base = env::var("PUBLIC_WEB_DING_BASE").unwrap_or_default();
    let (departures_url, stops_url) = if base.is_empty() {
        (feed::DEPARTURES_URL.to_owned(), feed::STOPS_URL.to_owned())
    } else {
        let base = base.trim_end_matches('/');
        (
            format!("{base}/XML_DM_REQUEST"),
            format!("{base}/XML_STOPFINDER_REQUEST"),
        )
    };
    // The fallback: EFA-BW, another base for tests, or `off`.
    let fallback = match env::var("PUBLIC_WEB_FALLBACK_BASE")
        .unwrap_or_default()
        .trim()
    {
        "off" => None,
        "" => Some(feed::BW_BASE.to_owned()),
        base => Some(base.trim_end_matches('/').to_owned()),
    }
    .map(|base| {
        (
            format!("{base}/XML_DM_REQUEST"),
            format!("{base}/XML_STOPFINDER_REQUEST"),
        )
    });
    // Usage data and logs: a writable directory, or memory only.
    let data = env::var("PUBLIC_WEB_DATA").unwrap_or_else(|_| "/data".into());
    let data =
        (!data.trim().is_empty() && data.trim() != "off").then(|| PathBuf::from(data.trim()));
    let usage = ding_departures::usage::Usage::open(data.as_deref(), Utc::now());
    if usage.persistent() {
        eprintln!(
            "Usage log and client counts in {}",
            data.as_deref().unwrap_or(Path::new("")).display()
        );
    } else {
        eprintln!("Usage kept in memory only: no writable PUBLIC_WEB_DATA directory");
    }
    let metrics_every = env::var("PUBLIC_WEB_METRICS_SECONDS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(900)
        .clamp(10, 86_400);
    let probe_every = env::var("PUBLIC_WEB_PROBE_SECONDS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(300)
        .clamp(10, 3600);
    // SWU: its public address, another base for tests, or `off`.
    let swu_base = env::var("PUBLIC_WEB_SWU_BASE").unwrap_or_default();
    let swu_base = match swu_base.trim() {
        "off" => None,
        "" => Some(feed::swu::BASE_URL.to_owned()),
        base => Some(base.trim_end_matches('/').to_owned()),
    };
    let now = Instant::now();
    let server = Arc::new(Server {
        assets,
        client: client(departures_url.starts_with("https://"))?,
        departures_url,
        stops_url,
        fallback,
        prefer_fallback_until: Mutex::default(),
        swu_url: swu_base
            .as_ref()
            .map(|base| format!("{base}{}", feed::swu::DEPARTURES_PATH)),
        swu_stops_url: swu_base
            .as_ref()
            .map(|base| format!("{base}{}", feed::swu::STOPS_PATH)),
        swu_index: Mutex::default(),
        swu_fleet_url: swu_base.map(|base| format!("{base}{}", feed::swu::VEHICLES_PATH)),
        swu_fleet: Mutex::default(),
        swu: Mutex::default(),
        swu_budget: Budget::new(UPSTREAM_PER_MINUTE, now),
        proxy: proxy()?,
        departures: Mutex::default(),
        stops: Mutex::default(),
        clients: Mutex::default(),
        ding_budget: Budget::new(UPSTREAM_PER_MINUTE, now),
        slots: Arc::new(Semaphore::new(UPSTREAM_PARALLEL)),
        pending: Mutex::default(),
        asked: Mutex::default(),
        counters: Mutex::default(),
        usage: Mutex::new(usage),
        sources: Mutex::default(),
        started_at: Utc::now(),
        started: now,
        timetable: Timetable::from_env(data.as_deref()),
    });
    let weak = Arc::downgrade(&server);
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(30)).await;
            let Some(server) = weak.upgrade() else { break };
            lock(&server.departures).prune();
            lock(&server.stops).prune();
            lock(&server.swu).prune();
        }
    });
    tokio::spawn(refresh_swu_index(Arc::downgrade(&server)));
    tokio::spawn(refresh_swu_fleet(Arc::downgrade(&server)));
    if server.timetable.is_some() {
        tokio::spawn(refresh_timetable(Arc::downgrade(&server)));
    }
    tokio::spawn(check_sources(Arc::downgrade(&server), probe_every));
    let weak = Arc::downgrade(&server);
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(metrics_every)).await;
            let Some(server) = weak.upgrade() else { break };
            let line = lock(&server.usage).roll(Utc::now());
            eprintln!("metrics {line}");
        }
    });
    let relay = Router::new()
        .route("/departures", get(departures))
        .route("/swu", get(swu))
        .route("/swu/vehicles", get(swu_vehicles))
        .route("/stops", get(stops))
        .route("/timetable", get(timetable))
        .route("/status", get(status))
        .layer(middleware::from_fn_with_state(server.clone(), api_limit))
        .layer(middleware::from_fn_with_state(server.clone(), access));
    let api = relay
        .clone()
        .route("/health", get(|| async { "ok" }))
        .layer(middleware::from_fn(ding_departures::http_api::v1));
    let app = Router::new()
        .nest("/api", relay)
        .nest(ding_departures::API_V1, api)
        .route("/health", get(|| async { "ok" }))
        .fallback(get(asset))
        .layer(middleware::from_fn(security))
        .with_state(server.clone());
    let socket = tokio::net::TcpListener::bind(listen)
        .await
        .with_context(|| format!("cannot listen on {listen}"))?;
    eprintln!(
        "Public web app listening on {} ({} files from {})",
        socket.local_addr().unwrap_or(listen),
        server.assets.len(),
        root.display()
    );
    axum::serve(
        socket,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await?;
    Ok(())
}

#[cfg(test)]
#[path = "public_web/tests.rs"]
mod tests;

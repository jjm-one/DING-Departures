// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! The public web app: serves the installable app (WebAssembly; it draws the
//! board and keeps its settings in the browser) and relays two DING requests
//! for it, the stop finder (`/api/stops`) and the departure monitor
//! (`/api/departures`), because DING does not allow browsers to ask
//! directly. Answers are passed on unchanged, cached per stop and query,
//! and limited per client and in total.

use anyhow::{Context, Result, bail};
use axum::{
    Router,
    body::Bytes,
    extract::{ConnectInfo, Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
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

use tokio::sync::{Semaphore, watch};

/// DING is asked for one stop at most this often, whatever the language.
const STOP_FLOOR: Duration = Duration::from_secs(60);
/// Departure answers stay fresh for a tier chosen by the stop's next
/// departure (see `departures_ttl`); older ones are still served for this
/// long while DING cannot be asked.
const DEPARTURES_GRACE: Duration = Duration::from_secs(600);
/// Stop finder answers rarely change.
const STOPS_FRESH: Duration = Duration::from_secs(3600);
const CACHE_ENTRIES: usize = 512;
const CACHE_BYTES: usize = 16 * 1024 * 1024; // Per endpoint, plain and gzip combined.
/// Requests to DING at once, and per minute in total.
const UPSTREAM_PARALLEL: usize = 4;
const UPSTREAM_PER_MINUTE: f64 = 90.0;
/// API requests per client: a burst, then one per second.
const CLIENT_BURST: f64 = 30.0;
const CLIENT_PER_SECOND: f64 = 1.0;
const CLIENTS_TRACKED: usize = 10_000;

const SECURITY_HEADERS: [(&str, &str); 6] = [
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

/// A DING answer, as received and gzipped.
#[derive(Clone)]
struct Answer {
    at: Instant,
    fetched_at: DateTime<Utc>,
    plain: Bytes,
    gzip: Bytes,
    /// Served without asking DING for this long.
    fresh_for: Duration,
    /// Kept as a fallback for this long.
    keep_for: Duration,
}

impl Answer {
    fn fresh(&self) -> bool {
        self.at.elapsed() < self.fresh_for
    }

    fn kept(&self) -> bool {
        self.at.elapsed() < self.keep_for
    }

    /// Seconds until the answer goes stale: when a viewer should ask again.
    fn refresh_after(&self) -> u64 {
        self.fresh_for
            .saturating_sub(self.at.elapsed())
            .as_secs()
            .max(1)
    }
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
    /// Freshness and fallback lifetime of an answer.
    fn lifetimes(self, plain: &[u8], now: DateTime<Utc>) -> (Duration, Duration) {
        match self {
            Self::Departures => {
                let next = serde_json::from_slice::<serde_json::Value>(plain)
                    .ok()
                    .and_then(|payload| feed::next_departure(&payload, now))
                    .map(|at| at - now);
                let fresh = departures_ttl(next);
                (fresh, fresh + DEPARTURES_GRACE)
            }
            Self::Stops => (STOPS_FRESH, STOPS_FRESH),
            Self::Swu => {
                let next = serde_json::from_slice::<serde_json::Value>(plain)
                    .ok()
                    .and_then(|payload| feed::swu::next_departure(&payload, now))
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

#[derive(Default)]
struct Cache {
    entries: HashMap<String, Answer>,
    bytes: usize,
}

impl Cache {
    /// Expires cache entries and releases their plain and gzip byte budget.
    fn prune(&mut self) {
        self.entries.retain(|_, answer| {
            let keep = answer.kept();
            if !keep {
                self.bytes -= answer.plain.len() + answer.gzip.len();
            }
            keep
        });
    }

    /// Evicts the oldest entries as needed to fit the cache byte and entry limits.
    fn insert(&mut self, key: String, answer: Answer) {
        self.prune();
        let size = answer.plain.len() + answer.gzip.len();
        if size > CACHE_BYTES {
            return;
        }
        if let Some(old) = self.entries.remove(&key) {
            self.bytes -= old.plain.len() + old.gzip.len();
        }
        while self.bytes + size > CACHE_BYTES || self.entries.len() >= CACHE_ENTRIES {
            let Some(key) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.at)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            if let Some(old) = self.entries.remove(&key) {
                self.bytes -= old.plain.len() + old.gzip.len();
            }
        }
        self.bytes += size;
        self.entries.insert(key, answer);
    }
}

type Pending = HashMap<(Endpoint, String), watch::Receiver<Option<Upstream>>>;

/// A token bucket.
#[derive(Clone, Copy)]
struct Bucket {
    tokens: f64,
    at: Instant,
}

impl Bucket {
    fn full(capacity: f64, now: Instant) -> Self {
        Self {
            tokens: capacity,
            at: now,
        }
    }

    fn take(&mut self, capacity: f64, per_second: f64, now: Instant) -> bool {
        let elapsed = now.saturating_duration_since(self.at).as_secs_f64();
        self.tokens = (self.tokens + elapsed * per_second).min(capacity);
        self.at = now;
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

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
    /// SWU's departures address; `None` with SWU turned off.
    swu_url: Option<String>,
    /// SWU's stop list address.
    swu_stops_url: Option<String>,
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
    upstream: Mutex<Bucket>,
    backoff_until: Mutex<Option<Instant>>,
    /// SWU's own budget and wait, apart from DING's.
    swu_upstream: Mutex<Bucket>,
    swu_backoff_until: Mutex<Option<Instant>>,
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
                let rows = serde_json::from_slice::<serde_json::Value>(body)
                    .ok()
                    .and_then(|payload| {
                        payload["StopPassage"]["DepartureData"]
                            .as_array()
                            .map(Vec::len)
                    })
                    .unwrap_or(0);
                self.health.swu_answer(rows, now);
            }
            (_, Ok(_)) => self.health.ding.success(now),
            (_, Err((message, _))) => self.health.ding.failure(now, message),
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

    fn backoff(&self, endpoint: Endpoint) -> &Mutex<Option<Instant>> {
        match endpoint {
            Endpoint::Swu => &self.swu_backoff_until,
            _ => &self.backoff_until,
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
        if let Some(until) = *lock(self.backoff(endpoint))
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
        let budget = match endpoint {
            Endpoint::Swu => &self.swu_upstream,
            _ => &self.upstream,
        };
        if !lock(budget).take(UPSTREAM_PER_MINUTE, UPSTREAM_PER_MINUTE / 60.0, now) {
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
            let result = server.ask(endpoint, url, &query).await;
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

    /// Measures an upstream attempt, encodes the answer, and records the relay backoff.
    async fn ask(&self, endpoint: Endpoint, url: &str, query: &[(&str, &str)]) -> Upstream {
        let started = Instant::now();
        let result = self.fetch(endpoint.source(), url, query, feed::LIMIT).await;
        let elapsed = started.elapsed().as_millis() as u64;
        {
            let mut counters = lock(&self.counters);
            let counters = &mut *counters;
            counters.upstream_requests += 1;
            let (requests, failures) = match endpoint {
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
        lock(&self.usage).upstream(endpoint.source(), result.is_ok(), elapsed);
        lock(&self.sources).record(endpoint, &result, Utc::now());
        match result {
            Ok(plain) => {
                let fetched_at = Utc::now();
                match tokio::task::spawn_blocking(move || {
                    let (fresh_for, keep_for) = endpoint.lifetimes(&plain, fetched_at);
                    Answer {
                        at: Instant::now(),
                        fetched_at,
                        gzip: gzip(&plain),
                        plain,
                        fresh_for,
                        keep_for,
                    }
                })
                .await
                {
                    Ok(answer) => Upstream::Answer(answer),
                    Err(_) => Upstream::Failed(
                        format!("Could not encode {} response", endpoint.source()),
                        30,
                    ),
                }
            }
            Err((message, retry)) => {
                let deadline = {
                    let mut until = lock(self.backoff(endpoint));
                    if let Some(retry) = retry {
                        *until = (*until).max(Some(Instant::now() + retry));
                    }
                    *until
                };
                let wait = deadline
                    .and_then(|until| until.checked_duration_since(Instant::now()))
                    .map_or(30, |left| left.as_secs() + 1);
                self.note_failure(endpoint, &message);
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

#[derive(Deserialize)]
struct StopQuery {
    stop: Option<String>,
    /// `de` (the default) or `en`: the language DING is asked for.
    lang: Option<String>,
}

/// The language a request asks for: `en`, or `de` for anything else.
fn language(lang: Option<&str>) -> Language {
    match lang {
        Some("en") => Language::En,
        _ => Language::De,
    }
}

/// Whether `id` looks like a DING stop ID (`de:08421:1202`).
fn valid_stop(id: &str) -> bool {
    (3..=80).contains(&id.len())
        && id.contains(':')
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b":_-".contains(&byte))
}

/// Returns a fresh departure answer or tries the relay with stale data as fallback.
async fn departures(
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
async fn swu(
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
async fn check_sources(server: std::sync::Weak<Server>, every: u64) {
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
async fn refresh_swu_index(server: std::sync::Weak<Server>) {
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

#[derive(Deserialize)]
struct SearchQuery {
    q: Option<String>,
    /// `de` (the default) or `en`.
    lang: Option<String>,
}

/// Normalizes stop search input and shares results by language and query.
async fn stops(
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
fn usage_summary(usage: &ding_departures::usage::Usage) -> serde_json::Value {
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

async fn status(State(server): State<Arc<Server>>) -> Response {
    let counters = serde_json::to_value(&*lock(&server.counters)).unwrap_or_default();
    let left = |until: &Mutex<Option<Instant>>| {
        lock(until)
            .and_then(|until| until.checked_duration_since(Instant::now()))
            .map(|left| left.as_secs())
    };
    let backoff = left(&server.backoff_until);
    let swu_backoff = left(&server.swu_backoff_until);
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

// ---------------------------------------------------------------------------
// The offline timetable

/// Days of timetable a stop's answer covers, from yesterday.
const TIMETABLE_DAYS: i64 = 15;
/// Stop timetables kept in memory.
const TIMETABLE_STOPS: usize = 300;
/// How long a stop's timetable is served before it is read again: it
/// covers whole days, so a day's worth is fine.
const TIMETABLE_FRESH: Duration = Duration::from_secs(6 * 3600);

/// NVBW's GTFS archive on disk, checked daily, and the stop timetables
/// read from it when the app asks.
struct Timetable {
    url: String,
    archive: PathBuf,
    meta_path: PathBuf,
    state: Mutex<TimetableState>,
    /// One stop is read from the archive at a time: each read goes through
    /// all of it.
    reading: Semaphore,
}

/// What is known about the archive, kept next to it.
#[derive(Clone, Default, Deserialize, Serialize)]
struct TimetableMeta {
    etag: Option<String>,
    modified: Option<String>,
    checked_at: Option<DateTime<Utc>>,
    downloaded_at: Option<DateTime<Utc>>,
    bytes: Option<u64>,
}

#[derive(Default)]
struct TimetableState {
    meta: TimetableMeta,
    /// Whether an archive is on disk.
    available: bool,
    /// Counts archive changes, so answers read from an older one go.
    generation: u64,
    error: Option<String>,
    failures: u32,
    /// Stop answers: `None` when the stop is not in the timetable.
    stops: HashMap<String, (u64, Option<Answer>)>,
    reads: u64,
    last_read_ms: Option<u64>,
}

impl Timetable {
    fn from_env(data: Option<&Path>) -> Option<Self> {
        let url = env::var("PUBLIC_WEB_TIMETABLE").unwrap_or_default();
        let url = match url.trim() {
            "off" => return None,
            "" => ding_departures::timetable::GTFS_URL.to_owned(),
            url => url.to_owned(),
        };
        let directory = data?.join("timetable");
        if let Err(error) = fs::create_dir_all(&directory) {
            eprintln!(
                "Offline timetable off: cannot use {}: {error}",
                directory.display()
            );
            return None;
        }
        let archive = directory.join("gtfs.zip");
        let meta_path = directory.join("gtfs.json");
        let meta: TimetableMeta = fs::read(&meta_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let available = archive.is_file();
        Some(Self {
            url,
            archive,
            meta_path,
            state: Mutex::new(TimetableState {
                meta: if available {
                    meta
                } else {
                    TimetableMeta::default()
                },
                available,
                ..TimetableState::default()
            }),
            reading: Semaphore::new(1),
        })
    }

    fn report(&self) -> serde_json::Value {
        let state = lock(&self.state);
        serde_json::json!({
            "available": state.available,
            "checked_at": state.meta.checked_at,
            "downloaded_at": state.meta.downloaded_at,
            "bytes": state.meta.bytes,
            "error": state.error,
            "cached_stops": state.stops.len(),
            "reads": state.reads,
            "last_read_ms": state.last_read_ms,
        })
    }

    /// Asks NVBW for a newer archive; returns whether it changed.
    async fn update(&self) -> Result<bool> {
        let (etag, modified) = {
            let state = lock(&self.state);
            (state.meta.etag.clone(), state.meta.modified.clone())
        };
        let client = reqwest::Client::builder()
            .user_agent(concat!(
                env!("CARGO_PKG_NAME"),
                "-public-web/",
                env!("CARGO_PKG_VERSION")
            ))
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(30 * 60))
            .build()?;
        let mut request = client.get(&self.url);
        if let Some(etag) = &etag {
            request = request.header(header::IF_NONE_MATCH, etag);
        }
        if let Some(modified) = &modified {
            request = request.header(header::IF_MODIFIED_SINCE, modified);
        }
        let mut response = request.send().await.context("asking for the timetable")?;
        let now = Utc::now();
        if response.status() == StatusCode::NOT_MODIFIED && lock(&self.state).available {
            let meta = {
                let mut state = lock(&self.state);
                state.meta.checked_at = Some(now);
                state.meta.clone()
            };
            let _ = fs::write(&self.meta_path, serde_json::to_vec(&meta)?);
            return Ok(false);
        }
        let response_status = response.status();
        if !response_status.is_success() {
            bail!("timetable download answered {response_status}");
        }
        let header_text = |name| {
            response
                .headers()
                .get(name)
                .and_then(|value: &HeaderValue| value.to_str().ok())
                .map(str::to_owned)
        };
        let (etag, modified) = (
            header_text(header::ETAG),
            header_text(header::LAST_MODIFIED),
        );
        let download = self.archive.with_extension("download");
        let mut file = fs::File::create(&download)?;
        let mut bytes = 0u64;
        let written: Result<()> = async {
            while let Some(chunk) = response.chunk().await? {
                bytes += chunk.len() as u64;
                if bytes > ding_departures::timetable::ARCHIVE_LIMIT {
                    bail!("timetable archive larger than allowed");
                }
                file.write_all(&chunk)?;
            }
            file.sync_all()?;
            Ok(())
        }
        .await;
        drop(file);
        let checked = match written {
            Ok(()) => {
                let path = download.clone();
                tokio::task::spawn_blocking(move || -> Result<()> {
                    zip::ZipArchive::new(fs::File::open(path)?)
                        .context("the timetable is no zip archive")?;
                    Ok(())
                })
                .await
                .context("checking the timetable")
                .and_then(|checked| checked)
            }
            Err(error) => Err(error),
        };
        if let Err(error) = checked {
            let _ = fs::remove_file(&download);
            return Err(error);
        }
        // Readers hold the permit while they read the old archive.
        let _permit = self.reading.acquire().await?;
        fs::rename(&download, &self.archive)?;
        let meta = {
            let mut state = lock(&self.state);
            state.meta = TimetableMeta {
                etag,
                modified,
                checked_at: Some(now),
                downloaded_at: Some(now),
                bytes: Some(bytes),
            };
            state.available = true;
            state.generation += 1;
            state.stops.clear();
            state.meta.clone()
        };
        let _ = fs::write(&self.meta_path, serde_json::to_vec(&meta)?);
        Ok(true)
    }
}

/// Keeps the archive current: checked at start when older than a day, then
/// daily; failed checks are retried after 5, 10, 20 … minutes, up to an
/// hour.
async fn refresh_timetable(weak: std::sync::Weak<Server>) {
    const DAY: Duration = Duration::from_secs(24 * 3600);
    loop {
        let Some(server) = weak.upgrade() else { return };
        let Some(timetable) = server.timetable.as_ref() else {
            return;
        };
        let checked = lock(&timetable.state).meta.checked_at;
        let age = checked
            .and_then(|at| (Utc::now() - at).to_std().ok())
            .unwrap_or(DAY);
        let wait = if age >= DAY || !lock(&timetable.state).available {
            match timetable.update().await {
                Ok(changed) => {
                    let mut state = lock(&timetable.state);
                    state.error = None;
                    state.failures = 0;
                    eprintln!(
                        "Offline timetable {}",
                        if changed { "downloaded" } else { "unchanged" }
                    );
                    DAY
                }
                Err(error) => {
                    let mut state = lock(&timetable.state);
                    state.failures = state.failures.saturating_add(1);
                    state.error = Some(format!("{error:#}"));
                    eprintln!("Offline timetable: {error:#}");
                    Duration::from_secs(
                        (300u64 << state.failures.saturating_sub(1).min(4)).min(3600),
                    )
                }
            }
        } else {
            DAY - age
        };
        drop(server);
        // Woken at least hourly, so clock jumps are noticed.
        tokio::time::sleep(wait.min(Duration::from_secs(3600))).await;
    }
}

/// `/api/v1/timetable?stop=…`: a stop's timetable for the next two weeks,
/// for the app to show when neither DING nor this server answers.
async fn timetable(
    State(server): State<Arc<Server>>,
    Query(query): Query<StopQuery>,
    headers: HeaderMap,
) -> Response {
    let Some(stop) = query.stop.filter(|stop| valid_stop(stop)) else {
        return failure(StatusCode::BAD_REQUEST, "Invalid stop", None);
    };
    let Some(timetable) = server.timetable.as_ref() else {
        return failure(
            StatusCode::NOT_FOUND,
            "No offline timetable on this server",
            None,
        );
    };
    let cached = |timetable: &Timetable| {
        let state = lock(&timetable.state);
        if !state.available {
            return Err(());
        }
        Ok(state
            .stops
            .get(&stop)
            .filter(|(generation, answer)| {
                *generation == state.generation
                    && answer.as_ref().is_none_or(|answer| answer.fresh())
            })
            .map(|(_, answer)| answer.clone()))
    };
    let not_found = || failure(StatusCode::NOT_FOUND, "Stop not in the timetable", None);
    match cached(timetable) {
        Err(()) => {
            return failure(
                StatusCode::SERVICE_UNAVAILABLE,
                "The offline timetable is not loaded yet",
                Some(600),
            );
        }
        Ok(Some(Some(answer))) => {
            return json_answer(&answer, &headers, Outcome::Hit, answer.refresh_after());
        }
        Ok(Some(None)) => return not_found(),
        Ok(None) => {}
    }
    let Ok(_permit) = timetable.reading.acquire().await else {
        return failure(StatusCode::SERVICE_UNAVAILABLE, "Shutting down", Some(60));
    };
    // Another request may have read it meanwhile.
    match cached(timetable) {
        Ok(Some(Some(answer))) => {
            return json_answer(&answer, &headers, Outcome::Hit, answer.refresh_after());
        }
        Ok(Some(None)) => return not_found(),
        _ => {}
    }
    let generation = lock(&timetable.state).generation;
    let path = timetable.archive.clone();
    let id = stop.clone();
    let started = Instant::now();
    let read = tokio::task::spawn_blocking(move || {
        let file = std::io::BufReader::new(fs::File::open(path)?);
        let mut schedules =
            ding_departures::timetable::load_archive(file, std::slice::from_ref(&id))?;
        Ok::<_, anyhow::Error>(schedules.remove(&id))
    })
    .await;
    let elapsed = started.elapsed().as_millis() as u64;
    let schedule = match read {
        Ok(Ok(schedule)) => schedule,
        Ok(Err(error)) => {
            eprintln!("Offline timetable for {stop}: {error:#}");
            return failure(
                StatusCode::SERVICE_UNAVAILABLE,
                "Cannot read the offline timetable",
                Some(600),
            );
        }
        Err(error) => {
            eprintln!("Offline timetable for {stop}: {error}");
            return failure(
                StatusCode::SERVICE_UNAVAILABLE,
                "Cannot read the offline timetable",
                Some(600),
            );
        }
    };
    let now = Utc::now();
    let answer = schedule.map(|schedule| {
        let today = now.with_timezone(&chrono_tz::Europe::Berlin).date_naive();
        let from = today - chrono::TimeDelta::days(1);
        let to = from + chrono::TimeDelta::days(TIMETABLE_DAYS - 1);
        let body = serde_json::json!({
            "api_version": ding_departures::http_api::VERSION_V1,
            "stop": stop,
            "generated_at": now,
            "from": from,
            "to": to,
            "schedule": schedule.window(from, to),
        });
        let plain: Bytes = serde_json::to_vec(&body).unwrap_or_default().into();
        Answer {
            at: Instant::now(),
            fetched_at: now,
            gzip: gzip(&plain),
            plain,
            fresh_for: TIMETABLE_FRESH,
            keep_for: TIMETABLE_FRESH,
        }
    });
    {
        let mut state = lock(&timetable.state);
        state.reads += 1;
        state.last_read_ms = Some(elapsed);
        if state.generation == generation {
            if state.stops.len() >= TIMETABLE_STOPS
                && let Some(oldest) = state
                    .stops
                    .iter()
                    .min_by_key(|(_, (_, answer))| answer.as_ref().map(|answer| answer.at))
                    .map(|(key, _)| key.clone())
            {
                state.stops.remove(&oldest);
            }
            state
                .stops
                .insert(stop.clone(), (generation, answer.clone()));
        }
    }
    match answer {
        Some(answer) => json_answer(&answer, &headers, Outcome::Fetched, answer.refresh_after()),
        None => not_found(),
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
        swu_url: swu_base
            .as_ref()
            .map(|base| format!("{base}{}", feed::swu::DEPARTURES_PATH)),
        swu_stops_url: swu_base.map(|base| format!("{base}{}", feed::swu::STOPS_PATH)),
        swu_index: Mutex::default(),
        swu: Mutex::default(),
        swu_upstream: Mutex::new(Bucket::full(UPSTREAM_PER_MINUTE, now)),
        swu_backoff_until: Mutex::default(),
        proxy: proxy()?,
        departures: Mutex::default(),
        stops: Mutex::default(),
        clients: Mutex::default(),
        upstream: Mutex::new(Bucket::full(UPSTREAM_PER_MINUTE, now)),
        backoff_until: Mutex::default(),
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
mod tests {
    use super::*;

    #[test]
    fn proxy_modes_validate_their_trusted_peers() {
        assert!(parse_proxy("direct", "").unwrap().peers.is_empty());
        assert_eq!(
            parse_proxy("cloudflare", "127.0.0.1").unwrap().header,
            "cf-connecting-ip"
        );
        assert_eq!(
            parse_proxy("forwarded", "::1").unwrap().header,
            "x-forwarded-for"
        );
        assert!(parse_proxy("cloudflare", "").is_err());
        assert!(parse_proxy("forwarded", "proxy.example").is_err());
        assert!(parse_proxy("unknown", "").is_err());
    }

    #[test]
    fn cloudflare_address_is_accepted_only_from_configured_peer() {
        let proxy = Proxy {
            peers: vec!["127.0.0.1".parse().unwrap()],
            header: "cf-connecting-ip",
        };
        let trusted = "127.0.0.1:1234".parse::<SocketAddr>().unwrap();
        let other = "192.0.2.1:1234".parse::<SocketAddr>().unwrap();
        let visitor = "198.51.100.10".parse::<IpAddr>().unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(proxy.header, HeaderValue::from_static("198.51.100.10"));
        headers.insert("x-forwarded-for", HeaderValue::from_static("192.0.2.9"));
        assert_eq!(client_address(&proxy, trusted, &headers), visitor);
        assert_eq!(client_address(&proxy, other, &headers), other.ip());
        headers.append(proxy.header, HeaderValue::from_static("198.51.100.11"));
        assert_eq!(client_address(&proxy, trusted, &headers), trusted.ip());
    }

    #[test]
    fn cache_tracks_both_representations_and_expires_entries() {
        let mut cache = Cache::default();
        let now = Instant::now();
        let answer = Answer {
            at: now - Duration::from_secs(2),
            fetched_at: Utc::now(),
            plain: Bytes::from(vec![0; CACHE_BYTES / 3]),
            gzip: Bytes::from(vec![0; CACHE_BYTES / 4]),
            fresh_for: Duration::from_secs(60),
            keep_for: Duration::from_secs(600),
        };
        cache.insert("old".into(), answer.clone());
        cache.insert(
            "new".into(),
            Answer {
                at: now,
                ..answer.clone()
            },
        );
        assert!(!cache.entries.contains_key("old"));
        assert!(cache.entries.contains_key("new"));
        assert_eq!(cache.bytes, CACHE_BYTES / 3 + CACHE_BYTES / 4);
        cache.entries.get_mut("new").unwrap().keep_for = Duration::ZERO;
        cache.prune();
        assert!(cache.entries.is_empty());
        assert_eq!(cache.bytes, 0);
    }

    #[test]
    fn swu_without_live_data_pauses_and_recovers() {
        use ding_departures::monitor::State;
        let at = |minute: i64| {
            "2026-12-15T15:00:00Z".parse::<DateTime<Utc>>().unwrap()
                + chrono::TimeDelta::minutes(minute)
        };
        let empty = Ok(Bytes::from_static(
            br#"{"StopPassage":{"State":"no departures found"}}"#,
        ));
        let full = Ok(Bytes::from_static(
            br#"{"StopPassage":{"State":"ok","DepartureData":[{"RouteName":"2"}]}}"#,
        ));
        let mut sources = Sources::default();
        sources.record(Endpoint::Swu, &full, at(0));
        assert_eq!(sources.health.swu.state, State::Up);
        // Empty answers: a quiet stop for a while, then no live data.
        sources.record(Endpoint::Swu, &empty, at(1));
        sources.record(Endpoint::Swu, &empty, at(6));
        assert_eq!(sources.health.swu.state, State::Up);
        assert_eq!(sources.swu_pause(at(6)), None);
        sources.record(Endpoint::Swu, &empty, at(11));
        assert_eq!(sources.health.swu.state, State::NoLiveData);
        assert_eq!(sources.swu_pause(at(12)), Some(240));
        assert_eq!(sources.swu_pause(at(16)), None);
        // Departures again: up, no pause.
        sources.record(Endpoint::Swu, &full, at(16));
        assert_eq!(sources.health.swu.state, State::Up);
        assert_eq!(sources.health.swu.outages.len(), 1);
        // DING failures count for DING only.
        let failed: Result<Bytes, (String, Option<Duration>)> =
            Err(("DING request timed out".into(), None));
        for minute in 20..23 {
            sources.record(Endpoint::Departures, &failed, at(minute));
        }
        assert_eq!(sources.health.ding.state, State::Down);
        assert_eq!(sources.health.swu.state, State::Up);
    }

    #[test]
    fn departure_ttl_grows_when_nothing_leaves_soon() {
        let ttl =
            |minutes: i64| departures_ttl(Some(chrono::TimeDelta::minutes(minutes))).as_secs();
        assert_eq!(ttl(0), 60);
        assert_eq!(ttl(19), 60);
        // Capped so the stop is asked again once its departure is 20 min away.
        assert_eq!(ttl(21), 60);
        assert_eq!(ttl(23), 2 * 60);
        assert_eq!(ttl(30), 2 * 60);
        assert_eq!(ttl(45), 5 * 60);
        assert_eq!(ttl(60), 5 * 60);
        assert_eq!(ttl(90), 15 * 60);
        assert_eq!(ttl(30 * 60), 15 * 60);
        assert_eq!(departures_ttl(None).as_secs(), 15 * 60);
    }

    #[test]
    fn buckets_refill_over_time() {
        let start = Instant::now();
        let mut bucket = Bucket::full(2.0, start);
        assert!(bucket.take(2.0, 1.0, start));
        assert!(bucket.take(2.0, 1.0, start));
        assert!(!bucket.take(2.0, 1.0, start));
        assert!(bucket.take(2.0, 1.0, start + Duration::from_secs(1)));
        assert!(!bucket.take(2.0, 1.0, start + Duration::from_secs(1)));
    }

    #[test]
    fn gzip_is_only_sent_when_accepted() {
        let mut headers = HeaderMap::new();
        assert!(!accepts_gzip(&headers));
        headers.insert(
            header::ACCEPT_ENCODING,
            HeaderValue::from_static("br, gzip;q=0.8"),
        );
        assert!(accepts_gzip(&headers));
        headers.insert(
            header::ACCEPT_ENCODING,
            HeaderValue::from_static("gzip;q=0, br"),
        );
        assert!(!accepts_gzip(&headers));
    }

    #[test]
    fn stop_ids_are_checked() {
        assert!(valid_stop("de:08421:1202"));
        for id in ["", "1202", "de:08421:1202&x=1", "de:08421:12 02", "../etc"] {
            assert!(!valid_stop(id), "{id}");
        }
    }

    #[test]
    fn only_english_or_german_is_asked_for() {
        assert_eq!(language(Some("en")), Language::En);
        for lang in [None, Some("de"), Some("fr"), Some("en&x=1"), Some("")] {
            assert_eq!(language(lang), Language::De, "{lang:?}");
        }
    }
}

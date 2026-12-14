// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! Usage of the public app: distinct clients over time, a rotating access
//! log, and periodic metrics.
//!
//! Each browser sends a random ID it made itself (`X-Client-Id`). The relay
//! never stores or logs that ID: it keeps a salted 64-bit hash, so log lines
//! of one browser can be grouped, but nothing leads back to the browser,
//! and no IP addresses are kept. Hashes are forgotten after 31 days.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    hash::{BuildHasher, Hasher},
    io::Write,
    path::{Path, PathBuf},
};

/// Distinct clients are counted over these spans, in seconds.
pub const SPANS: [(&str, i64); 4] = [
    ("hour", 3600),
    ("day", 86_400),
    ("week", 7 * 86_400),
    ("month", 30 * 86_400),
];
/// Hashes not seen for this long are forgotten.
const FORGET_AFTER: i64 = 31 * 86_400;
/// At most this many hashes are kept; the oldest go first.
const MAX_CLIENTS: usize = 200_000;
/// A log file is rotated at this size …
const LOG_BYTES: u64 = 5 * 1024 * 1024;
/// … and this many older files are kept: at most 30 MiB per log.
const LOG_FILES: u32 = 5;

/// Whether `id` is a client ID as the app makes them: 32 hex digits.
pub fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// FNV-1a over the salt and the ID: stable across restarts and Rust
/// versions, unlike `std`'s hashers.
fn hash(salt: u64, id: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64 ^ salt;
    for byte in salt.to_le_bytes().iter().chain(id.as_bytes()) {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn random_salt() -> u64 {
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |time| time.as_nanos()),
    );
    hasher.write_u32(std::process::id());
    hasher.finish()
}

/// Requests per client in a window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct Spread {
    /// The busiest client's requests.
    pub max: u32,
    /// Requests per client, on average.
    pub mean: f64,
    /// Requests of the middle client.
    pub median: f64,
}

impl Spread {
    fn of(mut counts: Vec<u32>) -> Self {
        if counts.is_empty() {
            return Self::default();
        }
        counts.sort_unstable();
        let middle = counts.len() / 2;
        let median = if counts.len().is_multiple_of(2) {
            f64::from(counts[middle - 1] + counts[middle]) / 2.0
        } else {
            f64::from(counts[middle])
        };
        let sum: u64 = counts.iter().map(|count| u64::from(*count)).sum();
        Self {
            max: counts[counts.len() - 1],
            mean: (sum as f64 / counts.len() as f64 * 10.0).round() / 10.0,
            median,
        }
    }
}

/// What happened in one metrics window.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Window {
    /// Start of the window.
    pub started_at: Option<DateTime<Utc>>,
    /// End of the window, once it is over.
    pub ended_at: Option<DateTime<Utc>>,
    /// API requests.
    pub requests: u64,
    /// Requests for departures.
    pub departures: u64,
    /// Requests for SWU times.
    pub swu: u64,
    /// Stop searches.
    pub stops: u64,
    /// Requests for the server status.
    pub status: u64,
    /// Successful answers.
    pub ok: u64,
    /// Answers 400–499, rate limits included.
    pub client_errors: u64,
    /// Answers 500 and above.
    pub server_errors: u64,
    /// Requests refused for too many requests.
    pub rate_limited: u64,
    /// Answered from cache.
    pub cache_hits: u64,
    /// Answered with a new upstream answer.
    pub fetched: u64,
    /// Answered with an older answer.
    pub stale: u64,
    /// Requests without a client ID.
    pub anonymous: u64,
    /// Distinct clients in the window.
    pub clients: usize,
    /// Requests per client.
    pub per_client: Spread,
    /// Requests to DING.
    pub ding_requests: u64,
    /// Failed requests to DING.
    pub ding_failures: u64,
    /// Mean DING response time.
    pub ding_mean_ms: Option<u64>,
    /// Requests to SWU.
    pub swu_requests: u64,
    /// Failed requests to SWU.
    pub swu_failures: u64,
    /// Mean SWU response time.
    pub swu_mean_ms: Option<u64>,
    /// Mean time to answer an API request.
    pub mean_ms: Option<u64>,
    #[serde(skip)]
    per_client_counts: HashMap<u64, u32>,
    #[serde(skip)]
    total_ms: u64,
    #[serde(skip)]
    ding_ms: u64,
    #[serde(skip)]
    swu_ms: u64,
}

/// One API request, as the access log records it.
pub struct Request<'a> {
    /// Path and query.
    pub path: &'a str,
    /// HTTP status of the answer.
    pub status: u16,
    /// Time to answer.
    pub elapsed_ms: u64,
    /// `hit`, `fetched`, `stale`, or empty.
    pub cache: &'a str,
    /// The `X-Client-Id` header, if any.
    pub client: Option<&'a str>,
}

#[derive(Default, Deserialize, Serialize)]
struct Saved {
    salt: u64,
    /// Last visit (Unix seconds) by client hash.
    clients: HashMap<String, i64>,
}

/// A log file that rotates at `LOG_BYTES`, keeping `LOG_FILES` old ones.
struct Rotating {
    path: PathBuf,
    file: Option<File>,
    bytes: u64,
}

impl Rotating {
    fn open(path: PathBuf) -> Self {
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .ok();
        let bytes = file
            .as_ref()
            .and_then(|file| file.metadata().ok())
            .map_or(0, |meta| meta.len());
        Self { path, file, bytes }
    }

    fn write(&mut self, line: &str) {
        if self.bytes + line.len() as u64 + 1 > LOG_BYTES {
            self.rotate();
        }
        if let Some(file) = &mut self.file
            && writeln!(file, "{line}").is_ok()
        {
            self.bytes += line.len() as u64 + 1;
        }
    }

    fn rotate(&mut self) {
        self.file = None;
        let name = |n: u32| PathBuf::from(format!("{}.{n}", self.path.display()));
        let _ = fs::remove_file(name(LOG_FILES));
        for n in (1..LOG_FILES).rev() {
            let _ = fs::rename(name(n), name(n + 1));
        }
        let _ = fs::rename(&self.path, name(1));
        *self = Self::open(self.path.clone());
    }
}

/// Client counts, the current metrics window, and the logs.
pub struct Usage {
    salt: u64,
    /// Last visit (Unix seconds) by client hash.
    clients: HashMap<u64, i64>,
    window: Window,
    /// The last finished window, for the public diagnostics.
    pub last: Option<Window>,
    state: Option<PathBuf>,
    access: Option<Rotating>,
    metrics: Option<Rotating>,
}

impl Usage {
    /// Starts tracking. With `directory`, client hashes survive restarts in
    /// `usage.json`, and `access.log` and `metrics.log` are written there;
    /// without it, or if it cannot be written, everything stays in memory.
    pub fn open(directory: Option<&Path>, now: DateTime<Utc>) -> Self {
        let directory = directory
            .filter(|directory| fs::create_dir_all(directory).is_ok() && tempfile_probe(directory));
        let state = directory.map(|directory| directory.join("usage.json"));
        let saved: Saved = state
            .as_ref()
            .and_then(|path| fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let salt = if saved.salt == 0 {
            random_salt()
        } else {
            saved.salt
        };
        let clients = saved
            .clients
            .iter()
            .filter_map(|(key, seen)| Some((u64::from_str_radix(key, 16).ok()?, *seen)))
            .filter(|(_, seen)| now.timestamp() - seen < FORGET_AFTER)
            .collect();
        Self {
            salt,
            clients,
            window: Window {
                started_at: Some(now),
                ..Window::default()
            },
            last: None,
            state,
            access: directory.map(|directory| Rotating::open(directory.join("access.log"))),
            metrics: directory.map(|directory| Rotating::open(directory.join("metrics.log"))),
        }
    }

    /// Whether logs and client hashes are written to disk.
    pub fn persistent(&self) -> bool {
        self.state.is_some()
    }

    /// Records one API request and writes its access-log line.
    pub fn request(&mut self, request: &Request<'_>, now: DateTime<Utc>) {
        let window = &mut self.window;
        window.requests += 1;
        window.total_ms += request.elapsed_ms;
        let endpoint = request
            .path
            .split('?')
            .next()
            .unwrap_or_default()
            .rsplit('/')
            .next()
            .unwrap_or_default();
        match endpoint {
            "departures" => window.departures += 1,
            "swu" => window.swu += 1,
            "stops" => window.stops += 1,
            "status" => window.status += 1,
            _ => {}
        }
        match request.status {
            429 => {
                window.rate_limited += 1;
                window.client_errors += 1;
            }
            200..=399 => window.ok += 1,
            400..=499 => window.client_errors += 1,
            _ => window.server_errors += 1,
        }
        match request.cache {
            "hit" => window.cache_hits += 1,
            "fetched" => window.fetched += 1,
            "stale" => window.stale += 1,
            _ => {}
        }
        let client = request
            .client
            .filter(|id| valid_id(id))
            .map(|id| hash(self.salt, &id.to_ascii_lowercase()));
        match client {
            Some(client) => {
                *window.per_client_counts.entry(client).or_default() += 1;
                self.clients.insert(client, now.timestamp());
                if self.clients.len() > MAX_CLIENTS {
                    self.forget(now, true);
                }
            }
            None => window.anonymous += 1,
        }
        if let Some(log) = &mut self.access {
            log.write(&format!(
                "{} {} {} {}ms cache={} client={}",
                now.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                request.status,
                request.path,
                request.elapsed_ms,
                if request.cache.is_empty() {
                    "-"
                } else {
                    request.cache
                },
                client.map_or_else(|| "-".to_owned(), |client| format!("{:012x}", client >> 16)),
            ));
        }
    }

    /// Records one request to DING or SWU.
    pub fn upstream(&mut self, source: &str, ok: bool, elapsed_ms: u64) {
        let window = &mut self.window;
        let (requests, failures, total) = match source {
            "SWU" => (
                &mut window.swu_requests,
                &mut window.swu_failures,
                &mut window.swu_ms,
            ),
            _ => (
                &mut window.ding_requests,
                &mut window.ding_failures,
                &mut window.ding_ms,
            ),
        };
        *requests += 1;
        *total += elapsed_ms;
        if !ok {
            *failures += 1;
        }
    }

    /// Distinct clients seen within each of `SPANS`.
    pub fn distinct(&self, now: DateTime<Utc>) -> Vec<(&'static str, usize)> {
        SPANS
            .iter()
            .map(|(name, span)| {
                let since = now.timestamp() - span;
                (
                    *name,
                    self.clients.values().filter(|seen| **seen >= since).count(),
                )
            })
            .collect()
    }

    /// Ends the current window: logs its metrics with the distinct-client
    /// counts, keeps it for the diagnostics, saves the client hashes, and
    /// starts the next window.
    pub fn roll(&mut self, now: DateTime<Utc>) -> String {
        self.forget(now, false);
        let mut window = std::mem::replace(
            &mut self.window,
            Window {
                started_at: Some(now),
                ..Window::default()
            },
        );
        window.ended_at = Some(now);
        window.clients = window.per_client_counts.len();
        window.per_client = Spread::of(window.per_client_counts.values().copied().collect());
        let mean = |total: u64, count: u64| (count > 0).then(|| total / count);
        window.mean_ms = mean(window.total_ms, window.requests);
        window.ding_mean_ms = mean(window.ding_ms, window.ding_requests);
        window.swu_mean_ms = mean(window.swu_ms, window.swu_requests);
        let mut line = serde_json::to_value(&window).unwrap_or_default();
        line["distinct_clients"] = self
            .distinct(now)
            .into_iter()
            .map(|(name, count)| (name.to_owned(), count.into()))
            .collect::<serde_json::Map<_, _>>()
            .into();
        let line = line.to_string();
        if let Some(log) = &mut self.metrics {
            log.write(&line);
        }
        self.last = Some(window);
        self.save();
        line
    }

    /// Forgets hashes older than a month, and with `crowded` the oldest
    /// tenth beyond the cap.
    fn forget(&mut self, now: DateTime<Utc>, crowded: bool) {
        let oldest = now.timestamp() - FORGET_AFTER;
        self.clients.retain(|_, seen| *seen >= oldest);
        if crowded && self.clients.len() > MAX_CLIENTS {
            let mut seen: Vec<i64> = self.clients.values().copied().collect();
            seen.sort_unstable();
            let cut = seen[self.clients.len() - MAX_CLIENTS * 9 / 10];
            self.clients.retain(|_, last| *last > cut);
        }
    }

    fn save(&self) {
        let Some(path) = &self.state else { return };
        let saved = Saved {
            salt: self.salt,
            clients: self
                .clients
                .iter()
                .map(|(client, seen)| (format!("{client:016x}"), *seen))
                .collect(),
        };
        let temporary = path.with_extension("json.tmp");
        if let Ok(bytes) = serde_json::to_vec(&saved)
            && fs::write(&temporary, bytes).is_ok()
        {
            let _ = fs::rename(&temporary, path);
        }
    }
}

/// Whether files can be created in `directory`.
fn tempfile_probe(directory: &Path) -> bool {
    let probe = directory.join(".write-test");
    let writable = fs::write(&probe, b"").is_ok();
    let _ = fs::remove_file(&probe);
    writable
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "0123456789abcdef0123456789abcdef";
    const B: &str = "fedcba9876543210fedcba9876543210";

    fn request<'a>(
        path: &'a str,
        client: Option<&'a str>,
        status: u16,
        cache: &'a str,
    ) -> Request<'a> {
        Request {
            path,
            status,
            elapsed_ms: 10,
            cache,
            client,
        }
    }

    #[test]
    fn spreads() {
        assert_eq!(Spread::of(vec![]), Spread::default());
        let spread = Spread::of(vec![1, 9, 2]);
        assert_eq!((spread.max, spread.median), (9, 2.0));
        assert_eq!(spread.mean, 4.0);
        assert_eq!(Spread::of(vec![1, 2, 3, 4]).median, 2.5);
    }

    #[test]
    fn windows_count_requests_clients_and_upstreams() {
        let now: DateTime<Utc> = "2026-12-14T12:00:00Z".parse().unwrap();
        let mut usage = Usage::open(None, now);
        for _ in 0..3 {
            usage.request(
                &request("/api/v1/departures?stop=x", Some(A), 200, "hit"),
                now,
            );
        }
        usage.request(&request("/api/v1/swu?stop=x", Some(B), 200, "fetched"), now);
        usage.request(&request("/api/v1/stops?q=ab", None, 429, ""), now);
        usage.request(&request("/api/v1/status", Some("not-an-id"), 503, ""), now);
        usage.upstream("DING", true, 100);
        usage.upstream("DING", false, 300);
        usage.upstream("SWU", true, 50);
        let line: serde_json::Value = serde_json::from_str(&usage.roll(now)).unwrap();
        assert_eq!(line["requests"], 6);
        assert_eq!(line["departures"], 3);
        assert_eq!(line["swu"], 1);
        assert_eq!(line["rate_limited"], 1);
        assert_eq!(line["server_errors"], 1);
        assert_eq!(line["cache_hits"], 3);
        assert_eq!(line["anonymous"], 2);
        assert_eq!(line["clients"], 2);
        assert_eq!(line["per_client"]["max"], 3);
        assert_eq!(line["per_client"]["median"], 2.0);
        assert_eq!(line["ding_requests"], 2);
        assert_eq!(line["ding_failures"], 1);
        assert_eq!(line["ding_mean_ms"], 200);
        assert_eq!(line["swu_requests"], 1);
        assert_eq!(line["distinct_clients"]["hour"], 2);
        // The next window starts empty; distinct clients carry on.
        let next: serde_json::Value = serde_json::from_str(&usage.roll(now)).unwrap();
        assert_eq!(next["requests"], 0);
        assert_eq!(next["distinct_clients"]["month"], 2);
    }

    #[test]
    fn distinct_clients_by_span_and_forgetting() {
        let now: DateTime<Utc> = "2026-12-14T12:00:00Z".parse().unwrap();
        let mut usage = Usage::open(None, now);
        let days = |n: i64| now - chrono::TimeDelta::days(n);
        usage.request(&request("/api/v1/status", Some(A), 200, ""), days(40));
        usage.request(&request("/api/v1/status", Some(B), 200, ""), days(3));
        usage.request(
            &request(
                "/api/v1/status",
                Some("00000000000000000000000000000000"),
                200,
                "",
            ),
            now,
        );
        let counts: HashMap<_, _> = usage.distinct(now).into_iter().collect();
        assert_eq!(counts["hour"], 1);
        assert_eq!(counts["day"], 1);
        assert_eq!(counts["week"], 2);
        assert_eq!(counts["month"], 2);
        usage.roll(now);
        assert_eq!(usage.clients.len(), 2);
        // The same ID in another case is the same client.
        usage.request(
            &request("/api/v1/status", Some(&B.to_uppercase()), 200, ""),
            now,
        );
        assert_eq!(usage.clients.len(), 2);
    }

    #[test]
    fn logs_rotate_and_hashes_persist_without_ids() {
        let directory = std::env::temp_dir().join(format!("ding-usage-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        let now: DateTime<Utc> = "2026-12-14T12:00:00Z".parse().unwrap();
        let mut usage = Usage::open(Some(&directory), now);
        assert!(usage.persistent());
        usage.request(
            &request("/api/v1/departures?stop=x", Some(A), 200, "hit"),
            now,
        );
        usage.roll(now);
        let log = fs::read_to_string(directory.join("access.log")).unwrap();
        assert!(log.contains(" 200 /api/v1/departures?stop=x 10ms cache=hit client="));
        assert!(!log.contains(A));
        let saved = fs::read_to_string(directory.join("usage.json")).unwrap();
        assert!(!saved.contains(A));
        assert!(
            fs::read_to_string(directory.join("metrics.log"))
                .unwrap()
                .contains("\"requests\":1")
        );
        // A restart keeps the client and the salt.
        let mut again = Usage::open(Some(&directory), now);
        again.request(&request("/api/v1/status", Some(A), 200, ""), now);
        assert_eq!(again.distinct(now)[3].1, 1);
        // Rotation keeps the newest lines and a bounded number of files.
        let mut log = Rotating::open(directory.join("small.log"));
        let line = "x".repeat(1024 * 1024);
        for _ in 0..(LOG_FILES as usize + 3) * 5 {
            log.write(&line);
        }
        let files = fs::read_dir(&directory)
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("small.log"))
            .count();
        assert_eq!(files, LOG_FILES as usize + 1);
        let _ = fs::remove_dir_all(&directory);
    }
}

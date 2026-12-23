// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! Answer cache and token bucket of the public web server.

use axum::body::Bytes;
use chrono::{DateTime, Utc};
use std::sync::Mutex;
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

pub const CACHE_ENTRIES: usize = 512;
pub const CACHE_BYTES: usize = 16 * 1024 * 1024; // Per endpoint, plain and gzip combined.

/// A DING answer, as received and gzipped.
#[derive(Clone)]
pub struct Answer {
    pub at: Instant,
    pub fetched_at: DateTime<Utc>,
    pub plain: Bytes,
    pub gzip: Bytes,
    /// Served without asking DING for this long.
    pub fresh_for: Duration,
    /// Kept as a fallback for this long.
    pub keep_for: Duration,
}

impl Answer {
    pub fn fresh(&self) -> bool {
        self.at.elapsed() < self.fresh_for
    }

    pub fn kept(&self) -> bool {
        self.at.elapsed() < self.keep_for
    }

    /// Seconds until the answer goes stale: when a viewer should ask again.
    pub fn refresh_after(&self) -> u64 {
        self.fresh_for
            .saturating_sub(self.at.elapsed())
            .as_secs()
            .max(1)
    }
}

#[derive(Default)]
pub struct Cache {
    pub entries: HashMap<String, Answer>,
    pub bytes: usize,
}

impl Cache {
    /// Expires cache entries and releases their plain and gzip byte budget.
    pub fn prune(&mut self) {
        self.entries.retain(|_, answer| {
            let keep = answer.kept();
            if !keep {
                self.bytes -= answer.plain.len() + answer.gzip.len();
            }
            keep
        });
    }

    /// Evicts the oldest entries as needed to fit the cache byte and entry limits.
    pub fn insert(&mut self, key: String, answer: Answer) {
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

/// A token bucket.
#[derive(Clone, Copy)]
pub struct Bucket {
    pub tokens: f64,
    pub at: Instant,
}

impl Bucket {
    pub fn full(capacity: f64, now: Instant) -> Self {
        Self {
            tokens: capacity,
            at: now,
        }
    }

    pub fn take(&mut self, capacity: f64, per_second: f64, now: Instant) -> bool {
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

/// What one upstream source allows: a request budget per minute and, after
/// it throttled or failed, a time before which it is not asked again.
pub struct Budget {
    pub bucket: Mutex<Bucket>,
    pub backoff_until: Mutex<Option<Instant>>,
}

impl Budget {
    pub fn new(per_minute: f64, now: Instant) -> Self {
        Self {
            bucket: Mutex::new(Bucket::full(per_minute, now)),
            backoff_until: Mutex::default(),
        }
    }
}

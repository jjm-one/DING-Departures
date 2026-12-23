// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! Departures from DING, or from the EFA server of Baden-Württemberg
//! (EFA-BW) when DING does not give usable ones.
//!
//! Both run the same software on overlapping data, so the same request and
//! the same parser serve both. After [`DING_FAILS`] failures in a row the
//! fallback is asked first, and DING only every [`PROBE_EVERY`] to learn when
//! it is back.

use super::{BW_BASE, DING_BASE, Failure, Live, parse_from, request};
use crate::{
    config::{Language, Station},
    model::Time,
};
use reqwest::blocking::Client;
use std::time::{Duration, Instant};

/// Failures of DING in a row after which the fallback is asked first.
pub const DING_FAILS: u32 = 2;
/// How often DING is tried again while the fallback answers.
pub const PROBE_EVERY: Duration = Duration::from_secs(300);

/// A usable answer and where it came from.
pub struct Fetched {
    /// The parsed departures.
    pub live: Live,
    /// Whether the fallback server answered instead of DING.
    pub fallback: bool,
}

/// Which EFA server to ask, remembering how DING has been doing.
pub struct Failover {
    primary: String,
    fallback: Option<String>,
    failures: u32,
    probe_at: Option<Instant>,
}

impl Failover {
    /// DING with the fallback `DING_FALLBACK_BASE`: another EFA base address,
    /// `off` for none, EFA-BW if unset.
    pub fn from_env() -> Self {
        let fallback = std::env::var("DING_FALLBACK_BASE").unwrap_or_default();
        let fallback = match fallback.trim() {
            "off" => None,
            "" => Some(BW_BASE.to_owned()),
            base => Some(base.trim_end_matches('/').to_owned()),
        };
        Self::new(DING_BASE, fallback)
    }

    /// Asks `primary` and then `fallback`, both EFA base addresses.
    pub fn new(primary: &str, fallback: Option<String>) -> Self {
        Self {
            primary: primary.to_owned(),
            fallback,
            failures: 0,
            probe_at: None,
        }
    }

    /// Whether DING is currently skipped in favor of the fallback.
    pub fn using_fallback(&self) -> bool {
        self.fallback.is_some()
            && self.failures >= DING_FAILS
            && self.probe_at.is_some_and(|at| Instant::now() < at)
    }

    fn ask(
        client: &Client,
        base: &str,
        source: &str,
        station: &Station,
        language: Language,
        now: Time,
        keep_after: Time,
    ) -> Result<Live, Failure> {
        let payload = request(client, base, source, station, language).map_err(|mut failure| {
            failure.message = format!("{source}: {}", failure.message);
            failure
        })?;
        parse_from(&payload, station, now, keep_after)
            .map_err(|error| anyhow::anyhow!("{source}: {error}").into())
    }

    /// The departures of `station` from the server that answers usefully.
    /// The error is DING's, with the fallback's added.
    pub fn fetch(
        &mut self,
        client: &Client,
        station: &Station,
        language: Language,
        now: impl Fn() -> Time,
        keep_after: impl Fn(Time) -> Time,
    ) -> Result<Fetched, Failure> {
        let ask = |base: &str, source: &str| {
            let now = now();
            Self::ask(
                client,
                base,
                source,
                station,
                language,
                now,
                keep_after(now),
            )
        };
        let fallback = self.fallback.clone();
        let backup = |error: Failure| match &fallback {
            None => Err(error),
            Some(base) => ask(base, "EFA-BW")
                .map(|live| Fetched {
                    live,
                    fallback: true,
                })
                .map_err(|second| Failure {
                    message: format!("{}; {}", error.message, second.message),
                    ..error
                }),
        };
        let preferred = self.using_fallback();
        if preferred
            && let Some(base) = &fallback
            && let Ok(live) = ask(base, "EFA-BW")
        {
            return Ok(Fetched {
                live,
                fallback: true,
            });
        }
        match ask(&self.primary, "DING") {
            Ok(live) => {
                self.failures = 0;
                self.probe_at = None;
                Ok(Fetched {
                    live,
                    fallback: false,
                })
            }
            Err(error) => {
                self.failures = self.failures.saturating_add(1);
                self.probe_at = Some(Instant::now() + PROBE_EVERY);
                // Already asked, and failed, in the preferred case.
                if preferred { Err(error) } else { backup(error) }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        thread,
    };

    /// An EFA stand-in answering every request with `status` and `body`;
    /// counts the requests.
    fn server(status: &'static str, body: String) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let count = Arc::new(AtomicUsize::new(0));
        let seen = count.clone();
        thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                seen.fetch_add(1, Ordering::SeqCst);
                let mut request = [0u8; 2048];
                let _ = stream.read(&mut request);
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        (base, count)
    }

    fn good() -> String {
        std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/data/rapid_departures.json"
        ))
        .unwrap()
    }

    fn station() -> Station {
        crate::config::Settings::parse(
            br#"{"schema":"ding-departures.stations","version":2,"stations":[{"id":"de:08421:1350"}]}"#,
        )
        .unwrap()
        .stations
        .remove(0)
    }

    fn fetch(failover: &mut Failover) -> Result<Fetched, Failure> {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let at: Time = "2026-12-22T23:00:00Z".parse().unwrap();
        failover.fetch(&Client::new(), &station(), Language::De, || at, |now| now)
    }

    #[test]
    fn ding_answers_first_and_the_fallback_is_left_alone() {
        let (ding, asked) = server("200 OK", good());
        let (backup, backup_asked) = server("200 OK", good());
        let mut failover = Failover::new(&ding, Some(backup));
        assert!(!fetch(&mut failover).unwrap().fallback);
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        assert_eq!(backup_asked.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn the_fallback_answers_when_ding_fails_or_gives_nonsense() {
        for (status, body) in [
            ("503 Service Unavailable", "{}".to_owned()),
            ("200 OK", "{}".into()),
        ] {
            let (ding, _) = server(status, body);
            let (backup, backup_asked) = server("200 OK", good());
            let mut failover = Failover::new(&ding, Some(backup));
            let fetched = fetch(&mut failover).unwrap();
            assert!(fetched.fallback);
            assert!(!fetched.live.departures.is_empty());
            assert_eq!(backup_asked.load(Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn after_repeated_failures_the_fallback_goes_first_and_ding_is_probed_rarely() {
        let (ding, asked) = server("503 Service Unavailable", "{}".to_owned());
        let (backup, backup_asked) = server("200 OK", good());
        let mut failover = Failover::new(&ding, Some(backup));
        for _ in 0..DING_FAILS {
            assert!(fetch(&mut failover).unwrap().fallback);
        }
        assert!(failover.using_fallback());
        for _ in 0..3 {
            assert!(fetch(&mut failover).unwrap().fallback);
        }
        assert_eq!(asked.load(Ordering::SeqCst), 2, "no DING requests since");
        assert_eq!(backup_asked.load(Ordering::SeqCst), 5);
    }

    #[test]
    fn both_down_reports_both_errors_and_no_fallback_reports_dings() {
        let (ding, _) = server("503 Service Unavailable", "{}".to_owned());
        let (backup, _) = server("500 Internal Server Error", "{}".to_owned());
        let mut failover = Failover::new(&ding, Some(backup));
        let error = fetch(&mut failover).err().unwrap();
        assert!(
            error.message.contains("DING") && error.message.contains("EFA-BW"),
            "{}",
            error.message
        );
        let mut alone = Failover::new(&ding, None);
        let error = fetch(&mut alone).err().unwrap();
        assert!(!error.message.contains("EFA-BW"), "{}", error.message);
    }

    #[test]
    fn the_fallback_must_know_the_stop_too() {
        let (ding, _) = server("503 Service Unavailable", "{}".to_owned());
        let wrong = good().replace("de:08421:1350\",", "de:08421:9999\",");
        let (backup, _) = server("200 OK", wrong);
        let mut failover = Failover::new(&ding, Some(backup));
        assert!(fetch(&mut failover).is_err());
    }
}

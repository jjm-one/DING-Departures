// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! DING Departures: a departure board for stops of DING, the transit
//! network around Ulm, in a browser and on Waveshare e-paper.
//!
//! Three services share this library: the collector fetches departures and
//! writes the dataset ([`model::Snapshot`]); the web service and the panel
//! service draw it with [`render`].

#![warn(missing_docs)]

/// Copyright credit using the calendar year in the display's time zone.
pub fn copyright_credit(now: chrono::DateTime<chrono::Utc>) -> String {
    use chrono::Datelike;
    let year = now.with_timezone(&chrono_tz::Europe::Berlin).year();
    format!("© {year} jjm.one")
}

/// URL prefix for version 1 of the public relay and local board APIs.
pub const API_V1: &str = "/api/v1";

#[cfg(any(feature = "web", feature = "public-web"))]
pub mod http_api;

pub mod config;
pub mod health;
pub mod model;
pub mod monitor;
pub mod storage;

#[cfg(feature = "feed")]
pub mod feed;
#[cfg(feature = "render")]
pub mod icons;
#[cfg(feature = "render")]
pub mod panel;
#[cfg(feature = "render")]
pub mod refresh;
#[cfg(feature = "render")]
pub mod render;
#[cfg(feature = "collector")]
pub mod timetable;
#[cfg(feature = "render")]
pub mod typeset;
#[cfg(feature = "public-web")]
pub mod usage;

/// Handles `--version` (prints it and returns `true`) and accepts `--health`,
/// which the services check themselves; anything else is an error.
pub fn print_version() -> anyhow::Result<bool> {
    let mut args = std::env::args_os().skip(1);
    match args.next() {
        None => Ok(false),
        Some(arg) if arg == "--version" && args.next().is_none() => {
            println!("{} {}", env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
            Ok(true)
        }
        Some(arg) if arg == "--health" && args.next().is_none() => Ok(false),
        Some(_) => anyhow::bail!("supported options are --version and --health"),
    }
}

#[cfg(test)]
mod credit_tests {
    #[test]
    fn copyright_year_follows_local_new_year() {
        let before = "2026-12-31T22:59:59Z".parse().unwrap();
        let after = "2026-12-31T23:00:00Z".parse().unwrap();
        assert_eq!(super::copyright_credit(before), "© 2026 jjm.one");
        assert_eq!(super::copyright_credit(after), "© 2027 jjm.one");
    }
}

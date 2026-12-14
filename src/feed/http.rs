// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! Requests to DING for the collector.

use super::{DEPARTURES_URL, LIMIT, departures_query, retry_after, swu};
use crate::config::{Language, Station};
use anyhow::{Context, Result};
use reqwest::{StatusCode, blocking::Client, header::RETRY_AFTER};
use serde_json::Value;
use std::{
    io::Read,
    time::{Duration, SystemTime},
};

#[derive(Debug)]
/// A failed DING request.
pub struct Failure {
    /// What went wrong.
    pub message: String,
    /// How long DING asked to wait, if it did.
    pub retry_after: Option<Duration>,
    /// Whether DING throttled the request.
    pub throttle: bool,
}

impl From<anyhow::Error> for Failure {
    fn from(error: anyhow::Error) -> Self {
        Self {
            message: error.to_string(),
            retry_after: None,
            throttle: false,
        }
    }
}

/// The HTTP client for DING and the timetable download.
pub fn client() -> Result<Client> {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    Ok(Client::builder()
        .user_agent(concat!(
            env!("CARGO_PKG_NAME"),
            "/",
            env!("CARGO_PKG_VERSION")
        ))
        .timeout(Duration::from_secs(30))
        .connect_timeout(Duration::from_secs(8))
        .https_only(true)
        .redirect(reqwest::redirect::Policy::limited(3))
        .build()?)
}

/// Requests the departure monitor for `station`, with texts in `language`.
pub fn request(client: &Client, station: &Station, language: Language) -> Result<Value, Failure> {
    let response = client
        .get(DEPARTURES_URL)
        .timeout(Duration::from_secs(15))
        .query(&departures_query(&station.id, language))
        .send()
        .map_err(|error| {
            anyhow::anyhow!(if error.is_timeout() {
                "DING request timed out"
            } else {
                "DING connection failed"
            })
        })?;
    if !response.status().is_success() {
        let delay = response
            .headers()
            .get(RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| retry_after(value, SystemTime::now()));
        return Err(Failure {
            message: format!("HTTP {}", response.status().as_u16()),
            retry_after: delay,
            throttle: response.status() == StatusCode::TOO_MANY_REQUESTS || delay.is_some(),
        });
    }
    let mut raw = Vec::new();
    response
        .take(LIMIT + 1)
        .read_to_end(&mut raw)
        .context("could not read DING response")?;
    if raw.len() as u64 > LIMIT {
        return Err(anyhow::anyhow!("DING response too large").into());
    }
    Ok(serde_json::from_slice(&raw).context("invalid DING JSON")?)
}

/// Reads a JSON answer from SWU's mobility API.
fn swu_get(client: &Client, path: &str, query: &[(&str, String)]) -> Result<Value> {
    let response = client
        .get(format!("{}{path}", swu::BASE_URL))
        .timeout(Duration::from_secs(15))
        .query(query)
        .send()
        .map_err(|_| anyhow::anyhow!("SWU connection failed"))?;
    anyhow::ensure!(
        response.status().is_success(),
        "SWU: HTTP {}",
        response.status().as_u16()
    );
    let mut raw = Vec::new();
    response
        .take(swu::RESPONSE_LIMIT + 1)
        .read_to_end(&mut raw)
        .context("could not read SWU response")?;
    anyhow::ensure!(
        raw.len() as u64 <= swu::RESPONSE_LIMIT,
        "SWU response too large"
    );
    serde_json::from_slice(&raw).context("invalid SWU JSON")
}

/// SWU's live departures for its stop `number`.
pub fn swu_departures(client: &Client, number: u32) -> Result<Value> {
    swu_get(
        client,
        swu::DEPARTURES_PATH,
        &[
            ("StopNumber", number.to_string()),
            ("Limit", swu::LIMIT.to_string()),
        ],
    )
}

/// SWU's list of all stops with their platforms.
pub fn swu_stops(client: &Client) -> Result<Value> {
    swu_get(client, swu::STOPS_PATH, &[])
}

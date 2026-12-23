// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! Requests to DING for the collector.

use super::{LIMIT, departures_query, retry_after, swu};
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

/// Sends `request` and reads a successful JSON answer of at most `limit`
/// bytes. A non-success status is returned for the caller to interpret.
fn fetch_json(
    request: reqwest::blocking::RequestBuilder,
    source: &str,
    limit: u64,
) -> Result<Value, Failure> {
    let response = request
        .timeout(Duration::from_secs(15))
        .send()
        .map_err(|error| {
            anyhow::anyhow!(if error.is_timeout() {
                format!("{source} request timed out")
            } else {
                format!("{source} connection failed")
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
        .take(limit + 1)
        .read_to_end(&mut raw)
        .with_context(|| format!("could not read {source} response"))?;
    if raw.len() as u64 > limit {
        return Err(anyhow::anyhow!("{source} response too large").into());
    }
    Ok(serde_json::from_slice(&raw).with_context(|| format!("invalid {source} JSON"))?)
}

/// Requests the departure monitor of the EFA server at `base` for
/// `station`, with texts in `language`; `source` names the server in errors.
pub fn request(
    client: &Client,
    base: &str,
    source: &str,
    station: &Station,
    language: Language,
) -> Result<Value, Failure> {
    fetch_json(
        client
            .get(format!("{base}/XML_DM_REQUEST"))
            .query(&departures_query(&station.id, language)),
        source,
        LIMIT,
    )
}

/// Requests the lines serving the stop `id` from the EFA server at `base`.
pub fn serving_lines(
    client: &Client,
    base: &str,
    id: &str,
    language: Language,
) -> Result<Value, Failure> {
    fetch_json(
        client
            .get(format!("{base}/XML_SERVINGLINES_REQUEST"))
            .query(&super::serving_lines_query(id, language)),
        "DING",
        LIMIT,
    )
}

/// Reads a JSON answer from SWU's mobility API.
fn swu_get(client: &Client, path: &str, query: &[(&str, String)]) -> Result<Value> {
    fetch_json(
        client.get(format!("{}{path}", swu::BASE_URL)).query(query),
        "SWU",
        swu::RESPONSE_LIMIT,
    )
    .map_err(|failure| anyhow::anyhow!("SWU: {}", failure.message))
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::Write,
        net::{TcpListener, TcpStream},
        thread,
    };

    /// Answers one request with `response` and returns the server's URL.
    fn serve(response: String) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        thread::spawn(move || {
            let (mut stream, _): (TcpStream, _) = listener.accept().unwrap();
            let mut request = [0u8; 1024];
            let _ = std::io::Read::read(&mut stream, &mut request);
            let _ = stream.write_all(response.as_bytes());
        });
        url
    }

    fn get(response: String, limit: u64) -> Result<Value, Failure> {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let client = reqwest::blocking::Client::new();
        fetch_json(client.get(serve(response)), "TEST", limit)
    }

    fn ok(body: &str) -> String {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    #[test]
    fn json_answers_are_parsed() {
        assert_eq!(get(ok(r#"{"a":1}"#), 100).unwrap()["a"], 1);
    }

    #[test]
    fn oversized_and_invalid_answers_are_refused() {
        let error = get(ok(r#"{"a":"0123456789"}"#), 8).unwrap_err();
        assert!(
            error.message.contains("TEST response too large"),
            "{}",
            error.message
        );
        let error = get(ok("not json"), 100).unwrap_err();
        assert!(
            error.message.contains("invalid TEST JSON"),
            "{}",
            error.message
        );
    }

    #[test]
    fn throttling_carries_the_retry_delay() {
        let response = "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 30\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let error = get(response.to_owned(), 100).unwrap_err();
        assert_eq!(error.message, "HTTP 429");
        assert!(error.throttle);
        assert_eq!(error.retry_after, Some(Duration::from_secs(30)));

        let response =
            "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let error = get(response.to_owned(), 100).unwrap_err();
        assert_eq!(error.message, "HTTP 500");
        assert!(!error.throttle);
        assert_eq!(error.retry_after, None);
    }
}

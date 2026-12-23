// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! Requests to the server's DING relay.

use crate::dom::window;
use chrono::{DateTime, TimeDelta, Utc};
use ding_departures::model::Time;
use js_sys::{Reflect, Uint8Array};
use serde_json::Value;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{AbortSignal, Headers, Request, RequestInit, Response};

const CLIENT_KEY: &str = "ding-client-id";

thread_local! {
    static CLIENT_ID: String = make_client_id();
    static SOURCES: std::cell::RefCell<Sources> = std::cell::RefCell::default();
}

/// DING's and SWU's state as the relay last reported it (`X-Source-*`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sources {
    /// `up`, `down`, `no_live_data`, or `unknown`; with the time it began.
    pub ding: Option<(String, Option<Time>)>,
    pub swu: Option<(String, Option<Time>)>,
}

impl Sources {
    /// SWU is down or has no live data.
    pub fn swu_down(&self) -> bool {
        self.swu
            .as_ref()
            .is_some_and(|(state, _)| matches!(state.as_str(), "down" | "no_live_data"))
    }

    /// DING is down.
    pub fn ding_down(&self) -> bool {
        self.ding.as_ref().is_some_and(|(state, _)| state == "down")
    }
}

/// The sources' state from the latest answer.
pub fn sources() -> Sources {
    SOURCES.with(|sources| sources.borrow().clone())
}

/// `state; since=…` from a header.
fn source_state(value: &str) -> (String, Option<Time>) {
    let mut parts = value.split(';');
    let state = parts.next().unwrap_or_default().trim().to_owned();
    let since = parts
        .filter_map(|part| part.trim().strip_prefix("since="))
        .find_map(|since| since.parse().ok());
    (state, since)
}

/// This browser's anonymous ID, as sent to the relay.
pub fn client_id() -> String {
    CLIENT_ID.with(Clone::clone)
}

/// This browser's random, anonymous ID: made once, kept in local storage,
/// and sent with every request so the relay can count distinct users. It
/// says nothing about the person.
fn make_client_id() -> String {
    let storage = window().local_storage().ok().flatten();
    if let Some(id) = storage
        .as_ref()
        .and_then(|storage| storage.get_item(CLIENT_KEY).ok().flatten())
        .filter(|id| valid_client_id(id))
    {
        return id;
    }
    let id = random_id();
    if let Some(storage) = storage {
        let _ = storage.set_item(CLIENT_KEY, &id);
    }
    id
}

/// 32 hex digits from `crypto.getRandomValues`, or `Math.random` without it.
fn random_id() -> String {
    let mut bytes = [0u8; 16];
    let filled = Reflect::get(&window(), &"crypto".into())
        .ok()
        .and_then(|crypto| crypto.dyn_into::<web_sys::Crypto>().ok())
        .is_some_and(|crypto| crypto.get_random_values_with_u8_array(&mut bytes).is_ok());
    if !filled {
        for byte in &mut bytes {
            *byte = (js_sys::Math::random() * 256.0) as u8;
        }
    }
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn valid_client_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// A JSON answer and what came with it.
pub struct Answer {
    pub json: Value,
    /// When the relay fetched it from DING.
    pub fetched_at: Option<Time>,
    /// The relay could not ask DING and served an older answer.
    pub stale: bool,
    /// Not before this time: when the relay's answer goes stale.
    pub refresh_at: Option<Time>,
    pub bytes: usize,
}

/// A failed request.
pub struct Failure {
    pub message: String,
    /// The HTTP status, if the relay answered.
    pub status: Option<u16>,
    /// When the relay asked to try again.
    pub retry_at: Option<Time>,
}

fn failure(message: impl Into<String>) -> Failure {
    Failure {
        message: message.into(),
        status: None,
        retry_at: None,
    }
}

/// GETs `url` and reads its JSON.
pub async fn get(url: &str) -> Result<Answer, Failure> {
    get_with_signal(url, None).await
}

pub async fn get_with_signal(url: &str, signal: Option<&AbortSignal>) -> Result<Answer, Failure> {
    let init = RequestInit::new();
    init.set_signal(signal);
    init.set_method("GET");
    if let Ok(headers) = Headers::new() {
        let _ = CLIENT_ID.with(|id| headers.set("x-client-id", id));
        init.set_headers(&headers);
    }
    let request =
        Request::new_with_str_and_init(url, &init).map_err(|_| failure("invalid request"))?;
    let response = JsFuture::from(window().fetch_with_request(&request))
        .await
        .map_err(|_| failure("offline"))?;
    let response: Response = response.dyn_into().map_err(|_| failure("no response"))?;
    let headers = response.headers();
    let header = |name: &str| headers.get(name).ok().flatten();
    let reported = Sources {
        ding: header("x-source-ding").map(|value| source_state(&value)),
        swu: header("x-source-swu").map(|value| source_state(&value)),
    };
    if reported.ding.is_some() {
        SOURCES.with(|sources| *sources.borrow_mut() = reported);
    }
    let buffer = JsFuture::from(response.array_buffer().map_err(|_| failure("unreadable"))?)
        .await
        .map_err(|_| failure("connection broke off"))?;
    let bytes = Uint8Array::new(&buffer).to_vec();
    if !response.ok() {
        let message = serde_json::from_slice::<Value>(&bytes)
            .ok()
            .and_then(|json| json["error"].as_str().map(str::to_owned))
            .unwrap_or_else(|| format!("HTTP {}", response.status()));
        let retry_at = header("retry-after")
            .and_then(|value| value.trim().parse::<i64>().ok())
            .map(|seconds| Utc::now() + TimeDelta::seconds(seconds.clamp(1, 3600)));
        return Err(Failure {
            message,
            status: Some(response.status()),
            retry_at,
        });
    }
    let json = serde_json::from_slice(&bytes).map_err(|_| failure("invalid JSON"))?;
    Ok(Answer {
        json,
        fetched_at: header("x-fetched-at")
            .and_then(|value| DateTime::parse_from_rfc3339(&value).ok())
            .map(|time| time.with_timezone(&Utc)),
        stale: header("x-stale").is_some(),
        refresh_at: header("x-refresh-after")
            .and_then(|value| value.trim().parse::<i64>().ok())
            .map(|seconds| Utc::now() + TimeDelta::seconds(seconds.clamp(1, 3600))),
        bytes: bytes.len(),
    })
}

/// Encodes a query value.
pub fn encode(value: &str) -> String {
    js_sys::encode_uri_component(value).into()
}

/// Reads `name` from a JavaScript object, if present.
pub fn property(object: &JsValue, name: &str) -> Option<JsValue> {
    Reflect::get(object, &JsValue::from_str(name))
        .ok()
        .filter(|value| !value.is_undefined() && !value.is_null())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_states_read_the_state_and_its_start() {
        let (state, since) = source_state("down; since=2026-12-15T15:00:00Z");
        assert_eq!(state, "down");
        assert_eq!(since, Some("2026-12-15T15:00:00Z".parse().unwrap()));
        assert_eq!(source_state(" up "), ("up".into(), None));
        assert_eq!(source_state("down; since=soon"), ("down".into(), None));
        assert_eq!(source_state(""), (String::new(), None));
    }

    #[test]
    fn sources_report_what_is_down() {
        let state = |name: &str| Some((name.to_owned(), None));
        let sources = Sources {
            ding: state("up"),
            swu: state("no_live_data"),
        };
        assert!(sources.swu_down());
        assert!(!sources.ding_down());
        let sources = Sources {
            ding: state("down"),
            swu: state("up"),
        };
        assert!(sources.ding_down());
        assert!(!sources.swu_down());
        let unknown = Sources::default();
        assert!(!unknown.ding_down() && !unknown.swu_down());
    }

    #[test]
    fn client_ids_are_32_hex_digits() {
        assert!(valid_client_id("0123456789abcdefABCDEF0123456789"));
        for bad in [
            "",
            "abc",
            "0123456789abcdef0123456789abcdeg",
            "0123456789abcdef0123456789abcdef0",
        ] {
            assert!(!valid_client_id(bad), "{bad}");
        }
    }
}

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
use web_sys::{AbortSignal, Request, RequestInit, Response};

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
    let request =
        Request::new_with_str_and_init(url, &init).map_err(|_| failure("invalid request"))?;
    let response = JsFuture::from(window().fetch_with_request(&request))
        .await
        .map_err(|_| failure("offline"))?;
    let response: Response = response.dyn_into().map_err(|_| failure("no response"))?;
    let headers = response.headers();
    let header = |name: &str| headers.get(name).ok().flatten();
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

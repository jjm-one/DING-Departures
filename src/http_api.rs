// SPDX-License-Identifier: LGPL-3.0-only

//! HTTP response metadata shared by the versioned APIs.

use axum::{extract::Request, http::HeaderValue, middleware::Next, response::Response};

/// API version for v1 response metadata and JSON reports.
pub const VERSION_V1: u16 = 1;

/// Marks every response handled by a v1 router, including errors and cache validators.
pub async fn v1(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert("x-api-version", HeaderValue::from_static("1"));
    response
}

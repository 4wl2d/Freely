//! Shared HTTP policy for answer adapters. Keep status interpretation and
//! JSON shapes in the provider that owns the protocol.

pub(crate) mod events;
#[cfg(test)]
pub(crate) mod fixture;

use chrono::{DateTime, Utc};
use reqwest::{Client, Response};
use std::time::Duration;
use zeroize::Zeroizing;

pub(crate) const MAX_STREAM_BYTES: usize = 4 * 1_024 * 1_024;

// Token replies and rejected catalog entries can contain credentials.
pub(crate) type ResponseBytes = Zeroizing<Vec<u8>>;

/// No transparent replay, redirects or ambient proxy on direct connections.
pub(crate) fn direct_client(https_only: bool) -> Result<Client, reqwest::Error> {
    Client::builder()
        .https_only(https_only)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(5))
        .pool_max_idle_per_host(2)
        .build()
}

pub(crate) fn has_content_type(response: &Response, expected: &str) -> bool {
    response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|header| header.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|value| value.trim().eq_ignore_ascii_case(expected))
}

pub(crate) fn parse_retry_after(value: Option<&str>, now: DateTime<Utc>) -> Option<f64> {
    let value = value?.trim();
    if let Ok(secs) = value.parse::<f64>() {
        if secs.is_finite() && secs >= 0.0 {
            return Some(secs.min(86_400.0));
        }
        return None;
    }
    let parsed = DateTime::parse_from_rfc2822(value)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))?;
    let diff = (parsed - now).num_milliseconds() as f64 / 1000.0;
    Some(diff.clamp(0.0, 86_400.0))
}

/// Refuse oversized declarations before waiting for the body. Check every
/// chunk as well because chunked replies need not supply a length.
pub(crate) async fn bounded_body<E>(
    response: &mut Response,
    cap: usize,
    invalid: E,
    transport: fn(reqwest::Error) -> E,
) -> Result<ResponseBytes, E> {
    let declared = response.content_length().unwrap_or_default();
    if declared > cap as u64 {
        return Err(invalid);
    }
    let mut bytes = ResponseBytes::new(Vec::with_capacity(declared as usize));
    while let Some(chunk) = response.chunk().await.map_err(transport)? {
        if chunk.len() > cap - bytes.len() {
            return Err(invalid);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

pub(crate) async fn json_body<E>(
    response: &mut Response,
    cap: usize,
    invalid: E,
    transport: fn(reqwest::Error) -> E,
) -> Result<ResponseBytes, E> {
    if !has_content_type(response, "application/json") {
        return Err(invalid);
    }
    bounded_body(response, cap, invalid, transport).await
}

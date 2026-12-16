//! Raw-byte verification and bounded request budgets (032 B-1, B-7, D-5).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use axum::{
    body::{Bytes, to_bytes},
    extract::Request,
    http::{HeaderMap, StatusCode},
};
use ring::hmac;

use super::Failure;

/// Raw request ceiling before any parsing (032 B-7).
pub const MAX_BYTES: usize = 64 * 1024;

/// Per-process fixed-window budgets and signature-failure counter (032 B-1, B-7).
#[derive(Clone, Default)]
pub struct Budget {
    slots: Arc<Mutex<BTreeMap<String, (u64, u32)>>>,
    failures: Arc<AtomicU64>,
}

impl Budget {
    /// Invalid signatures or timestamps, without payloads or identifiers (032 B-1).
    #[must_use]
    pub fn signature_failures(&self) -> u64 {
        self.failures.load(Ordering::Relaxed)
    }

    pub(super) fn invalid(&self) -> Failure {
        self.failures.fetch_add(1, Ordering::Relaxed);
        Failure(StatusCode::UNAUTHORIZED)
    }

    pub(super) fn take(&self, name: String, limit: u32, now: u64) -> Result<(), Failure> {
        let mut slots = self
            .slots
            .lock()
            .map_err(|_| Failure(StatusCode::SERVICE_UNAVAILABLE))?;
        let window = now / 60;
        slots.retain(|_, (at, _)| *at == window);
        // Endpoint budgets also bound the number of distinct identity entries.
        let (_, count) = slots.entry(name).or_insert((window, 0));
        if *count >= limit {
            return Err(Failure(StatusCode::TOO_MANY_REQUESTS));
        }
        *count += 1;
        Ok(())
    }
}

pub(super) fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    if values.next().is_some() {
        return None;
    }
    Some(value)
}

pub(super) async fn raw(request: Request) -> Result<(HeaderMap, Bytes), Failure> {
    let (parts, body) = request.into_parts();
    ceiling(&parts.headers)?;
    Ok((parts.headers, read(body).await?))
}

/// The declared length against the ceiling, before the body is read (D-5).
pub(super) fn ceiling(headers: &HeaderMap) -> Result<(), Failure> {
    if header(headers, "content-length")
        .and_then(|v| v.parse::<usize>().ok())
        .is_some_and(|size| size > MAX_BYTES)
    {
        return Err(Failure(StatusCode::PAYLOAD_TOO_LARGE));
    }
    Ok(())
}

/// Read the body, refusing it the moment it passes the ceiling (B-7).
pub(super) async fn read(body: axum::body::Body) -> Result<Bytes, Failure> {
    to_bytes(body, MAX_BYTES)
        .await
        .map_err(|_| Failure(StatusCode::PAYLOAD_TOO_LARGE))
}

pub(super) fn signature(
    headers: &HeaderMap,
    bytes: &[u8],
    key: &[u8],
    browser: bool,
    now: u64,
) -> bool {
    let (timestamp, signature, version) = if browser {
        ("x-aicortex-timestamp", "x-aicortex-signature", "v1")
    } else {
        ("x-slack-request-timestamp", "x-slack-signature", "v0")
    };
    let Some(timestamp) = header(headers, timestamp) else {
        return false;
    };
    let Ok(at) = timestamp.parse::<u64>() else {
        return false;
    };
    if now.abs_diff(at) > 300 {
        return false;
    }
    let Some(mac) = header(headers, signature)
        .and_then(|s| s.strip_prefix(&format!("{version}=")))
        .and_then(aicortex_store::webhook_tables::unhex)
    else {
        return false;
    };
    let mut signed = format!("{version}:{timestamp}:").into_bytes();
    signed.extend_from_slice(bytes);
    hmac::verify(&hmac::Key::new(hmac::HMAC_SHA256, key), &signed, &mac).is_ok()
}
